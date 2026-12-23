//! Processo filho de um motor: pipes, job (mata a árvore), últimas linhas do stderr.

use crate::job;
use crate::launcher::Launcher;
use std::collections::VecDeque;
use std::ffi::OsString;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::mpsc;

const STDERR_TAIL: usize = 20;
/// Linhas esperando o observador; o que passar disto é descartado.
const WATCH_QUEUE: usize = 256;

#[derive(Default)]
struct Stderr {
    tail: VecDeque<String>,
    watcher: Option<mpsc::Sender<String>>,
    /// O stderr acabou: não há o que observar.
    ended: bool,
}

impl Stderr {
    fn push(&mut self, line: String) {
        // Receptor solto: a linha só deixa de ser repassada; o pipe continua sendo drenado.
        if let Some(w) = &self.watcher
            && let Err(mpsc::error::TrySendError::Closed(_)) = w.try_send(line.clone())
        {
            self.watcher = None;
        }
        if self.tail.len() >= STDERR_TAIL {
            self.tail.pop_front();
        }
        self.tail.push_back(line);
    }

    /// Entrega o que já chegou e passa a repassar o resto. Sob o mesmo lock do `push`: sem perda nem repetição.
    fn watch(&mut self) -> mpsc::Receiver<String> {
        let (tx, rx) = mpsc::channel(WATCH_QUEUE);
        for line in &self.tail {
            let _ = tx.try_send(line.clone());
        }
        self.watcher = (!self.ended).then_some(tx);
        rx
    }

    /// Fecha o canal do observador.
    fn end(&mut self) {
        self.ended = true;
        self.watcher = None;
    }
}

pub struct Proc {
    child: Child,
    stderr: Arc<Mutex<Stderr>>,
    /// Job Object (Windows): matar o job mata a árvore inteira.
    job: Option<job::Job>,
}

impl Proc {
    /// Sobe o processo sem janela, com os três pipes. `env` se soma ao ambiente herdado.
    pub fn spawn(
        name: &str,
        launcher: &Launcher,
        args: &[OsString],
        env: &[(OsString, OsString)],
        cwd: &Path,
    ) -> Result<(Proc, ChildStdin, ChildStdout), String> {
        let mut cmd = Command::new(&launcher.program);
        cmd.args(&launcher.prefix_args)
            .args(args)
            .envs(env.iter().map(|(k, v)| (k, v)))
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("falha ao iniciar {name}: {e}"))?;
        #[cfg(windows)]
        let job = job::attach(child.raw_handle());
        #[cfg(not(windows))]
        let job = job::attach(None);
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            return Err(format!("falha ao abrir os pipes de {name}"));
        };

        let shared = Arc::new(Mutex::new(Stderr::default()));
        let shared2 = shared.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).split(b'\n');
            // Por bytes: uma linha fora do UTF-8 não pode parar a drenagem.
            while let Ok(Some(line)) = lines.next_segment().await {
                let line = String::from_utf8_lossy(&line)
                    .trim_end_matches('\r')
                    .to_owned();
                if let Ok(mut s) = shared2.lock() {
                    s.push(line);
                }
            }
            if let Ok(mut s) = shared2.lock() {
                s.end();
            }
        });
        Ok((
            Proc {
                child,
                stderr: shared,
                job,
            },
            stdin,
            stdout,
        ))
    }

    pub fn pid(&self) -> Option<u32> {
        self.child.id()
    }

    pub fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    /// Mata o processo e, com job (Windows), toda a árvore dele.
    pub fn kill(&mut self) {
        if let Some(j) = &self.job {
            j.terminate();
        }
        let _ = self.child.start_kill();
    }

    /// Cada linha do stderr, inclusive as que ainda estão no tail. Um observador por vez; não vai para o log.
    pub fn watch_stderr(&mut self) -> mpsc::Receiver<String> {
        match self.stderr.lock() {
            Ok(mut s) => s.watch(),
            Err(_) => mpsc::channel(1).1,
        }
    }

    /// Últimas linhas do stderr (diagnóstico).
    pub fn stderr_summary(&self) -> String {
        self.stderr
            .lock()
            .map(|s| {
                s.tail
                    .iter()
                    .rev()
                    .take(3)
                    .rev()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(" | ")
            })
            .unwrap_or_default()
    }

    pub async fn exit_reason(&mut self, name: &str) -> String {
        // Dá um instante para o leitor de stderr drenar.
        tokio::time::sleep(Duration::from_millis(100)).await;
        let status = self.child.try_wait().ok().flatten();
        let tail = self.stderr_summary();
        match (status, tail.is_empty()) {
            (Some(s), true) => format!("{name} encerrou ({s})"),
            (Some(s), false) => format!("{name} encerrou ({s}): {tail}"),
            (None, true) => format!("{name} encerrou"),
            (None, false) => format!("{name} encerrou: {tail}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watcher_gets_the_tail_and_the_rest_without_repeats() {
        let mut s = Stderr::default();
        s.push("a".into());
        s.push("b".into());
        let mut rx = s.watch();
        s.push("c".into());
        let got: Vec<String> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        assert_eq!(got, ["a", "b", "c"]);

        // Receptor solto: nada quebra e o tail segue andando.
        drop(rx);
        for i in 0..STDERR_TAIL + 5 {
            s.push(i.to_string());
        }
        assert!(s.watcher.is_none());
        assert_eq!(s.tail.len(), STDERR_TAIL);
        assert_eq!(s.tail.back().unwrap(), &(STDERR_TAIL + 4).to_string());
    }

    #[test]
    fn watcher_queue_is_bounded_and_closes_at_the_end() {
        let mut s = Stderr::default();
        let mut rx = s.watch();
        for i in 0..WATCH_QUEUE + 50 {
            s.push(i.to_string());
        }
        s.end();
        let got = std::iter::from_fn(|| rx.try_recv().ok()).count();
        assert_eq!(got, WATCH_QUEUE);
        assert_eq!(rx.try_recv(), Err(mpsc::error::TryRecvError::Disconnected));
        // Observar depois do fim: entrega o tail e fecha.
        let mut late = s.watch();
        assert_eq!(
            std::iter::from_fn(|| late.try_recv().ok()).count(),
            STDERR_TAIL
        );
        assert_eq!(
            late.try_recv(),
            Err(mpsc::error::TryRecvError::Disconnected)
        );
    }
}
