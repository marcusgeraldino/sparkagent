//! Ponte com o sistema operacional. Windows: CreateProcessW e WASAPI. Outros: não suportado.

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EstadoVolume {
    pub nivel: u8,
    pub mudo: bool,
}

#[cfg(windows)]
mod imp {
    use super::EstadoVolume;
    use crate::logic::{Alvo, comando, mensagem_audio};
    use crate::logic::{escalar_para_nivel, nivel_para_escalar};
    use std::path::{Path, PathBuf};
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
    use windows::Win32::Media::Audio::{
        IMMDeviceEnumerator, MMDeviceEnumerator, eConsole, eRender,
    };
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
    };
    use windows::Win32::System::SystemInformation::{GetSystemDirectoryW, GetWindowsDirectoryW};
    use windows::Win32::System::Threading::{
        CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, CreateProcessW,
        PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, STARTF_USESHOWWINDOW, STARTUPINFOW,
    };
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    use windows::core::{HSTRING, PWSTR};

    /// Retorno de GetDriveTypeW para unidades de rede (DRIVE_REMOTE).
    const DRIVE_REMOTE_TIPO: u32 = 4;

    fn dir_do_sistema(f: unsafe fn(Option<&mut [u16]>) -> u32) -> Result<PathBuf, String> {
        let mut buf = [0u16; 512];
        // SAFETY: buffer válido; o tamanho vem do próprio slice.
        let n = unsafe { f(Some(&mut buf)) } as usize;
        if n == 0 || n >= buf.len() {
            return Err("Não consegui localizar as pastas do Windows.".into());
        }
        Ok(PathBuf::from(String::from_utf16_lossy(&buf[..n])))
    }

    /// Pasta System32 (só administradores gravam nela); usada também como diretório atual.
    pub fn pasta_system32() -> Result<PathBuf, String> {
        dir_do_sistema(GetSystemDirectoryW)
    }

    /// Resolve um executável da tabela para CAMINHO ABSOLUTO, sem PATH nem diretório atual.
    pub fn resolver_exe(nome: &str) -> Result<PathBuf, String> {
        let apps_usuario = || {
            std::env::var_os("LOCALAPPDATA")
                .map(|b| PathBuf::from(b).join("Microsoft\\WindowsApps").join(nome))
                .ok_or_else(|| format!("Variável LOCALAPPDATA ausente; não localizo '{nome}'."))
        };
        let caminho = match nome {
            "explorer.exe" => dir_do_sistema(GetWindowsDirectoryW)?.join(nome),
            "wt.exe" => apps_usuario()?,
            // Paint é app da Store em versões recentes: só existe como alias em WindowsApps.
            "mspaint.exe" => {
                let sys = pasta_system32()?.join(nome);
                if sys.is_file() { sys } else { apps_usuario()? }
            }
            "calc.exe" | "notepad.exe" | "taskmgr.exe" | "cmd.exe" => pasta_system32()?.join(nome),
            outro => return Err(format!("'{outro}' não está na tabela de apps conhecidos.")),
        };
        if caminho.is_file() {
            Ok(caminho)
        } else {
            Err(format!(
                "Não encontrei '{}'. O app não parece estar instalado.",
                caminho.display()
            ))
        }
    }

    /// Cria o processo FORA do Job Object do chamador (CREATE_BREAKAWAY_FROM_JOB), para que
    /// sobreviva ao encerramento do Spark. `exe` é caminho absoluto (lpApplicationName) e o
    /// diretório atual é o System32: nada é buscado no cwd herdado (%TEMP%) nem no PATH.
    /// Sem ShellExecute: não depende de STA/COM nem de interpretador de comandos.
    /// Se o job não permitir breakaway, tenta sem a flag.
    pub fn lancar(exe: &Path, args: Option<&str>, oculto: bool) -> Result<u32, String> {
        let mut base = CREATE_NEW_PROCESS_GROUP;
        if oculto {
            base |= CREATE_NO_WINDOW;
        }
        let cwd = pasta_system32()?;
        let mut linha = format!("\"{}\"", exe.display());
        if let Some(a) = args {
            linha.push(' ');
            linha.push_str(a);
        }
        match criar(exe, &linha, &cwd, base | CREATE_BREAKAWAY_FROM_JOB, oculto) {
            Ok(pid) => Ok(pid),
            Err(_) => criar(exe, &linha, &cwd, base, oculto),
        }
        .map_err(|e| format!("Não consegui iniciar '{}': {e}", exe.display()))
    }

    fn criar(
        exe: &Path,
        linha: &str,
        cwd: &Path,
        flags: PROCESS_CREATION_FLAGS,
        oculto: bool,
    ) -> windows::core::Result<u32> {
        let exe = HSTRING::from(exe.as_os_str());
        let cwd = HSTRING::from(cwd.as_os_str());
        let mut buf: Vec<u16> = linha.encode_utf16().chain(std::iter::once(0)).collect();
        let mut si = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        if oculto {
            si.dwFlags = STARTF_USESHOWWINDOW;
            si.wShowWindow = SW_HIDE.0 as u16;
        }
        let mut pi = PROCESS_INFORMATION::default();
        // SAFETY: buffer mutável terminado em NUL; HSTRINGs vivos; herança de handles desligada.
        unsafe {
            CreateProcessW(
                &exe,
                Some(PWSTR(buf.as_mut_ptr())),
                None,
                None,
                false,
                flags,
                None,
                &cwd,
                &si,
                &mut pi,
            )?;
            let _ = CloseHandle(pi.hThread);
            let _ = CloseHandle(pi.hProcess);
        }
        Ok(pi.dwProcessId)
    }

    pub fn abrir(alvo: &Alvo) -> Result<(), String> {
        let (nome, args) = comando(alvo);
        let exe = resolver_exe(nome)?;
        lancar(&exe, args.as_deref(), false).map(|_| ())
    }

    /// Pasta existente e que não esteja em unidade de rede.
    pub fn eh_pasta_local(caminho: &str) -> bool {
        if !std::path::Path::new(caminho).is_dir() {
            return false;
        }
        let raiz = format!("{}:\\", &caminho[..1]);
        // SAFETY: string válida e terminada em NUL.
        unsafe { GetDriveTypeW(&HSTRING::from(raiz)) != DRIVE_REMOTE_TIPO }
    }

    /// Guarda de COM: inicializa na criação e libera ao sair.
    struct Com(bool);
    impl Com {
        fn novo() -> Result<Self, String> {
            // SAFETY: chamada na própria thread que usará COM.
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            if hr.is_err() {
                return Err(format!("Falha ao inicializar COM: {hr:?}"));
            }
            Ok(Com(true))
        }
    }
    impl Drop for Com {
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: par do CoInitializeEx bem-sucedido.
                unsafe { CoUninitialize() };
            }
        }
    }

    fn com_erro(e: windows::core::Error) -> String {
        mensagem_audio(e.code().0 as u32, &e.to_string())
    }

    fn endpoint() -> Result<IAudioEndpointVolume, String> {
        // SAFETY: COM já inicializado na thread pelo chamador.
        unsafe {
            let enumerador: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(com_erro)?;
            let dispositivo = enumerador
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .map_err(com_erro)?;
            dispositivo
                .Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None)
                .map_err(com_erro)
        }
    }

    fn ler(ep: &IAudioEndpointVolume) -> Result<EstadoVolume, String> {
        // SAFETY: interface válida.
        unsafe {
            let esc = ep.GetMasterVolumeLevelScalar().map_err(com_erro)?;
            let mudo = ep.GetMute().map_err(com_erro)?.as_bool();
            Ok(EstadoVolume {
                nivel: escalar_para_nivel(esc),
                mudo,
            })
        }
    }

    pub fn obter_volume() -> Result<EstadoVolume, String> {
        let _com = Com::novo()?;
        ler(&endpoint()?)
    }

    pub fn definir_volume(nivel: Option<u8>, mudo: Option<bool>) -> Result<EstadoVolume, String> {
        let _com = Com::novo()?;
        let ep = endpoint()?;
        // SAFETY: interface válida; GUID de contexto nulo.
        unsafe {
            if let Some(n) = nivel {
                ep.SetMasterVolumeLevelScalar(nivel_para_escalar(n), std::ptr::null())
                    .map_err(com_erro)?;
            }
            if let Some(m) = mudo {
                ep.SetMute(m, std::ptr::null()).map_err(com_erro)?;
            }
        }
        ler(&ep)
    }
}

#[cfg(not(windows))]
mod imp {
    use super::EstadoVolume;
    const NAO: &str = "não suportado nesta plataforma";
    pub fn abrir(_: &crate::logic::Alvo) -> Result<(), String> {
        Err(NAO.into())
    }
    pub fn eh_pasta_local(caminho: &str) -> bool {
        std::path::Path::new(caminho).is_dir()
    }
    pub fn obter_volume() -> Result<EstadoVolume, String> {
        Err(NAO.into())
    }
    pub fn definir_volume(_: Option<u8>, _: Option<bool>) -> Result<EstadoVolume, String> {
        Err(NAO.into())
    }
}

pub use imp::{abrir, definir_volume, eh_pasta_local, obter_volume};

#[cfg(all(test, windows))]
mod testes_job {
    use super::imp::lancar;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectExtendedLimitInformation, SetInformationJobObject,
    };
    use windows::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
        TerminateProcess,
    };
    use windows::core::BOOL;

    /// Coloca este processo num job KILL_ON_JOB_CLOSE|BREAKAWAY_OK e confirma que o processo
    /// lançado pelo mesmo caminho de código fica FORA do job. Irreversível para o processo de
    /// teste: rode isolado: cargo test -p spark-mcp filho_fora_do_job -- --ignored
    #[test]
    #[ignore]
    fn filho_fora_do_job() {
        unsafe {
            let job = CreateJobObjectW(None, None).unwrap();
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags =
                JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK;
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const _,
                std::mem::size_of_val(&info) as u32,
            )
            .unwrap();
            AssignProcessToJobObject(job, GetCurrentProcess()).unwrap();

            // controle: sem breakaway o filho cairia no job; com a nossa função, não.
            let cmd = super::imp::resolver_exe("cmd.exe").unwrap();
            let pid = lancar(&cmd, Some("/c ping -n 30 127.0.0.1 >nul"), true).expect("lança");
            let h = OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE,
                false,
                pid,
            )
            .unwrap();
            let mut dentro = BOOL(0);
            IsProcessInJob(h, Some(job), &mut dentro).unwrap();
            let proprio_dentro = {
                let mut d = BOOL(0);
                IsProcessInJob(GetCurrentProcess(), Some(job), &mut d).unwrap();
                d.as_bool()
            };
            let _ = TerminateProcess(h, 1);
            let _ = CloseHandle(h);
            assert!(proprio_dentro, "o processo de teste deveria estar no job");
            assert!(!dentro.as_bool(), "o filho ficou dentro do job");
        }
    }
}

#[cfg(all(test, windows))]
mod testes_resolucao {
    use super::imp::resolver_exe;

    #[test]
    fn exes_da_tabela_resolvem_para_caminho_absoluto_existente() {
        for nome in [
            "calc.exe",
            "notepad.exe",
            "mspaint.exe",
            "taskmgr.exe",
            "explorer.exe",
        ] {
            let p = resolver_exe(nome).unwrap_or_else(|e| panic!("{nome}: {e}"));
            assert!(p.is_absolute(), "{p:?}");
            assert!(p.is_file(), "{p:?}");
            assert!(
                p.to_string_lossy().to_lowercase().contains("windows"),
                "{p:?}"
            );
        }
    }

    #[test]
    fn wt_e_cwd_e_desconhecidos() {
        // wt.exe pode não estar instalado: se resolver, é absoluto; senão o erro é claro.
        match resolver_exe("wt.exe") {
            Ok(p) => assert!(p.is_absolute() && p.is_file()),
            Err(e) => assert!(e.contains("wt.exe") || e.contains("LOCALAPPDATA"), "{e}"),
        }
        assert!(resolver_exe("evil.exe").is_err());
        assert!(super::imp::pasta_system32().unwrap().is_absolute());
    }
}
