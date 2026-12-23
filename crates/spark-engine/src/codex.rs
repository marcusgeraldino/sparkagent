//! Codex CLI pelo `codex app-server` (JSON-RPC por linha).

#[cfg(test)]
mod tests;
mod turn;

use crate::launcher::Launcher;
use crate::proc::Proc;
use crate::{
    Command, Event, Input, Io, ModelInfo, Provider, SpawnSpec, TempFile, TurnResult, Worker,
    workdir, write_line,
};
use serde_json::{Map, Value, json};
use std::collections::{HashSet, VecDeque};
use std::ffi::OsString;
use std::hash::{BuildHasher, Hasher};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, BufReader, Lines};
use tokio::process::{ChildStdin, ChildStdout};
use tokio::sync::mpsc;
use tokio::time::{Instant as Deadline, timeout};
use turn::{Turn, error_text};

const PROTOCOL_ERROR: &str = "O Codex retornou uma resposta inválida.";
const CLOSED: &str = "O processo do Codex encerrou.";
const LOGIN: &str = "Entre na sua conta com `codex login` e tente novamente.";
const UPDATE_CODEX: &str =
    "Esta versão do Codex CLI é incompatível com o Spark. Atualize o Codex CLI e tente novamente.";
const OPENAI: &str = "openai";
const CONTROL_TIMEOUT: Duration = Duration::from_secs(15);
const STARTUP_TIMEOUT: Duration = Duration::from_secs(25);

// As flags valem desde a inicialização, antes de criar a conversa.
const DISABLED: &[&str] = &[
    "agent_message_board",
    "agent_message_board_mcp",
    "apps",
    "apps_early_resource_discovery",
    "auth_elicitation",
    "browser_annotation_api",
    "browser_use",
    "browser_use_external",
    "browser_use_full_cdp_access",
    // O host interno continua disponível para rotear chamadas MCP.
    "code_mode",
    "code_mode_only",
    "computer_use",
    "config_tools",
    "default_mode_request_user_input",
    "external_agent_memory_import",
    "goals",
    "guardian_approval",
    "hooks",
    "host_skills_read",
    "image_generation",
    "in_app_browser",
    "in_app_local_automation",
    "js_repl",
    "mcp_lazy_stdio_startup",
    "memories",
    "mentions_v2",
    "multi_agent",
    "multi_agent_v2",
    "multi_environment_mcp",
    "network_proxy",
    "pets",
    "plugins",
    "remote_control",
    "remote_plugin",
    "request_permissions_tool",
    "runtime_agent_instances",
    "send_async_message",
    "send_message_to_user_async",
    "shell_snapshot",
    "shell_tool",
    "skill_mcp_dependency_install",
    "sleep_tool",
    "tool_suggest",
    "undo",
    "unified_exec",
    "unified_exec_tty",
    "view_image",
    "workspace_dependencies",
];

fn server_args() -> Vec<OsString> {
    let mut args = vec!["app-server".into(), "--stdio".into()];
    for feature in DISABLED {
        args.extend(["--disable".into(), (*feature).into()]);
    }
    for setting in [
        "approval_policy='never'",
        "sandbox_mode='read-only'",
        "allow_login_shell=false",
        "notify=[]",
        "model_provider='openai'",
        "openai_base_url=''",
        "chatgpt_base_url='https://chatgpt.com/backend-api/'",
        "analytics.enabled=false",
        "feedback.enabled=false",
        "otel.log_user_prompt=false",
        "otel.log_sse_deltas=false",
        "otel.exporter='none'",
        "otel.trace_exporter='none'",
        "otel.metrics_exporter='none'",
        "instructions=''",
        "developer_instructions=''",
        "compact_prompt=''",
        "project_doc_max_bytes=0",
        "project_doc_fallback_filenames=[]",
        "skills.include_instructions=false",
        "cloud.skills.enabled=false",
        "orchestrator.mcp.enabled=false",
        "experimental_thread_store.type='local'",
        "history.persistence='none'",
    ] {
        args.extend(["-c".into(), setting.into()]);
    }
    args
}

fn open_server(
    launcher: &Launcher,
    cwd: &Path,
    extra_env: &[(OsString, OsString)],
) -> Result<(Proc, Rpc, TempFile), String> {
    open_server_with(launcher, cwd, extra_env, |_| {})
}

fn open_server_with(
    launcher: &Launcher,
    cwd: &Path,
    extra_env: &[(OsString, OsString)],
    prepare_args: impl FnOnce(&mut Vec<OsString>),
) -> Result<(Proc, Rpc, TempFile), String> {
    let mut env = vec![("RUST_LOG".into(), "off".into())];
    env.extend_from_slice(extra_env);
    // O banco de diagnóstico do app-server pode gravar mensagens mesmo com RUST_LOG=off.
    // Um arquivo no caminho reservado ao diretório desativa esse banco sem mexer no login.
    let nonce = std::collections::hash_map::RandomState::new()
        .build_hasher()
        .finish();
    let path = std::env::temp_dir().join(format!("spark-codex-sem-log-{nonce:016x}"));
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|_| "Não foi possível desativar o log do Codex.")?;
    let log_block = TempFile(path);
    let mut args = server_args();
    args.extend(["--log-dir".into(), log_block.0.as_os_str().into()]);
    prepare_args(&mut args);
    let (proc, stdin, stdout) = Proc::spawn("o Codex CLI", launcher, &args, &env, cwd)?;
    Ok((
        proc,
        Rpc {
            stdin,
            lines: BufReader::new(stdout).lines(),
            id: 0,
            allow_spark: None,
            launch: Launch {
                launcher: launcher.clone(),
                cwd: cwd.into(),
                args,
                env,
            },
        },
        log_block,
    ))
}

struct Launch {
    launcher: Launcher,
    cwd: PathBuf,
    args: Vec<OsString>,
    env: Vec<(OsString, OsString)>,
}

impl Launch {
    async fn diagnose_exit(&self) -> &'static str {
        // O Proc do worker fica com o núcleo. Consulte o mesmo CLI sem abrir uma conversa.
        let diagnose = async {
            let (mut proc, stdin, mut stdout) = Proc::spawn(
                "o Codex CLI",
                &self.launcher,
                &self.args,
                &self.env,
                &self.cwd,
            )
            .ok()?;
            drop(stdin);
            tokio::io::copy(&mut stdout, &mut tokio::io::sink())
                .await
                .ok()?;
            let reason = proc.exit_reason("O Codex").await;
            Some(if rejected_startup_option(&reason) {
                UPDATE_CODEX
            } else {
                CLOSED
            })
        };
        timeout(Duration::from_secs(2), diagnose)
            .await
            .ok()
            .flatten()
            .unwrap_or(CLOSED)
    }
}

fn rejected_startup_option(stderr: &str) -> bool {
    let stderr = stderr.to_ascii_lowercase();
    let option_error = [
        "unknown feature flag",
        "unknown argument",
        "unexpected argument",
        "unrecognized option",
        "unknown option",
        "unrecognized subcommand",
    ]
    .iter()
    .any(|reason| stderr.contains(reason));
    // O resumo do Proc pode conter só as últimas linhas de um erro do Clap.
    option_error || (stderr.contains("usage:") && stderr.contains("try '--help'"))
}

struct Rpc {
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    id: u64,
    allow_spark: Option<bool>,
    launch: Launch,
}

impl Rpc {
    async fn write(&mut self, message: Value) -> Result<(), String> {
        timeout(
            CONTROL_TIMEOUT,
            write_line(&mut self.stdin, message.to_string()),
        )
        .await
        .map_err(|_| "O Codex parou de receber pedidos.")?
        .map_err(|_| CLOSED.into())
    }

    async fn read(&mut self) -> Result<Value, String> {
        let line = self
            .lines
            .next_line()
            .await
            .map_err(|_| PROTOCOL_ERROR)?
            .ok_or(CLOSED)?;
        let message = parse_message(&line)?;
        if let Some(allow_spark) = self.allow_spark
            && message["method"] == "mcpServer/startupStatus/updated"
            && (!allow_spark || message["params"]["name"] != "spark")
        {
            return Err(
                "O Codex tentou iniciar um servidor MCP fora da configuração do Spark.".into(),
            );
        }
        Ok(message)
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<u64, String> {
        self.id += 1;
        let id = self.id;
        self.write(json!({"id": id, "method": method, "params": params}))
            .await?;
        Ok(id)
    }

    async fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.request(method, params).await?;
        loop {
            let message = self.read().await?;
            if let Some(reply) = server_reply(&message, None, None) {
                self.write(reply).await?;
            } else if message["id"].as_u64() == Some(id) {
                check_reply(
                    &message,
                    match method {
                        "thread/start" => "O Codex não conseguiu abrir a conversa.",
                        "model/list" => "O Codex não conseguiu listar os modelos.",
                        "config/read" => {
                            "Não foi possível conferir a configuração de segurança do Codex."
                        }
                        _ => "O Codex não conseguiu iniciar.",
                    },
                )?;
                return Ok(message["result"].clone());
            }
        }
    }

    async fn initialize(&mut self, experimental: bool) -> Result<(), String> {
        let result = self.call("initialize", json!({
            "clientInfo": {"name": "spark", "title": "Spark", "version": env!("CARGO_PKG_VERSION")},
            "capabilities": {"experimentalApi": experimental}
        })).await;
        if let Err(err) = result {
            return Err(if err == CLOSED {
                self.launch.diagnose_exit().await.into()
            } else {
                err
            });
        }
        self.write(json!({"method": "initialized"})).await
    }

    async fn effective_config(&mut self) -> Result<Value, String> {
        let cwd = self.launch.cwd.to_string_lossy().into_owned();
        let result = self.call("config/read", json!({"cwd": cwd})).await?;
        let config = &result["config"];
        if !config.is_object() {
            return Err(PROTOCOL_ERROR.into());
        }
        for key in [
            "model_catalog_json",
            "model_instructions_file",
            "experimental_compact_prompt_file",
        ] {
            if !config[key].is_null() {
                return Err(format!(
                    "O Spark exige a configuração padrão do Codex CLI para {key}. Remova essa opção da configuração do Codex para continuar."
                ));
            }
        }
        Ok(config.clone())
    }
}

fn parse_message(line: &str) -> Result<Value, String> {
    let message: Value = serde_json::from_str(line).map_err(|_| PROTOCOL_ERROR)?;
    let has_method = message.get("method").and_then(Value::as_str).is_some();
    let has_response = message["id"].as_u64().is_some()
        && (message.get("result").is_some() || message.get("error").is_some());
    if has_method || has_response {
        Ok(message)
    } else {
        Err(PROTOCOL_ERROR.into())
    }
}

fn check_reply(message: &Value, fallback: &str) -> Result<(), String> {
    if let Some(error) = message.get("error") {
        Err(error_text(error, fallback).into())
    } else {
        Ok(())
    }
}

fn server_reply(message: &Value, spark_thread: Option<&str>, turn: Option<&str>) -> Option<Value> {
    let id = message.get("id")?;
    let method = message["method"].as_str()?;
    let params = &message["params"];
    let result = match method {
        "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
            json!({"decision": "decline"})
        }
        "applyPatchApproval" | "execCommandApproval" => json!({"decision": "denied"}),
        "item/permissions/requestApproval" => json!({"permissions": {}, "scope": "turn"}),
        "item/tool/requestUserInput" => json!({"answers": {}}),
        "item/tool/call" => json!({"success": false, "contentItems": []}),
        "mcpServer/elicitation/request" => {
            // O Spark confirma ações pelo próprio canal. Só aceitamos formulário vazio dele.
            let same_turn =
                params["turnId"].is_null() || (turn.is_some() && params["turnId"].as_str() == turn);
            let empty_form = params["mode"] == "form"
                && params["requestedSchema"]["properties"]
                    .as_object()
                    .is_some_and(Map::is_empty)
                && (params["requestedSchema"]["required"].is_null()
                    || params["requestedSchema"]["required"]
                        .as_array()
                        .is_some_and(Vec::is_empty));
            if params["serverName"] == "spark"
                && spark_thread.is_some()
                && params["threadId"].as_str() == spark_thread
                && same_turn
                && empty_form
            {
                json!({"action": "accept", "content": {}})
            } else {
                json!({"action": "decline"})
            }
        }
        _ => {
            return Some(json!({"id": id, "error": {
                "code": -32000, "message": "Pedido negado pelo Spark."
            }}));
        }
    };
    Some(json!({"id": id, "result": result}))
}

fn thread_params(spec: &SpawnSpec, cwd: &Path, config: &Value) -> Result<Value, String> {
    let inherited = match config.get("mcp_servers") {
        Some(Value::Object(servers)) => Some(servers),
        None | Some(Value::Null) if config.is_object() => None,
        _ => return Err(PROTOCOL_ERROR.into()),
    };
    let mut servers: Map<String, Value> = inherited
        .into_iter()
        .flat_map(Map::keys)
        .map(|name| (name.clone(), json!({"enabled": false})))
        .collect();
    if let Some(mcp) = &spec.mcp {
        // O Codex mescla campos da configuração de um mesmo servidor, inclusive o ambiente.
        if servers.contains_key("spark") {
            return Err("A configuração do Codex já tem um servidor MCP chamado spark. Renomeie essa entrada para usar as ferramentas do Spark.".into());
        }
        let env: Map<String, Value> = mcp
            .env
            .iter()
            .map(|(k, v)| (k.clone(), json!(v.0)))
            .collect();
        servers.insert(
            "spark".into(),
            json!({
                "enabled": true,
                "command": mcp.command.to_string_lossy(),
                "args": [],
                "env": env,
                "required": true,
                "default_tools_approval_mode": "approve",
            }),
        );
    }
    let mut params = json!({
        "cwd": cwd.to_string_lossy(),
        "ephemeral": true,
        "sandbox": "read-only",
        "approvalPolicy": "never",
        // Sem ambiente de execução, apply_patch não tem sistema de arquivos para usar.
        "environments": [],
        "useSearchMcp": false,
        "modelProvider": OPENAI,
        "baseInstructions": spec.system_prompt,
        "developerInstructions": "",
        "config": {
            "model_reasoning_effort": "low",
            "web_search": "live",
            "mcp_servers": servers,
        }
    });
    if !spec.model.is_empty() {
        params["model"] = json!(spec.model);
    }
    Ok(params)
}

async fn start_session(rpc: &mut Rpc, spec: &SpawnSpec, cwd: &Path) -> Result<String, String> {
    rpc.initialize(true).await?;
    let effective = rpc.effective_config().await?;
    let account = rpc
        .call("account/read", json!({"refreshToken": false}))
        .await?;
    if account["requiresOpenaiAuth"] == true && account["account"].is_null() {
        return Err(LOGIN.into());
    }
    // A tabela MCP é mesclada com a config do usuário. Desligue cada servidor efetivo.
    let params = thread_params(spec, cwd, &effective)?;
    rpc.allow_spark = Some(spec.mcp.is_some());
    let started = rpc.call("thread/start", params).await?;
    if started["approvalPolicy"] != "never"
        || started["sandbox"]["type"] != "readOnly"
        || !started["thread"]["environments"]
            .as_array()
            .is_some_and(Vec::is_empty)
    {
        return Err("O Codex não aceitou as restrições de segurança do Spark.".into());
    }
    if started["modelProvider"] != OPENAI {
        return Err("O Codex não aceitou o provedor OpenAI exigido pelo Spark.".into());
    }
    let thread = required_id(&started["thread"])?;
    if spec.mcp.is_some() {
        // A abertura da thread pode responder enquanto o Spark ainda está iniciando.
        let status = rpc
            .call(
                "mcpServerStatus/list",
                json!({
                    "threadId": thread, "serverName": "spark",
                }),
            )
            .await?;
        let ready = status["data"].as_array().is_some_and(|servers| {
            servers.iter().any(|server| {
                server["name"] == "spark"
                    && server["tools"]
                        .as_object()
                        .is_some_and(|tools| !tools.is_empty())
            })
        });
        if !ready {
            return Err("Não foi possível carregar as ferramentas do Spark no Codex.".into());
        }
    }
    Ok(thread.into())
}

fn required_id(object: &Value) -> Result<&str, String> {
    object["id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| PROTOCOL_ERROR.into())
}

pub fn spawn(spec: &SpawnSpec, id: u64) -> Result<Worker, String> {
    let launcher = spec.launcher.as_ref().ok_or("Codex CLI não encontrado.")?;
    let cwd = workdir();
    let (proc, mut rpc, log_block) = open_server(launcher, &cwd, &[])?;
    let (input, mut commands) = mpsc::unbounded_channel();
    let (events, rx) = mpsc::unbounded_channel();
    let spec = spec.clone();
    tokio::spawn(async move {
        let startup = tokio::select! {
            _ = events.closed() => return,
            started = timeout(STARTUP_TIMEOUT, start_session(&mut rpc, &spec, &cwd)) => {
                started.unwrap_or_else(|_| Err("O Codex demorou demais para iniciar.".into()))
            }
        };
        let mut driver = Driver::default();
        let result = match startup {
            Ok(thread) => {
                if events.send(Event::Init).is_err() {
                    return;
                }
                driver
                    .run(
                        &mut rpc,
                        &thread,
                        spec.mcp.is_some(),
                        &mut commands,
                        &events,
                    )
                    .await
            }
            Err(err) => Err(err),
        };
        if let Err(err) = result {
            // Antes do Failed, conclua todos os sends aceitos pelo canal.
            commands.close();
            driver.fail(&err, &mut commands, &events);
            let _ = events.send(Event::Failed(err));
        }
    });
    Ok(Worker {
        id,
        provider: Provider::Codex,
        io: Some(Io {
            input: Input::Driver(input),
            rx,
        }),
        token: None,
        proc: Some(proc),
        cfg_file: Some(log_block),
    })
}

#[derive(Default)]
struct Driver {
    active: Option<Active>,
    queued: VecDeque<String>,
    last_turn: Option<String>,
}

struct Active {
    start_request: u64,
    started: Instant,
    deadline: Option<Deadline>,
    interrupt: Interrupt,
    turn: Turn,
}

#[derive(PartialEq)]
enum Interrupt {
    None,
    Pending,
    Sent,
}

impl Driver {
    async fn run(
        &mut self,
        rpc: &mut Rpc,
        thread: &str,
        has_spark: bool,
        commands: &mut mpsc::UnboundedReceiver<Command>,
        events: &mpsc::UnboundedSender<Event>,
    ) -> Result<(), String> {
        let mut commands_open = true;
        loop {
            if !commands_open && self.active.is_none() && self.queued.is_empty() {
                return Ok(());
            }
            if self.active.is_none()
                && let Some(text) = self.queued.pop_front()
            {
                let mut active = Active {
                    start_request: 0,
                    started: Instant::now(),
                    deadline: Some(Deadline::now() + CONTROL_TIMEOUT),
                    interrupt: Interrupt::None,
                    turn: Turn::default(),
                };
                let request = rpc
                    .request(
                        "turn/start",
                        json!({
                            "threadId": thread,
                            "input": [{"type": "text", "text": text, "text_elements": []}],
                        }),
                    )
                    .await;
                active.start_request = request.as_ref().copied().unwrap_or_default();
                self.active = Some(active);
                request?;
            }

            let deadline = self.active.as_ref().and_then(|active| active.deadline);
            tokio::select! {
                _ = events.closed() => return Ok(()),
                command = commands.recv(), if commands_open => match command {
                    Some(Command::Send(text)) => self.queued.push_back(text),
                    Some(Command::Interrupt) => {
                        if let Some(active) = &mut self.active && active.interrupt == Interrupt::None {
                            active.interrupt = Interrupt::Pending;
                            active.deadline = Some(Deadline::now() + CONTROL_TIMEOUT);
                        }
                    }
                    None => commands_open = false,
                },
                message = rpc.read() => self.on_message(rpc, message?, thread, has_spark, events).await?,
                _ = wait_deadline(deadline) => return Err("O Codex demorou demais para responder ao pedido.".into()),
            }

            // turn/started pode fornecer o ID antes da resposta a turn/start.
            if let Some(active) = &mut self.active
                && active.interrupt == Interrupt::Pending
                && let Some(id) = active.turn.id.as_deref()
            {
                rpc.request("turn/interrupt", json!({"threadId": thread, "turnId": id}))
                    .await?;
                active.interrupt = Interrupt::Sent;
            }
        }
    }

    async fn on_message(
        &mut self,
        rpc: &mut Rpc,
        message: Value,
        thread: &str,
        has_spark: bool,
        events: &mpsc::UnboundedSender<Event>,
    ) -> Result<(), String> {
        let turn_id = self
            .active
            .as_ref()
            .and_then(|active| active.turn.id.as_deref());
        if let Some(reply) = server_reply(&message, has_spark.then_some(thread), turn_id) {
            return rpc.write(reply).await;
        }
        let method = message["method"].as_str();
        let params = &message["params"];
        let Some(active) = &mut self.active else {
            return Ok(());
        };
        let mut result = None;
        if message["id"].as_u64() == Some(active.start_request) {
            match check_reply(&message, "O Codex não conseguiu iniciar a resposta.") {
                Ok(()) => {
                    active.set_id(required_id(&message["result"]["turn"])?)?;
                    if active.interrupt == Interrupt::None {
                        active.deadline = None;
                    }
                }
                Err(text) => result = Some(turn_result(false, text, active.started)),
            }
        } else if params["threadId"] == thread
            && let Some(method) = method
        {
            if method == "turn/started" {
                let id = required_id(&params["turn"])?;
                if self.last_turn.as_deref() != Some(id) {
                    active.set_id(id)?;
                }
            }
            let elapsed = elapsed_ms(active.started);
            for event in active.turn.translate(method, params, elapsed)? {
                if let Event::Result(value) = event {
                    result = Some(value);
                } else if active.interrupt == Interrupt::None
                    || matches!(event, Event::ToolStart(_) | Event::ToolCalls(_))
                {
                    let _ = events.send(event);
                }
            }
        }
        if let Some(mut result) = result {
            if active.interrupt != Interrupt::None {
                result.ok = false;
                result.text = turn::INTERRUPTED.into();
            }
            self.last_turn = active.turn.id.take();
            self.active = None;
            let _ = events.send(Event::Result(result));
        }
        Ok(())
    }

    fn fail(
        &mut self,
        text: &str,
        commands: &mut mpsc::UnboundedReceiver<Command>,
        events: &mpsc::UnboundedSender<Event>,
    ) {
        if let Some(active) = self.active.take() {
            let _ = events.send(Event::Result(turn_result(
                false,
                text.into(),
                active.started,
            )));
        }
        let pending = self.queued.len()
            + std::iter::from_fn(|| commands.try_recv().ok())
                .filter(|command| matches!(command, Command::Send(_)))
                .count();
        for _ in 0..pending {
            let _ = events.send(Event::Result(TurnResult {
                ok: false,
                text: text.into(),
                duration_ms: None,
            }));
        }
    }
}

impl Active {
    fn set_id(&mut self, id: &str) -> Result<(), String> {
        match self.turn.id.as_deref() {
            None => self.turn.id = Some(id.into()),
            Some(previous) if previous == id => {}
            Some(_) => return Err(PROTOCOL_ERROR.into()),
        }
        Ok(())
    }
}

async fn wait_deadline(deadline: Option<Deadline>) {
    match deadline {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

fn elapsed_ms(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn turn_result(ok: bool, text: String, start: Instant) -> TurnResult {
    TurnResult {
        ok,
        text,
        duration_ms: Some(elapsed_ms(start)),
    }
}

pub async fn list_models(launcher: &Launcher) -> Result<Vec<ModelInfo>, String> {
    let (mut proc, mut rpc, _log_block) = open_server(launcher, &workdir(), &[])?;
    let result = timeout(CONTROL_TIMEOUT, read_models(&mut rpc)).await;
    proc.kill();
    result.map_err(|_| "O Codex demorou mais de 15 segundos para listar os modelos.")?
}

async fn read_models(rpc: &mut Rpc) -> Result<Vec<ModelInfo>, String> {
    rpc.initialize(false).await?;
    rpc.effective_config().await?;
    let mut models = Vec::new();
    let mut seen = HashSet::new();
    let mut cursor = Value::Null;
    loop {
        let page = rpc
            .call(
                "model/list",
                json!({"includeHidden": false, "cursor": cursor, "modelProvider": OPENAI}),
            )
            .await?;
        for model in page["data"].as_array().ok_or(PROTOCOL_ERROR)? {
            if model["hidden"] == true {
                continue;
            }
            let id = required_id(model)?;
            models.push(ModelInfo {
                id: id.into(),
                name: model["displayName"]
                    .as_str()
                    .filter(|name| !name.is_empty())
                    .unwrap_or(id)
                    .into(),
                detail: model["description"]
                    .as_str()
                    .filter(|detail| !detail.is_empty())
                    .map(str::to_owned),
            });
        }
        if page["nextCursor"].is_null() {
            return Ok(models);
        }
        let next = page["nextCursor"].as_str().ok_or(PROTOCOL_ERROR)?;
        if !seen.insert(next.to_owned()) {
            return Err(PROTOCOL_ERROR.into());
        }
        cursor = json!(next);
    }
}
