//! Job Objects do Windows para matar a ÁRVORE de processos do `claude`.
//!
//! Escolha de design: **um job por worker**, aninhado dentro de **um job do app**
//! (Windows 8+ aceita jobs aninhados).
//! - job do worker: `TerminateJobObject` mata só a árvore daquele worker (reset/timeout/queda),
//!   sem afetar o reserva; e fechar o handle (Drop) também mata (KILL_ON_JOB_CLOSE).
//! - job do app: criado uma vez; no `shutdown` é terminado, cobrindo qualquer worker que ainda
//!   esteja em `warm_up` (não registrado no Core). Se o Spark morrer sem passar pelo shutdown,
//!   o SO fecha o handle e tudo cai.
//!
//! Ambos têm `BREAKAWAY_OK`: o `spark-mcp` abre apps do usuário com `CREATE_BREAKAWAY_FROM_JOB`
//! para que eles sobrevivam (o breakaway só funciona se TODOS os jobs da cadeia permitirem).
//!
//! Janela conhecida: a associação ao job ocorre logo APÓS o `spawn`; um filho criado pelo
//! `claude` nesses poucos microssegundos escaparia. Na prática o `claude` leva dezenas de ms
//! até criar o primeiro filho (node/MCP), então a janela é desprezível.
//! Fora do Windows tudo aqui é no-op e o comportamento anterior (`start_kill`) é mantido.

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use std::io;
    use std::os::windows::io::RawHandle;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject,
    };
    use windows::core::PCWSTR;

    pub struct Job(HANDLE);

    // O handle de um Job Object pode ser usado de qualquer thread.
    unsafe impl Send for Job {}
    unsafe impl Sync for Job {}

    fn io_err(e: windows::core::Error) -> io::Error {
        io::Error::other(e.to_string())
    }

    impl Job {
        pub fn new() -> io::Result<Job> {
            // SAFETY: chamadas Win32 com ponteiros válidos durante a chamada.
            unsafe {
                let h = CreateJobObjectW(None, PCWSTR::null()).map_err(io_err)?;
                let job = Job(h); // Drop fecha o handle em caso de erro abaixo
                let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
                info.BasicLimitInformation.LimitFlags =
                    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK;
                SetInformationJobObject(
                    h,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const c_void,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
                .map_err(io_err)?;
                Ok(job)
            }
        }

        pub fn assign(&self, process: RawHandle) -> io::Result<()> {
            // SAFETY: `process` é o handle vivo de um processo filho.
            unsafe { AssignProcessToJobObject(self.0, HANDLE(process)).map_err(io_err) }
        }

        /// Mata todos os processos do job (a árvore).
        pub fn terminate(&self) {
            // SAFETY: handle válido enquanto `self` existe.
            unsafe {
                let _ = TerminateJobObject(self.0, 1);
            }
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            // SAFETY: fechamos o handle uma única vez.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    static APP_JOB: OnceLock<Option<Job>> = OnceLock::new();
    static SHUTDOWN: AtomicBool = AtomicBool::new(false);

    fn app_job() -> Option<&'static Job> {
        APP_JOB
            .get_or_init(|| {
                Job::new()
                    .map_err(|e| log::warn!("não foi possível criar o job do app: {e}"))
                    .ok()
            })
            .as_ref()
    }

    /// Cria o job do worker, aninhado no job do app, e associa o processo.
    pub fn attach(process: Option<RawHandle>) -> Option<Job> {
        let process = process?;
        if let Some(app) = app_job()
            && let Err(e) = app.assign(process)
        {
            log::warn!("não foi possível associar ao job do app: {e}");
        }
        let job = Job::new()
            .map_err(|e| log::warn!("não foi possível criar o job do worker: {e}"))
            .ok()?;
        match job.assign(process) {
            Ok(()) => Some(job),
            Err(e) => {
                log::warn!("não foi possível associar ao job do worker: {e}");
                None
            }
        }
    }

    pub fn terminate_all() {
        SHUTDOWN.store(true, Ordering::SeqCst);
        if let Some(Some(app)) = APP_JOB.get() {
            app.terminate();
        }
    }

    pub fn is_shutdown() -> bool {
        SHUTDOWN.load(Ordering::SeqCst)
    }
}

#[cfg(not(windows))]
mod imp {
    pub struct Job;
    impl Job {
        pub fn terminate(&self) {}
    }
    pub fn attach(_process: Option<std::os::raw::c_int>) -> Option<Job> {
        None
    }
    pub fn terminate_all() {}
    pub fn is_shutdown() -> bool {
        false
    }
}

pub use imp::*;

#[cfg(all(test, windows))]
pub mod testutil {

    /// PIDs descendentes de `root` (inclusive), via tabela de processos do sistema.
    pub fn descendants(root: u32) -> Vec<(u32, String)> {
        let out = std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                "Get-CimInstance Win32_Process | ForEach-Object { \"$($_.ProcessId),$($_.ParentProcessId),$($_.Name)\" }",
            ])
            .output()
            .expect("powershell");
        let table: Vec<(u32, u32, String)> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| {
                let mut p = l.trim().splitn(3, ',');
                Some((
                    p.next()?.parse().ok()?,
                    p.next()?.parse().ok()?,
                    p.next()?.to_owned(),
                ))
            })
            .collect();
        let mut found: Vec<(u32, String)> = Vec::new();
        let mut frontier = vec![root];
        while let Some(pid) = frontier.pop() {
            if let Some((_, _, name)) = table.iter().find(|(p, _, _)| *p == pid) {
                found.push((pid, name.clone()));
            }
            for (p, pp, _) in &table {
                if *pp == pid && *p != pid && !found.iter().any(|(f, _)| f == p) {
                    frontier.push(*p);
                }
            }
        }
        found
    }

    pub fn alive(pids: &[u32]) -> Vec<u32> {
        let all = std::process::Command::new("tasklist")
            .args(["/FO", "CSV", "/NH"])
            .output()
            .expect("tasklist");
        let text = String::from_utf8_lossy(&all.stdout).into_owned();
        pids.iter()
            .copied()
            .filter(|p| {
                text.lines()
                    .any(|l| l.split("\",\"").nth(1) == Some(&p.to_string()))
            })
            .collect()
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::testutil::*;
    use super::*;
    use std::process::Stdio;
    use std::time::Duration;
    use tokio::process::Command;

    #[tokio::test]
    async fn terminate_kills_whole_tree() {
        // cmd -> ping (neto): sem job, matar o cmd deixaria o ping vivo.
        let child = Command::new("cmd")
            .args(["/C", "ping -n 60 127.0.0.1 >NUL"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .expect("spawn");
        let pid = child.id().expect("pid");
        let job = attach(Some(child.raw_handle().expect("handle"))).expect("job");

        let mut tree = Vec::new();
        for _ in 0..30 {
            tree = descendants(pid);
            if tree.len() >= 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        assert!(tree.len() >= 2, "árvore esperada (cmd+ping): {tree:?}");
        job.terminate();
        // O encerramento é assíncrono; em máquinas lentas (runner de CI) pode levar mais de 0,5 s.
        let pids: Vec<u32> = tree.iter().map(|(p, _)| *p).collect();
        let mut survivors = alive(&pids);
        for _ in 0..50 {
            if survivors.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            survivors = alive(&pids);
        }
        assert!(survivors.is_empty(), "sobreviventes: {survivors:?}");
    }
}
