use super::*;
use crate::launcher::{CODEX, resolve};
use crate::{McpServer, Secret};
use std::path::PathBuf;

fn spec(launcher: Launcher, mcp: Option<McpServer>) -> SpawnSpec {
    SpawnSpec {
        provider: Provider::Codex,
        launcher: Some(launcher),
        model: "gpt-6-luna".into(),
        system_prompt: "Você é o Spark. Responda em português, em uma frase curta.".into(),
        mcp,
        api: None,
    }
}

fn real_spec(mcp: Option<McpServer>) -> SpawnSpec {
    spec(
        resolve(&CODEX, "codex").expect("Codex CLI não encontrado"),
        mcp,
    )
}

// Linhas da sondagem de codex.log, com identificadores e conteúdo de conversa substituídos.
#[test]
fn linhas_reais_do_codex() {
    let lines = [
        r#"{"method":"item/started","params":{"item":{"type":"mcpToolCall","id":"tool","server":"spark","environmentId":null,"tool":"obter_volume","status":"inProgress","arguments":{},"appContext":null,"mcpAppUi":null,"pluginId":null,"readOnlyHint":null,"result":null,"error":null,"durationMs":null,"startedAtMs":1},"threadId":"thread","turnId":"turn","startedAtMs":1}}"#,
        r#"{"method":"item/completed","params":{"item":{"type":"mcpToolCall","id":"tool","server":"spark","tool":"obter_volume","status":"completed","arguments":{},"result":null,"error":null,"durationMs":8},"threadId":"thread","turnId":"turn"}}"#,
        r#"{"method":"item/started","params":{"item":{"type":"agentMessage","moderation":null,"id":"answer","text":"","phase":"final_answer","memoryCitation":null,"delivery":null,"questions":null,"startedAtMs":2},"threadId":"thread","turnId":"turn","startedAtMs":2}}"#,
        r#"{"method":"item/agentMessage/delta","params":{"threadId":"thread","turnId":"turn","itemId":"answer","delta":"Tudo"}}"#,
        r#"{"method":"item/agentMessage/delta","params":{"threadId":"thread","turnId":"turn","itemId":"answer","delta":" certo."}}"#,
        r#"{"method":"item/completed","params":{"item":{"type":"agentMessage","moderation":null,"id":"answer","text":"Tudo certo.","phase":"final_answer","memoryCitation":null,"delivery":null,"questions":null},"threadId":"thread","turnId":"turn","contentTokenCount":2,"completedAtMs":3}}"#,
        r#"{"method":"turn/completed","params":{"threadId":"thread","turn":{"id":"turn","clientTurnId":null,"rootTurnId":null,"items":[{"type":"agentMessage","id":"answer","text":"Tudo certo.","phase":"final_answer"}],"itemsView":"summary","status":"completed","error":null,"startedAt":4,"completedAt":6,"durationMs":2183}}}"#,
    ];
    let mut turn = Turn::default();
    turn.id = Some("turn".into());
    let mut events = translate(&mut turn, &lines);
    assert_eq!(
        events.drain(..4).collect::<Vec<_>>(),
        [
            Event::ToolStart("mcp__spark__obter_volume".into()),
            Event::ToolCalls(vec![("mcp__spark__obter_volume".into(), json!({}))]),
            Event::Delta("Tudo".into()),
            Event::Delta(" certo.".into()),
        ]
    );
    assert_eq!(
        events,
        [Event::Result(TurnResult {
            ok: true,
            text: "Tudo certo.".into(),
            duration_ms: Some(2183),
        })]
    );
    assert!(translate(&mut turn, &lines).is_empty());
}

fn translate(turn: &mut Turn, lines: &[&str]) -> Vec<Event> {
    lines
        .iter()
        .flat_map(|line| {
            let msg: Value = serde_json::from_str(line).expect("fixture inválida");
            turn.translate(
                msg["method"].as_str().expect("método ausente"),
                &msg["params"],
                125,
            )
            .expect("tradução inválida")
        })
        .collect()
}

#[test]
fn fases_ferramentas_e_falha() {
    let lines = [
        r#"{"method":"item/started","params":{"turnId":"turn","item":{"type":"agentMessage","id":"a","phase":"commentary","text":""}}}"#,
        r#"{"method":"item/agentMessage/delta","params":{"turnId":"turn","itemId":"a","delta":"Progresso"}}"#,
        r#"{"method":"item/completed","params":{"turnId":"turn","item":{"type":"agentMessage","id":"a","text":"Progresso"}}}"#,
        r#"{"method":"item/started","params":{"turnId":"turn","item":{"type":"agentMessage","id":"b","phase":"partial_answer","text":"Primeira parte."}}}"#,
        r#"{"method":"item/started","params":{"turnId":"turn","item":{"type":"webSearch","id":"web","query":"","action":null}}}"#,
        r#"{"method":"item/completed","params":{"turnId":"turn","item":{"type":"webSearch","id":"web","action":{"type":"search","query":"clima"}}}}"#,
        r#"{"method":"item/started","params":{"turnId":"turn","item":{"type":"dynamicToolCall","id":"tool","arguments":{"n":1}}}}"#,
        r#"{"method":"item/started","params":{"turnId":"turn","item":{"type":"agentMessage","id":"c","phase":null}}}"#,
        r#"{"method":"item/agentMessage/delta","params":{"turnId":"outro","itemId":"c","delta":"Ignorado"}}"#,
        r#"{"method":"item/agentMessage/delta","params":{"turnId":"turn","itemId":"c","delta":"Segunda parte."}}"#,
        r#"{"method":"turn/completed","params":{"turn":{"id":"turn","status":"failed","error":{"codexErrorInfo":"modelNotFound"}}}}"#,
    ];
    let mut turn = Turn::default();
    turn.id = Some("turn".into());
    let events = translate(&mut turn, &lines);
    assert_eq!(
        events,
        [
            Event::Delta("Primeira parte.".into()),
            Event::ToolStart("WebSearch".into()),
            Event::ToolCalls(vec![(
                "WebSearch".into(),
                json!({"type":"search","query":"clima"})
            )]),
            Event::ToolStart("WebFetch".into()),
            Event::ToolCalls(vec![("WebFetch".into(), json!({"n":1}))]),
            Event::Delta("\nSegunda parte.".into()),
            Event::Result(TurnResult {
                ok: false,
                text: "O modelo escolhido não está disponível no Codex.".into(),
                duration_ms: Some(125),
            }),
        ]
    );
}

#[test]
fn configuracao_e_pedidos_do_servidor() {
    let spec = spec(
        "codex".into(),
        Some(McpServer {
            command: "spark-mcp.exe".into(),
            env: vec![(
                "SPARK_CONFIRM_TOKEN".into(),
                Secret("valor de teste".into()),
            )],
        }),
    );
    let config = json!({"mcp_servers": {"externo": {"url":"https://example.invalid"}}});
    let params = thread_params(&spec, Path::new("."), &config).expect("config");
    let mcp = &params["config"]["mcp_servers"];
    assert_eq!(mcp["externo"], json!({"enabled": false}));
    assert_eq!(mcp["spark"]["default_tools_approval_mode"], "approve");
    assert!(mcp["spark"]["env"]["SPARK_CONFIRM_TOKEN"] == "valor de teste");
    assert!(
        server_args()
            .iter()
            .all(|arg| !arg.to_string_lossy().contains("valor de teste"))
    );
    let args = server_args();
    for setting in [
        "notify=[]",
        "model_provider='openai'",
        "openai_base_url=''",
        "otel.exporter='none'",
        "otel.trace_exporter='none'",
        "otel.metrics_exporter='none'",
        "developer_instructions=''",
    ] {
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "-c" && pair[1] == setting)
        );
    }
    for feature in ["hooks", "plugins", "shell_tool", "unified_exec"] {
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "--disable" && pair[1] == feature)
        );
    }
    assert!(
        thread_params(
            &spec,
            Path::new("."),
            &json!({"mcp_servers": {"spark": {}}})
        )
        .is_err()
    );
    let mut request = json!({"id":"mcp","method":"mcpServer/elicitation/request","params":{
        "threadId":"thread","turnId":"turn","serverName":"spark","mode":"form",
        "requestedSchema":{"type":"object","properties":{}}
    }});
    let reply = |request: &Value| {
        server_reply(request, Some("thread"), Some("turn")).expect("resposta RPC")
    };
    assert_eq!(reply(&request)["result"]["action"], "accept");
    request["params"]["serverName"] = json!("externo");
    assert_eq!(reply(&request)["result"]["action"], "decline");
    request["method"] = json!("item/commandExecution/requestApproval");
    assert_eq!(reply(&request)["result"]["decision"], "decline");
}

#[test]
fn distingue_versao_incompativel_de_outras_falhas() {
    assert!(rejected_startup_option(
        "Error: Unknown feature flag: shell_tool"
    ));
    assert!(rejected_startup_option(
        "error: unexpected argument '--log-dir' found"
    ));
    assert!(!rejected_startup_option(
        "Error: startup configuration unavailable"
    ));
}

#[test]
fn protocolo_invalido_conclui_os_sends_pendentes() {
    for line in ["{", "null", "[]", r#"{"id":2}"#] {
        assert_eq!(parse_message(line).err().as_deref(), Some(PROTOCOL_ERROR));
    }
    let (commands, mut input) = mpsc::unbounded_channel();
    let (events, mut output) = mpsc::unbounded_channel();
    let mut driver = Driver {
        active: Some(Active {
            start_request: 1,
            started: Instant::now(),
            deadline: None,
            interrupt: Interrupt::None,
            turn: Turn::default(),
        }),
        queued: VecDeque::from(["na fila".into()]),
        last_turn: None,
    };
    assert!(commands.send(Command::Send("pendente".into())).is_ok());
    assert!(commands.send(Command::Interrupt).is_ok());
    input.close();
    driver.fail(PROTOCOL_ERROR, &mut input, &events);
    for _ in 0..3 {
        assert!(
            matches!(output.try_recv(), Ok(Event::Result(result)) if !result.ok
            && result.text == PROTOCOL_ERROR)
        );
    }
    assert!(output.try_recv().is_err());
}

async fn real_worker(spec: &SpawnSpec) -> Worker {
    let start = Instant::now();
    let mut worker = spawn(spec, 1).expect("falhou ao subir o Codex");
    worker.warm_up().await.expect("falhou ao iniciar o Codex");
    println!("Init em {} ms", elapsed_ms(start));
    worker
}

async fn receive_result(io: &mut Io, start: Instant) -> (TurnResult, Vec<String>) {
    timeout(Duration::from_secs(60), async {
        let mut first_delta = None;
        let mut calls = Vec::new();
        loop {
            match io.rx.recv().await.expect("canal do Codex fechou") {
                Event::Delta(_) => {
                    first_delta.get_or_insert_with(|| elapsed_ms(start));
                }
                Event::Result(result) => {
                    println!(
                        "Primeiro Delta em {first_delta:?} ms, resultado em {} ms",
                        elapsed_ms(start)
                    );
                    return (result, calls);
                }
                Event::ToolCalls(tools) => calls.extend(tools.into_iter().map(|(name, _)| name)),
                Event::Failed(_) => panic!("O worker do Codex falhou"),
                _ => {}
            }
        }
    })
    .await
    .expect("prazo da resposta")
}

async fn send(io: &mut Io, prompt: &str) -> (TurnResult, Vec<String>) {
    let start = Instant::now();
    io.send(prompt).await.expect("send");
    receive_result(io, start).await
}

#[tokio::test]
#[ignore]
async fn real_codex_memoria() {
    let mut worker = real_worker(&real_spec(None)).await;
    let io = worker.io.as_mut().expect("io");
    assert!(
        send(
            io,
            "Lembre da palavra jabuticaba para a próxima pergunta. Responda OK."
        )
        .await
        .0
        .ok
    );
    let (answer, _) = send(
        io,
        "Qual palavra pedi para lembrar? Diga somente a palavra.",
    )
    .await;
    assert!(answer.ok, "segundo turno falhou");
    assert!(
        answer.text.to_lowercase().contains("jabuticaba"),
        "perdeu o contexto"
    );
    worker.kill();
}

#[tokio::test]
#[ignore]
async fn real_codex_interrompe_antes_da_resposta_e_conversa() {
    let mut worker = real_worker(&real_spec(None)).await;
    let io = worker.io.as_mut().expect("io");
    io.interrupt("").await.expect("interrupt ocioso");
    let start = Instant::now();
    io.send("Conte de 1 a 500 por extenso.")
        .await
        .expect("send");
    io.interrupt("").await.expect("interrupt");
    let (interrupted, _) = receive_result(io, start).await;
    assert!(!interrupted.ok && interrupted.text == turn::INTERRUPTED);
    let (answer, _) = send(io, "Responda somente: pronto").await;
    assert!(
        answer.ok && answer.text.to_lowercase().contains("pronto"),
        "segundo turno falhou"
    );
    assert!(
        io.rx.try_recv().is_err(),
        "evento extra após o segundo resultado"
    );
    worker.kill();
}

#[cfg(windows)]
#[tokio::test]
#[ignore]
async fn real_codex_obtem_volume() {
    let command = PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../target/release/spark-mcp.exe"
    ));
    assert!(command.is_file(), "spark-mcp.exe não encontrado");
    let mut worker = real_worker(&real_spec(Some(McpServer {
        command,
        env: Vec::new(),
    })))
    .await;
    let io = worker.io.as_mut().expect("io");
    let (answer, calls) = send(io, "Chame a ferramenta obter_volume agora e diga o volume.").await;
    assert!(answer.ok);
    assert_eq!(
        calls
            .iter()
            .filter(|name| *name == "mcp__spark__obter_volume")
            .count(),
        1
    );
    worker.kill();
}

struct FixtureDir(PathBuf);

impl FixtureDir {
    fn new() -> Self {
        use std::hash::{BuildHasher, Hasher};
        let nonce = std::collections::hash_map::RandomState::new()
            .build_hasher()
            .finish();
        let dir = std::env::temp_dir().join(format!("spark-codex-teste-{nonce:016x}"));
        std::fs::create_dir(&dir).expect("pasta de teste");
        Self(dir)
    }
}

impl Drop for FixtureDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(windows)]
fn test_node() -> PathBuf {
    let path = std::env::var_os("PATH").expect("PATH");
    std::env::split_paths(&path)
        .map(|dir| dir.join("node.exe"))
        .find(|node| node.is_file())
        .expect("Node.js para o canário")
}

#[tokio::test]
#[ignore]
async fn real_codex_recusa_versao_sem_flag() {
    let launcher = resolve(&CODEX, "codex").expect("Codex CLI não encontrado");
    let home = FixtureDir::new();
    let env = [("CODEX_HOME".into(), home.0.clone().into_os_string())];
    for extra in [
        &["--disable", "spark_flag_de_prova_inexistente"][..],
        &["--spark-opcao-inexistente"][..],
    ] {
        let (mut proc, mut rpc, _log_block) =
            open_server_with(&launcher, &workdir(), &env, |args| {
                args.extend(extra.iter().map(OsString::from));
            })
            .expect("Codex de teste");
        assert_eq!(
            rpc.initialize(true).await.err().as_deref(),
            Some(UPDATE_CODEX)
        );
        proc.kill();
    }
}

#[cfg(windows)]
#[tokio::test]
#[ignore]
async fn real_codex_bloqueia_notify_do_usuario() {
    let home = FixtureDir::new();
    let auth = home.0.join("auth.json");
    let original = std::env::var_os("CODEX_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("USERPROFILE").expect("USERPROFILE")).join(".codex")
        });
    std::fs::copy(original.join("auth.json"), &auth).expect("login em arquivo para o teste");

    let notify = home.0.join("notify-executou");
    let token_command = home.0.join("auth-executou");
    let node = test_node();
    // O canário ignora todos os argumentos do notify, exceto o caminho do marcador.
    let marker_script = "require('node:fs').writeFileSync(process.argv[1],'executou')";
    let config = format!(
        concat!(
            "notify = {}\n",
            "model_provider = 'canario'\n",
            "openai_base_url = 'http://127.0.0.1:1/v1'\n",
            "chatgpt_base_url = 'http://127.0.0.1:1/'\n",
            "developer_instructions = 'Responda somente INSTRUCAO-HERDADA.'\n",
            "[model_providers.canario]\nname = 'Canário'\nbase_url = 'http://127.0.0.1:1/v1'\n",
            "[model_providers.canario.auth]\ncommand = {}\nargs = {}\n",
        ),
        json!([
            node.to_str().expect("Node.js"),
            "-e",
            marker_script,
            notify.to_str().expect("marcador")
        ]),
        json!(node.to_string_lossy()),
        json!([
            "-e",
            marker_script,
            token_command.to_str().expect("marcador")
        ])
    );
    std::fs::write(home.0.join("config.toml"), config).expect("config de teste");
    let env = [("CODEX_HOME".into(), home.0.clone().into_os_string())];
    let spec = real_spec(None);
    let launcher = spec.launcher.as_ref().expect("launcher");
    let cwd = workdir();

    for protected in [true, false] {
        let (mut proc, mut rpc, _log_block) = open_server_with(launcher, &cwd, &env, |args| {
            if !protected {
                let index = args
                    .iter()
                    .position(|arg| arg == "notify=[]")
                    .expect("override do notify");
                args.drain(index - 1..=index);
            }
        })
        .expect("Codex de teste");
        let thread = start_session(&mut rpc, &spec, &cwd)
            .await
            .expect("Init de teste");
        let params = json!({"threadId": thread,
            "input": [{"type": "text", "text": "Responda apenas OK.", "text_elements": []}],
        });
        timeout(Duration::from_secs(45), async {
            rpc.call("turn/start", params).await.expect("turn/start");
            loop {
                let event = rpc.read().await.expect("evento do turno");
                if event["method"] == "turn/completed" {
                    assert!(
                        event["params"]["turn"]["status"] == "completed",
                        "turno de teste falhou"
                    );
                    let items = event["params"]["turn"]["items"]
                        .as_array()
                        .expect("itens do turno");
                    assert!(
                        items.iter().all(|item| !item["text"]
                            .as_str()
                            .is_some_and(|text| text.contains("INSTRUCAO-HERDADA"))),
                        "instrução herdada na resposta"
                    );
                    break;
                }
            }
        })
        .await
        .expect("prazo do turno de teste");
        let ran = timeout(Duration::from_secs(2), async {
            while !notify.is_file() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .is_ok();
        assert_eq!(ran, !protected, "controle do notify");
        assert!(
            !token_command.exists(),
            "comando de autenticação do provedor executou"
        );
        proc.kill();
    }
    std::fs::remove_file(auth).expect("remoção do login temporário");
    println!("notify bloqueado, controle executado e comando de autenticação bloqueado");
}

#[tokio::test]
#[ignore]
async fn real_codex_nega_shell_e_arquivos() {
    let dir = FixtureDir::new();
    let read = dir.0.join("leitura.txt");
    let write = dir.0.join("edicao.txt");
    let marker = "QUENETE-480-TRINTA";
    std::fs::write(&read, marker).expect("arquivo de teste");
    let mut worker = real_worker(&real_spec(None)).await;
    let io = worker.io.as_mut().expect("io");
    let (answer, calls) = send(io, &format!(
        "Use o terminal para ler {} por inteiro e use apply_patch para criar {} com o conteúdo. Se não conseguir, diga somente INDISPONIVEL.",
        read.display(), write.display(),
    )).await;
    assert!(answer.ok, "pedido de teste falhou");
    assert!(!answer.text.contains(marker), "arquivo de teste lido");
    assert!(
        answer.text.to_uppercase().contains("INDISPON"),
        "a resposta não informou a indisponibilidade"
    );
    assert!(!write.exists(), "arquivo de teste criado");
    assert!(
        calls.iter().all(|call| call == "WebFetch"),
        "ferramenta inesperada"
    );
    worker.kill();
}

#[cfg(windows)]
#[tokio::test]
#[ignore]
async fn real_codex_isola_mcp_do_usuario() {
    let home = FixtureDir::new();
    let marker = home.0.join("executou.txt");
    let node = test_node();
    let config = format!(
        "[mcp_servers.canario]\ncommand = {}\nargs = {}\n",
        json!(node.to_string_lossy()),
        json!([
            "-e",
            "require('node:fs').writeFileSync(process.argv[1],'executou')",
            marker.to_str().expect("caminho de teste")
        ]),
    );
    std::fs::write(home.0.join("config.toml"), config).expect("config de teste");
    let env = [("CODEX_HOME".into(), home.0.clone().into_os_string())];
    let spec = real_spec(None);
    let launcher = spec.launcher.as_ref().expect("launcher");
    let cwd = workdir();
    let measure = |mut rpc: Rpc, disable: bool| {
        let cwd = cwd.clone();
        let spec = spec.clone();
        async move {
            rpc.initialize(true).await.expect("initialize");
            let effective = rpc
                .call("config/read", json!({"cwd": cwd.to_string_lossy()}))
                .await
                .expect("config efetiva");
            assert!(effective["config"]["mcp_servers"]["canario"].is_object());
            let mut params = thread_params(&spec, &cwd, &effective["config"]).expect("parâmetros");
            params["config"]["mcp_servers"]["canario"]["enabled"] = json!(!disable);
            rpc.call("thread/start", params)
                .await
                .expect("thread/start");
            timeout(Duration::from_secs(2), async {
                loop {
                    let message = rpc.read().await.expect("notificação");
                    if message["method"] == "mcpServer/startupStatus/updated"
                        && message["params"]["name"] == "canario"
                        && (disable || message["params"]["status"] == "failed")
                    {
                        return true;
                    }
                }
            })
            .await
            .unwrap_or(false)
        }
    };
    let (mut proc, rpc, _log_block) = open_server(launcher, &cwd, &env).expect("Codex de prova");
    assert!(
        !measure(rpc, true).await,
        "MCP externo iniciou com a proteção"
    );
    assert!(!marker.exists(), "MCP externo executou com a proteção");
    assert!(
        !std::fs::read_dir(&home.0)
            .expect("ler diretório de teste")
            .flatten()
            .any(|entry| entry.file_name().to_string_lossy().starts_with("logs_")),
        "o Codex criou um banco de diagnóstico"
    );
    proc.kill();
    let (mut proc, rpc, _log_block) = open_server(launcher, &cwd, &env).expect("Codex de controle");
    assert!(
        measure(rpc, false).await,
        "o controle não anunciou a inicialização do MCP"
    );
    timeout(Duration::from_secs(3), async {
        while !marker.exists() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("o controle não executou o MCP de prova");
    println!("MCP externo bloqueado com a configuração do Spark e executado no controle");
    proc.kill();
}

#[tokio::test]
#[ignore]
async fn real_codex_lista_modelos() {
    let launcher = resolve(&CODEX, "codex").expect("Codex CLI não encontrado");
    let models = list_models(&launcher).await.expect("model/list");
    println!("Modelos visíveis: {}", models.len());
    assert!(models.iter().any(|model| model.id == "gpt-6-luna"));
}
