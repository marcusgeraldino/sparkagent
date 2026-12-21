//! Processo `claude` persistente: spawn, leitura de stdout/stderr e envio de mensagens.
//! Não depende do Tauri (usado também pelo teste real `#[ignore]`).

use super::claude_path::Launcher;
#[allow(unused_imports)]
pub use super::claude_path::resolve_claude;
use super::job;
use super::parser::{Parsed, parse_line};
use serde_json::json;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::mpsc;

/// Sem o evento `init` antes da 1ª mensagem (medido), consideramos o processo
/// pronto se ele continuar vivo após esse tempo.
const WARM_GRACE: Duration = Duration::from_millis(1200);
const STDERR_TAIL: usize = 20;

#[derive(Debug, Clone)]
pub struct SpawnSpec {
    pub claude: Launcher,
    pub model: String,
    pub system_prompt: String,
    pub mcp_config: Option<PathBuf>,
}

/// Arquivo temporário apagado ao soltar (config MCP por worker, com o token dele).
#[derive(Debug)]
pub struct TempFile(pub PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub struct Io {
    pub stdin: ChildStdin,
    pub rx: mpsc::UnboundedReceiver<Parsed>,
}

pub struct Worker {
    pub id: u64,
    pub child: Child,
    pub io: Option<Io>,
    /// Token de confirmação deste worker (vai no ambiente do `spark-mcp` dele).
    pub token: Option<String>,
    /// Config MCP deste worker; apagada quando o worker é descartado.
    pub cfg_file: Option<TempFile>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    /// Job Object do worker (Windows): matar o job mata a árvore inteira dele.
    job: Option<job::Job>,
}

/// Ferramentas embutidas do Claude Code liberadas: só pesquisa e leitura de páginas (sem Bash, sem arquivos).
pub const WEB_TOOLS: &str = "WebSearch,WebFetch";

fn build_args(spec: &SpawnSpec) -> Vec<String> {
    let mut a: Vec<String> = [
        "-p",
        "--model",
        &spec.model,
        "--tools",
        WEB_TOOLS,
        "--system-prompt",
        &spec.system_prompt,
        "--no-session-persistence",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    // Sem permissão prévia o modo -p recusa a ferramenta; o Spark libera só estas.
    let mut allowed = WEB_TOOLS.to_string();
    if let Some(cfg) = &spec.mcp_config {
        a.push("--mcp-config".into());
        a.push(cfg.to_string_lossy().into_owned());
        a.push("--strict-mcp-config".into());
        allowed.push_str(",mcp__spark__*");
    }
    a.push("--allowedTools".into());
    a.push(allowed);
    a
}

pub fn spawn(spec: &SpawnSpec, id: u64) -> Result<Worker, String> {
    if job::is_shutdown() {
        return Err("o Spark está encerrando".into());
    }
    let mut cmd = Command::new(&spec.claude.program);
    cmd.args(&spec.claude.prefix_args)
        .args(build_args(spec))
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("falha ao iniciar o Claude CLI: {e}"))?;
    #[cfg(windows)]
    let job = job::attach(child.raw_handle());
    #[cfg(not(windows))]
    let job = job::attach(None);
    let (Some(stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        return Err("falha ao abrir os pipes do Claude CLI".into());
    };

    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut lines = BufReader::new(stdout).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if tx.send(parse_line(&line)).is_err() {
                break;
            }
        }
        // `tx` cai aqui: o receptor vê o canal fechado = processo terminou.
    });

    let tail = Arc::new(Mutex::new(VecDeque::new()));
    let tail2 = tail.clone();
    tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            log::debug!("claude stderr: {line}");
            if let Ok(mut t) = tail2.lock() {
                if t.len() >= STDERR_TAIL {
                    t.pop_front();
                }
                t.push_back(line);
            }
        }
    });

    Ok(Worker {
        id,
        child,
        io: Some(Io { stdin, rx }),
        token: None,
        cfg_file: None,
        stderr_tail: tail,
        job,
    })
}

impl Worker {
    /// Últimas linhas do stderr (diagnóstico).
    pub fn stderr_summary(&self) -> String {
        self.stderr_tail
            .lock()
            .map(|t| {
                t.iter()
                    .rev()
                    .take(3)
                    .rev()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(" | ")
            })
            .unwrap_or_default()
    }

    /// Mata o processo e, com job (Windows), toda a árvore dele.
    pub fn kill(&mut self) {
        log::debug!("encerrando o worker {}", self.id);
        if let Some(j) = &self.job {
            j.terminate();
        }
        let _ = self.child.start_kill();
    }

    #[cfg(test)]
    pub fn pid(&self) -> Option<u32> {
        self.child.id()
    }

    /// Espera o `init` ou, se ele não vier, o período de graça com o processo vivo.
    pub async fn warm_up(&mut self) -> Result<(), String> {
        let Some(io) = self.io.as_mut() else {
            return Err("worker sem io".into());
        };
        let wait_init = async {
            loop {
                match io.rx.recv().await {
                    Some(Parsed::Init) => return Ok(()),
                    Some(_) => {}
                    None => return Err(()),
                }
            }
        };
        match tokio::time::timeout(WARM_GRACE, wait_init).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(())) => Err(self.exit_reason().await),
            Err(_) => match self.child.try_wait() {
                Ok(None) => Ok(()),
                _ => Err(self.exit_reason().await),
            },
        }
    }

    pub async fn exit_reason(&mut self) -> String {
        // Dá um instante para o leitor de stderr drenar.
        tokio::time::sleep(Duration::from_millis(100)).await;
        let status = self.child.try_wait().ok().flatten();
        let tail = self.stderr_summary();
        match (status, tail.is_empty()) {
            (Some(s), true) => format!("o Claude CLI encerrou ({s})"),
            (Some(s), false) => format!("o Claude CLI encerrou ({s}): {tail}"),
            (None, true) => "o Claude CLI encerrou".into(),
            (None, false) => format!("o Claude CLI encerrou: {tail}"),
        }
    }
}

impl Io {
    /// Pede ao claude que encerre o turno atual mantendo a sessão (stream-json `control_request`).
    pub async fn interrupt(&mut self, request_id: &str) -> std::io::Result<()> {
        let mut line = json!({
            "type": "control_request",
            "request_id": request_id,
            "request": {"subtype": "interrupt"}
        })
        .to_string();
        line.push('\n');
        self.stdin.write_all(line.as_bytes()).await?;
        self.stdin.flush().await
    }

    /// Envia uma mensagem de usuário (uma linha JSON).
    pub async fn send(&mut self, text: &str) -> std::io::Result<()> {
        let mut line = json!({"type":"user","message":{"role":"user","content":text}}).to_string();
        line.push('\n');
        self.stdin.write_all(line.as_bytes()).await?;
        self.stdin.flush().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn args_without_mcp() {
        let spec = SpawnSpec {
            claude: "claude".into(),
            model: "haiku".into(),
            system_prompt: "p".into(),
            mcp_config: None,
        };
        let a = build_args(&spec);
        assert!(a.windows(2).any(|w| w == ["--model", "haiku"]));
        assert!(a.windows(2).any(|w| w == ["--tools", WEB_TOOLS]));
        assert!(a.windows(2).any(|w| w == ["--allowedTools", WEB_TOOLS]));
        assert!(!a.iter().any(|x| x == "--mcp-config"));
        assert!(!a.iter().any(|x| x == "--bare"));
    }

    #[test]
    fn args_with_mcp() {
        let spec = SpawnSpec {
            claude: "claude".into(),
            model: "haiku".into(),
            system_prompt: "p".into(),
            mcp_config: Some("x.json".into()),
        };
        let a = build_args(&spec);
        assert!(a.windows(2).any(|w| w == ["--mcp-config", "x.json"]));
        assert!(a.iter().any(|x| x == "--strict-mcp-config"));
        assert!(
            a.windows(2)
                .any(|w| w == ["--allowedTools", "WebSearch,WebFetch,mcp__spark__*"])
        );
    }

    /// Prova: matar o worker mata a árvore inteira (claude + spark-mcp + o que mais houver).
    /// Rodar com: `cargo test -p spark -- --ignored --nocapture real_kill_tree`
    #[cfg(windows)]
    #[tokio::test]
    #[ignore]
    async fn real_kill_tree() {
        use super::super::job::testutil::{alive, descendants};
        let claude = resolve_claude("claude").expect("claude não encontrado");
        // $CARGO_MANIFEST_DIR/../target/debug/spark-mcp.exe (layout de build custom: current_exe não serve).
        let mcp_exe =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/debug/spark-mcp.exe");
        let mcp_config = if mcp_exe.is_file() {
            let p = std::env::temp_dir().join("spark-mcp-killtest.json");
            let cfg =
                json!({"mcpServers":{"spark":{"command": mcp_exe.to_string_lossy(), "args": []}}});
            std::fs::write(&p, cfg.to_string()).unwrap();
            Some(p)
        } else {
            println!("spark-mcp.exe não encontrado; testando sem MCP");
            None
        };
        let has_mcp = mcp_config.is_some();
        let spec = SpawnSpec {
            claude,
            model: "haiku".into(),
            system_prompt: "Responda curto.".into(),
            mcp_config,
        };
        let mut w = spawn(&spec, 1).expect("spawn");
        w.warm_up().await.expect("warm_up");
        let root = w.pid().expect("pid");
        // Uma mensagem força a inicialização completa (MCP, hooks).
        let mut io = w.io.take().expect("io");
        io.send("Diga apenas: ok").await.expect("send");
        let mut tree = Vec::new();
        let t0 = std::time::Instant::now();
        while t0.elapsed() < Duration::from_secs(40) {
            tree = descendants(root);
            if !has_mcp || tree.iter().any(|(_, n)| n.starts_with("spark-mcp")) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        println!("árvore ANTES do kill (pid, nome): {tree:?}");
        assert!(
            tree.iter().any(|(p, _)| *p == root),
            "claude deveria existir"
        );
        if has_mcp {
            assert!(
                tree.iter().any(|(_, n)| n.starts_with("spark-mcp")),
                "spark-mcp deveria existir"
            );
        }
        let pids: Vec<u32> = tree.iter().map(|(p, _)| *p).collect();
        w.kill();
        tokio::time::sleep(Duration::from_millis(1000)).await;
        let survivors = alive(&pids);
        println!(
            "sobreviventes DEPOIS do kill: {survivors:?} (de {} processos)",
            pids.len()
        );
        assert!(survivors.is_empty());
    }

    /// Prova do `interrupt`: pergunta longa, interrompe depois do 1º delta de TEXTO, confere que o turno
    /// encerra (control_response + result) e que o MESMO processo lembra da pergunta anterior.
    /// Rodar com: `cargo test -p spark -- --ignored --nocapture real_interrupt`
    #[tokio::test]
    #[ignore]
    async fn real_interrupt_keeps_session() {
        use std::time::Instant;
        let claude = resolve_claude("claude").expect("claude não encontrado");
        let spec = SpawnSpec {
            claude,
            model: "haiku".into(),
            system_prompt: "Responda sempre em português.".into(),
            mcp_config: None,
        };
        let mut w = spawn(&spec, 1).expect("spawn");
        w.warm_up().await.expect("warm_up");
        let mut io = w.io.take().expect("io");

        io.send("Minha palavra secreta é ABACAXI-42. Escreva um texto longo, de uns 600 palavras, sobre a história do café.")
            .await
            .expect("send");
        let t0 = Instant::now();
        let mut deltas = 0;
        loop {
            let ev = tokio::time::timeout(Duration::from_secs(60), io.rx.recv())
                .await
                .expect("timeout")
                .expect("processo caiu");
            if matches!(ev, Parsed::Delta(_)) {
                deltas += 1;
                if deltas == 3 {
                    break;
                }
            }
        }
        println!(
            "3º delta de texto aos {} ms; enviando interrupt",
            t0.elapsed().as_millis()
        );
        let t1 = Instant::now();
        io.interrupt("req_int_1").await.expect("interrupt");
        let mut after = 0;
        let result = loop {
            let ev = tokio::time::timeout(Duration::from_secs(10), io.rx.recv())
                .await
                .expect("o turno interrompido deveria encerrar")
                .expect("processo caiu");
            match ev {
                Parsed::Result(r) => break r,
                Parsed::Delta(_) => after += 1,
                _ => {}
            }
        };
        println!(
            "result do turno interrompido após {} ms (ok={}, texto={:?}); deltas depois do interrupt: {after}",
            t1.elapsed().as_millis(),
            result.ok,
            result.text.chars().take(60).collect::<String>()
        );

        // Mesmo processo, mesma sessão: ele deve lembrar.
        while io.rx.try_recv().is_ok() {}
        io.send("Qual era a minha palavra secreta? Responda só com ela.")
            .await
            .expect("send 2");
        let answer = loop {
            let ev = tokio::time::timeout(Duration::from_secs(60), io.rx.recv())
                .await
                .expect("timeout 2")
                .expect("processo caiu");
            if let Parsed::Result(r) = ev {
                break r;
            }
        };
        println!("resposta ao 2º turno: {:?}", answer.text);
        assert!(answer.ok);
        assert!(
            answer.text.contains("ABACAXI"),
            "perdeu o contexto: {:?}",
            answer.text
        );
        w.kill();
    }

    /// Teste real: sobe o claude (Haiku), manda 2 mensagens e mede o tempo até o 1º delta.
    /// Rodar com: `cargo test -p spark -- --ignored --nocapture real_claude`
    #[tokio::test]
    #[ignore]
    async fn real_claude_two_turns() {
        use std::time::Instant;
        let claude = resolve_claude("claude").expect("claude não encontrado");
        let spec = SpawnSpec {
            claude,
            model: "haiku".into(),
            system_prompt: super::super::config::DEFAULT_SYSTEM_PROMPT.into(),
            mcp_config: None,
        };
        let t0 = Instant::now();
        let mut w = spawn(&spec, 1).expect("spawn");
        w.warm_up().await.expect("warm_up");
        println!("aquecimento: {} ms", t0.elapsed().as_millis());

        let mut io = w.io.take().expect("io");
        for (i, msg) in [
            "Diga apenas: olá",
            "Qual é a capital da França? Responda em uma palavra.",
        ]
        .iter()
        .enumerate()
        {
            let t = Instant::now();
            io.send(msg).await.expect("send");
            let mut first = None;
            let mut text = String::new();
            loop {
                let ev = tokio::time::timeout(Duration::from_secs(60), io.rx.recv())
                    .await
                    .expect("timeout")
                    .expect("processo caiu");
                match ev {
                    Parsed::Delta(d) => {
                        first.get_or_insert_with(|| t.elapsed());
                        text.push_str(&d);
                    }
                    Parsed::Result(r) => {
                        println!(
                            "turno {}: 1º delta = {:?} ms, total = {} ms, ok = {}, texto = {:?}",
                            i + 1,
                            first.map(|d| d.as_millis()),
                            t.elapsed().as_millis(),
                            r.ok,
                            r.text
                        );
                        assert!(r.ok, "{}", r.text);
                        assert!(!r.text.is_empty());
                        break;
                    }
                    _ => {}
                }
            }
        }
        w.kill();
    }
}
