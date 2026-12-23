//! Claude Code: processo `claude -p` persistente, JSON por linha (`stream-json`).

pub mod parser;

use crate::proc::Proc;
use crate::{Input, Io, McpServer, ModelInfo, Provider, SpawnSpec, TempFile, Worker};
use parser::parse_line;
use serde_json::json;
use std::ffi::OsString;
use std::path::Path;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::mpsc;

/// Ferramentas embutidas do Claude Code liberadas: só pesquisa e leitura de páginas (sem Bash, sem arquivos).
pub const WEB_TOOLS: &str = "WebSearch,WebFetch";

fn build_args(spec: &SpawnSpec, mcp_config: Option<&Path>) -> Vec<String> {
    let model = if spec.model.is_empty() {
        Provider::Claude.default_model()
    } else {
        &spec.model
    };
    let mut a: Vec<String> = [
        "-p",
        "--model",
        model,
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
    if let Some(cfg) = mcp_config {
        a.push("--mcp-config".into());
        a.push(cfg.to_string_lossy().into_owned());
        a.push("--strict-mcp-config".into());
        allowed.push_str(",mcp__spark__*");
    }
    a.push("--allowedTools".into());
    a.push(allowed);
    a
}

/// JSON de configuração MCP de UM worker: o ambiente do `spark-mcp` leva o pipe e o token dele.
fn mcp_config_json(mcp: &McpServer) -> String {
    let mut server = json!({"command": mcp.command.to_string_lossy(), "args": []});
    if !mcp.env.is_empty() {
        server["env"] = mcp
            .env
            .iter()
            .map(|(k, v)| (k.clone(), json!(v.0)))
            .collect::<serde_json::Map<_, _>>()
            .into();
    }
    json!({"mcpServers": {"spark": server}}).to_string()
}

/// Escreve a config MCP num arquivo temporário novo (nome imprevisível: leva o token).
fn write_mcp_config(mcp: &McpServer, id: u64) -> std::io::Result<TempFile> {
    use std::hash::{BuildHasher, Hasher};
    let rand = std::collections::hash_map::RandomState::new()
        .build_hasher()
        .finish();
    let path = std::env::temp_dir().join(format!("spark-mcp-{id}-{rand:016x}.json"));
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    let file = TempFile(path);
    std::io::Write::write_all(&mut f, mcp_config_json(mcp).as_bytes())?;
    Ok(file)
}

/// Apaga configs MCP de execuções anteriores que não puderam ser limpas (queda do app).
pub fn remove_stale_configs() {
    let Ok(dir) = std::fs::read_dir(std::env::temp_dir()) else {
        return;
    };
    for e in dir.flatten() {
        let name = e.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("spark-mcp") && name.ends_with(".json") {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

pub fn models() -> Vec<ModelInfo> {
    [
        ("haiku", "Haiku", "O mais rápido"),
        ("sonnet", "Sonnet", "Equilíbrio entre rapidez e qualidade"),
        ("opus", "Opus", "O mais capaz; mais lento"),
    ]
    .map(|(id, name, detail)| ModelInfo {
        id: id.into(),
        name: name.into(),
        detail: Some(detail.into()),
    })
    .into()
}

/// Uma mensagem de usuário (uma linha JSON).
pub(crate) fn user_line(text: &str) -> String {
    json!({"type":"user","message":{"role":"user","content":text}}).to_string()
}

/// Pede ao claude que encerre o turno atual mantendo a sessão (stream-json `control_request`).
pub(crate) fn interrupt_line(request_id: &str) -> String {
    json!({
        "type": "control_request",
        "request_id": request_id,
        "request": {"subtype": "interrupt"}
    })
    .to_string()
}

pub fn spawn(spec: &SpawnSpec, id: u64) -> Result<Worker, String> {
    let launcher = spec.launcher.as_ref().ok_or("Claude CLI não encontrado")?;
    let cfg_file = spec.mcp.as_ref().and_then(|m| {
        write_mcp_config(m, id)
            .map_err(|e| log::warn!("config MCP não escrita ({e}); seguindo sem MCP"))
            .ok()
    });
    let args: Vec<OsString> = build_args(spec, cfg_file.as_ref().map(|f| f.0.as_path()))
        .into_iter()
        .map(Into::into)
        .collect();
    let (proc, stdin, stdout) =
        Proc::spawn("o Claude CLI", launcher, &args, &[], &std::env::temp_dir())?;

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
    Ok(Worker {
        id,
        provider: Provider::Claude,
        io: Some(Io {
            input: Input::Claude(stdin),
            rx,
        }),
        token: None,
        proc: Some(proc),
        cfg_file,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Event;
    use crate::launcher::{CLAUDE, Launcher, resolve};
    use std::time::Duration;

    fn spec(launcher: Launcher, prompt: &str, mcp: Option<McpServer>) -> SpawnSpec {
        SpawnSpec {
            provider: Provider::Claude,
            launcher: Some(launcher),
            model: "haiku".into(),
            system_prompt: prompt.into(),
            mcp,
            api: None,
        }
    }

    #[test]
    fn args_without_mcp() {
        let spec = spec("claude".into(), "p", None);
        let a = build_args(&spec, None);
        assert!(a.windows(2).any(|w| w == ["--model", "haiku"]));
        assert!(a.windows(2).any(|w| w == ["--tools", WEB_TOOLS]));
        assert!(a.windows(2).any(|w| w == ["--allowedTools", WEB_TOOLS]));
        assert!(!a.iter().any(|x| x == "--mcp-config"));
        assert!(!a.iter().any(|x| x == "--bare"));
    }

    #[test]
    fn args_with_mcp() {
        let spec = spec("claude".into(), "p", None);
        let a = build_args(&spec, Some(Path::new("x.json")));
        assert!(a.windows(2).any(|w| w == ["--mcp-config", "x.json"]));
        assert!(a.iter().any(|x| x == "--strict-mcp-config"));
        assert!(
            a.windows(2)
                .any(|w| w == ["--allowedTools", "WebSearch,WebFetch,mcp__spark__*"])
        );
    }

    /// Prova: matar o worker mata a árvore inteira (claude + spark-mcp + o que mais houver).
    /// Rodar com: `cargo test -p spark-engine -- --ignored --nocapture real_kill_tree`
    #[cfg(windows)]
    #[tokio::test]
    #[ignore]
    async fn real_kill_tree() {
        use crate::job::testutil::{alive, descendants};
        let claude = resolve(&CLAUDE, "claude").expect("claude não encontrado");
        // $CARGO_MANIFEST_DIR/../target/debug/spark-mcp.exe (layout de build custom: current_exe não serve).
        let mcp_exe =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/debug/spark-mcp.exe");
        let mcp = mcp_exe.is_file().then(|| McpServer {
            command: mcp_exe,
            env: Vec::new(),
        });
        let has_mcp = mcp.is_some();
        let spec = spec(claude, "Responda curto.", mcp);
        let mut w = spawn(&spec, 1).expect("spawn");
        w.warm_up().await.expect("warm_up");
        let root = w.root_pid().expect("pid");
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
    /// Rodar com: `cargo test -p spark-engine -- --ignored --nocapture real_interrupt`
    #[tokio::test]
    #[ignore]
    async fn real_interrupt_keeps_session() {
        use std::time::Instant;
        let claude = resolve(&CLAUDE, "claude").expect("claude não encontrado");
        let spec = spec(claude, "Responda sempre em português.", None);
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
            if matches!(ev, Event::Delta(_)) {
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
                Event::Result(r) => break r,
                Event::Delta(_) => after += 1,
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
            if let Event::Result(r) = ev {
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
    /// Rodar com: `cargo test -p spark-engine -- --ignored --nocapture real_claude`
    #[tokio::test]
    #[ignore]
    async fn real_claude_two_turns() {
        use std::time::Instant;
        let claude = resolve(&CLAUDE, "claude").expect("claude não encontrado");
        let spec = spec(claude, "Responda em português, curto.", None);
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
                    Event::Delta(d) => {
                        first.get_or_insert_with(|| t.elapsed());
                        text.push_str(&d);
                    }
                    Event::Result(r) => {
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

    #[test]
    fn mcp_config_carries_the_env() {
        let mut mcp = McpServer {
            command: "C:\\x\\spark-mcp.exe".into(),
            env: vec![("SPARK_CONFIRM_TOKEN".into(), crate::Secret("tok".into()))],
        };
        let v = |m: &McpServer| -> serde_json::Value {
            serde_json::from_str(&mcp_config_json(m)).unwrap()
        };
        let j = v(&mcp);
        assert_eq!(
            j["mcpServers"]["spark"]["env"]["SPARK_CONFIRM_TOKEN"],
            "tok"
        );
        // sem canal: nenhum env (o spark-mcp nega as ações sensíveis)
        mcp.env.clear();
        assert!(v(&mcp)["mcpServers"]["spark"].get("env").is_none());
    }
}
