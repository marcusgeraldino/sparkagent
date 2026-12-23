//! O protocolo ACP sem E/S: entram linhas do CLI e pedidos do núcleo, saem eventos e linhas a escrever.

use super::config::{self, SPARK_TOOLS};
use super::{errors, guard};
use crate::{Command, Event, TurnResult};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Prazo para o CLI encerrar um turno cancelado; depois disto a sessão não é mais confiável.
const CANCEL_TIMEOUT: Duration = Duration::from_secs(10);
/// Erros passageiros seguidos, sem nenhuma resposta, antes de desistir do turno.
const MAX_STREAM_ERRORS: u32 = 4;

const INIT_ID: u64 = 1;
const NEW_ID: u64 = 2;
const SETUP_ID: u64 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Flavor {
    OpenCode,
    Antigravity,
}

impl Flavor {
    fn name(self) -> &'static str {
        match self {
            Flavor::OpenCode => "OpenCode",
            Flavor::Antigravity => "Antigravity",
        }
    }
}

/// O que o driver deve fazer, na ordem.
#[derive(Debug, PartialEq)]
pub(super) enum Action {
    Write(Value),
    Emit(Event),
}

pub(super) struct Settings {
    pub flavor: Flavor,
    pub cwd: PathBuf,
    pub mcp_servers: Value,
    pub system_prompt: String,
    pub model: String,
    /// Agente próprio do OpenCode.
    pub agent: String,
    /// Nome, imprevisível, do servidor MCP do spark nesta sessão.
    pub server: String,
    /// A `.gemini` desta sessão (Antigravity).
    pub gemini_dir: Option<PathBuf>,
}

#[derive(Debug, PartialEq)]
enum Stage {
    Initializing,
    Creating,
    Configuring,
    Ready,
}

struct Turn {
    rpc_id: u64,
    text: String,
    cancelled_at: Option<Instant>,
    /// O `Result` já saiu (erro detectado no stderr); só falta o CLI encerrar.
    done: bool,
    denied: bool,
    stream_errors: u32,
    started: Instant,
}

#[derive(Default)]
struct Tool {
    name: String,
    input: Value,
    /// `ToolStart` já saiu.
    started: bool,
    /// `ToolCalls` (o crédito da barreira) já saiu.
    credited: bool,
}

pub(super) struct Session {
    cfg: Settings,
    stage: Stage,
    session_id: String,
    queue: VecDeque<(String, Instant)>,
    turn: Option<Turn>,
    tools: HashMap<String, Tool>,
    next_id: u64,
    /// O CLI não aceita prompt de sistema: vai na frente da 1ª mensagem.
    prefix_prompt: bool,
    /// O modelo pedido não existe: o OpenCode trocaria por outro calado, então todo turno falha.
    no_model: bool,
}

impl Session {
    pub fn new(cfg: Settings) -> Self {
        Session {
            cfg,
            stage: Stage::Initializing,
            session_id: String::new(),
            queue: VecDeque::new(),
            turn: None,
            tools: HashMap::new(),
            next_id: SETUP_ID + 1,
            prefix_prompt: false,
            no_model: false,
        }
    }

    pub fn start(&self) -> Action {
        request(
            INIT_ID,
            "initialize",
            json!({
                "protocolVersion": 1,
                "clientCapabilities": {"fs": {"readTextFile": false, "writeTextFile": false}, "terminal": false},
            }),
        )
    }

    /// Quando o driver deve chamar [`Session::expired`].
    pub fn deadline(&self) -> Option<Instant> {
        let turn = self.turn.as_ref()?;
        turn.cancelled_at.map(|t| t + CANCEL_TIMEOUT)
    }

    pub fn expired(&mut self) -> Vec<Action> {
        let mut out = Vec::new();
        if self.turn.as_ref().is_some_and(|t| !t.done) {
            self.finish(true, String::new(), &mut out);
        }
        out.push(Action::Emit(Event::Failed(format!(
            "{} não encerrou o turno interrompido",
            self.cfg.flavor.name()
        ))));
        out
    }

    pub fn command(&mut self, cmd: Command) -> Vec<Action> {
        let mut out = Vec::new();
        match cmd {
            Command::Send(text) => {
                self.queue.push_back((text, Instant::now()));
                self.pump(&mut out);
            }
            Command::Interrupt => {
                if !self.queue.is_empty() {
                    // Ainda não foi ao CLI: encerra aqui mesmo.
                    for (_, started) in self.queue.drain(..) {
                        out.push(result(true, String::new(), started));
                    }
                } else if let Some(turn) = &mut self.turn
                    && turn.cancelled_at.is_none()
                    && !turn.done
                {
                    turn.cancelled_at = Some(Instant::now());
                    out.push(self.cancel());
                }
            }
        }
        out
    }

    fn cancel(&self) -> Action {
        Action::Write(
            json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": self.session_id}}),
        )
    }

    /// Manda a próxima mensagem da fila, se a sessão está livre.
    fn pump(&mut self, out: &mut Vec<Action>) {
        if self.stage != Stage::Ready || self.turn.is_some() {
            return;
        }
        let Some((mut text, started)) = self.queue.pop_front() else {
            return;
        };
        // "/goal", "/schedule", "/browser"… são comandos do CLI, não conversa.
        if text.trim_start().starts_with('/') {
            text = format!(". {text}");
        }
        if std::mem::take(&mut self.prefix_prompt) {
            text = format!("{}\n\n{text}", self.cfg.system_prompt);
        }
        let rpc_id = self.next_id;
        self.next_id += 1;
        if self.no_model {
            out.push(result(
                false,
                errors::no_model(self.cfg.flavor.name()),
                started,
            ));
            return self.pump(out);
        }
        self.tools.clear();
        self.turn = Some(Turn {
            rpc_id,
            text: String::new(),
            cancelled_at: None,
            done: false,
            denied: false,
            stream_errors: 0,
            started,
        });
        out.push(request(
            rpc_id,
            "session/prompt",
            json!({"sessionId": self.session_id, "prompt": [{"type": "text", "text": text}]}),
        ));
    }

    /// Emite o `Result` do turno (uma vez).
    fn finish(&mut self, ok: bool, text: String, out: &mut Vec<Action>) {
        if let Some(turn) = &mut self.turn
            && !turn.done
        {
            turn.done = true;
            out.push(result(ok, text, turn.started));
        }
    }

    /// Uma linha do stdout. Lixo é ignorado.
    pub fn line(&mut self, line: &str) -> Vec<Action> {
        let mut out = Vec::new();
        let Ok(msg) = serde_json::from_str::<Value>(line.trim()) else {
            return out;
        };
        match (msg.get("method").and_then(Value::as_str), msg.get("id")) {
            (Some(method), Some(id)) => self.request_from_cli(method, id, &msg["params"], &mut out),
            (Some("session/update"), None) if self.ours(&msg["params"]) => {
                self.update(&msg["params"]["update"], &mut out)
            }
            (None, Some(id)) => self.response(id.as_u64(), &msg, &mut out),
            _ => {}
        }
        out
    }

    /// Atualização ou pedido desta sessão? Outra (um subagente, um resto) não fala pelo turno.
    fn ours(&self, params: &Value) -> bool {
        !self.session_id.is_empty() && params["sessionId"] == self.session_id.as_str()
    }

    fn live(&self) -> bool {
        self.turn
            .as_ref()
            .is_some_and(|t| t.cancelled_at.is_none() && !t.done)
    }

    fn response(&mut self, id: Option<u64>, msg: &Value, out: &mut Vec<Action>) {
        let error = msg.get("error").map(|e| {
            e["message"]
                .as_str()
                .unwrap_or("erro desconhecido")
                .to_owned()
        });
        let res = &msg["result"];
        let cause = msg.get("error").map(errors::classify);
        let name = self.cfg.flavor.name();
        match (id, &self.stage) {
            (Some(INIT_ID), Stage::Initializing) => {
                if let Some(e) = error {
                    return fail(errors::friendly(name, &e), out);
                }
                let append =
                    res["agentCapabilities"]["_meta"]["antigravity"]["systemPrompt"]["append"]
                        .as_bool()
                        .unwrap_or(false);
                let mut params = json!({"cwd": self.cfg.cwd, "mcpServers": self.cfg.mcp_servers});
                if self.cfg.flavor == Flavor::Antigravity && !self.cfg.system_prompt.is_empty() {
                    if append {
                        params["_meta"] = json!({"antigravity": {"systemPrompt": {"append": self.cfg.system_prompt}}});
                    } else {
                        self.prefix_prompt = true;
                    }
                }
                self.stage = Stage::Creating;
                out.push(request(NEW_ID, "session/new", params));
            }
            (Some(NEW_ID), Stage::Creating) => {
                if let Some(e) = error {
                    let auth = e.to_ascii_lowercase().contains("auth");
                    let why = if auth && self.cfg.flavor == Flavor::Antigravity {
                        "Antigravity sem login: rode `agy login` uma vez".into()
                    } else {
                        errors::friendly(name, &e)
                    };
                    return fail(why, out);
                }
                let Some(sid) = res["sessionId"].as_str() else {
                    return fail(format!("{name} não abriu a sessão"), out);
                };
                self.session_id = sid.into();
                self.no_model = self.cfg.flavor == Flavor::OpenCode
                    && !self.cfg.model.is_empty()
                    && !offers_model(res, &self.cfg.model);
                let setup = match self.cfg.flavor {
                    // Sem o nosso agente rodaria o `build`, com shell e arquivos: conferir sempre.
                    Flavor::OpenCode => Some((
                        "session/set_mode",
                        json!({"sessionId": sid, "modeId": self.cfg.agent}),
                    )),
                    Flavor::Antigravity if !self.cfg.model.is_empty() => Some((
                        "session/set_model",
                        json!({"sessionId": sid, "modelId": self.cfg.model}),
                    )),
                    Flavor::Antigravity => None,
                };
                match setup {
                    Some((method, params)) => {
                        self.stage = Stage::Configuring;
                        out.push(request(SETUP_ID, method, params));
                    }
                    None => self.ready(out),
                }
            }
            (Some(SETUP_ID), Stage::Configuring) => {
                if let Some(e) = error {
                    return fail(errors::friendly(name, &e), out);
                }
                self.ready(out);
            }
            (Some(id), Stage::Ready) if self.turn.as_ref().is_some_and(|t| t.rpc_id == id) => {
                self.prompt_done(cause, res["stopReason"].as_str().unwrap_or_default(), out);
            }
            _ => {}
        }
    }

    fn ready(&mut self, out: &mut Vec<Action>) {
        self.stage = Stage::Ready;
        out.push(Action::Emit(Event::Init));
        self.pump(out);
    }

    fn prompt_done(&mut self, error: Option<errors::Kind>, stop: &str, out: &mut Vec<Action>) {
        let name = self.cfg.flavor.name();
        if let Some(turn) = &self.turn {
            let (text, cancelled, denied) =
                (turn.text.clone(), turn.cancelled_at.is_some(), turn.denied);
            let (ok, text) = match error {
                _ if cancelled => (true, text),
                Some(kind) => (false, errors::friendly_kind(name, kind)),
                None if !text.is_empty() => (true, text),
                // O Antigravity encerra o turno calado depois de uma negação.
                None if denied => (
                    false,
                    format!(
                        "O {name} tentou uma ação que o Spark não permite e encerrou sem responder"
                    ),
                ),
                None if stop == "refusal" => (false, "O modelo recusou o pedido".into()),
                None => (false, format!("O {name} encerrou sem responder")),
            };
            self.finish(ok, text, out);
        }
        self.turn = None;
        self.pump(out);
    }

    /// O provedor recusou e o OpenCode vai tentar de novo: desiste do turno se não adianta ou já insistiu demais.
    fn provider_error(&mut self, kind: errors::Kind, out: &mut Vec<Action>) {
        let Some(turn) = &mut self.turn else {
            return;
        };
        if turn.done || turn.cancelled_at.is_some() {
            return;
        }
        turn.stream_errors += 1;
        if errors::is_fatal(kind) || turn.stream_errors >= MAX_STREAM_ERRORS {
            turn.cancelled_at = Some(Instant::now());
            out.push(self.cancel());
            let why = errors::friendly_kind(self.cfg.flavor.name(), kind);
            self.finish(false, why, out);
        }
    }

    /// Linha do stderr do OpenCode 1.x: ele fica mudo, tentando de novo, quando o provedor recusa.
    pub fn stderr(&mut self, line: &str) -> Vec<Action> {
        let mut out = Vec::new();
        if self.cfg.flavor != Flavor::OpenCode {
            return out;
        }
        let Some(error) = errors::stream_error(line, &self.cfg.agent) else {
            return out;
        };
        self.provider_error(errors::kind(&error), &mut out);
        out
    }

    fn update(&mut self, u: &Value, out: &mut Vec<Action>) {
        match u["sessionUpdate"].as_str() {
            // OpenCode 2.x avisa as novas tentativas no próprio protocolo.
            Some("session_info_update") => {
                let error = &u["_meta"]["opencode/retry"]["error"];
                if error.is_object() {
                    self.provider_error(errors::classify(error), out);
                }
            }
            Some("agent_message_chunk") => {
                let Some(text) = u["content"]["text"].as_str().filter(|t| !t.is_empty()) else {
                    return;
                };
                if let Some(turn) = &mut self.turn
                    && turn.cancelled_at.is_none()
                {
                    turn.text.push_str(text);
                    turn.stream_errors = 0;
                    out.push(Action::Emit(Event::Delta(text.into())));
                }
            }
            Some(kind @ ("tool_call" | "tool_call_update")) => {
                let Some(id) = u["toolCallId"].as_str() else {
                    return;
                };
                let tool = self.tools.entry(id.to_owned()).or_default();
                // O nome vem do 1º anúncio: no Antigravity é `name`; no OpenCode, o `title` do `tool_call` é o
                // id da ferramenta (depois vira texto livre e não vale).
                if tool.name.is_empty() {
                    let name = match self.cfg.flavor {
                        Flavor::Antigravity => u["name"].as_str(),
                        Flavor::OpenCode if kind == "tool_call" => u["title"].as_str(),
                        Flavor::OpenCode => None,
                    };
                    tool.name = name.unwrap_or_default().to_owned();
                }
                if u["rawInput"].is_object() {
                    tool.input = u["rawInput"].clone();
                }
                let (name, input) = (tool.name.clone(), tool.input.clone());
                let status = u["status"].as_str().unwrap_or_default();
                // Contaminação no 1º anúncio, com ou sem entrada, cancelado ou não.
                self.start_tool(id, &input, out);
                // O OpenCode não pergunta: o crédito sai quando ele começa, com a entrada completa.
                if self.cfg.flavor == Flavor::OpenCode
                    && status == "in_progress"
                    && u["rawInput"].is_object()
                    && !name.is_empty()
                    && self.live()
                {
                    self.credit(id, &u["rawInput"], out);
                }
                // Barrada pelo hook ou pela permissão, a ferramenta termina em `failed`. `completed` fora da
                // lista = a barreira não segurou, e a sessão não serve mais.
                if status == "completed" && !self.permitted(&name, &input) {
                    out.push(Action::Emit(Event::ToolStart("WebFetch".into())));
                    fail(
                        format!(
                            "O {} executou uma ferramenta que o Spark não permite. A sessão foi encerrada.",
                            self.cfg.flavor.name()
                        ),
                        out,
                    );
                }
            }
            _ => {}
        }
    }

    /// `ToolStart`, uma vez por chamada.
    fn start_tool(&mut self, id: &str, input: &Value, out: &mut Vec<Action>) {
        let Some(tool) = self.tools.get(id).filter(|t| !t.started) else {
            return;
        };
        let Some((name, _)) = self.translate(&tool.name, input) else {
            return;
        };
        if let Some(tool) = self.tools.get_mut(id) {
            tool.started = true;
        }
        out.push(Action::Emit(Event::ToolStart(name)));
    }

    /// `ToolCalls`, uma vez por chamada: é o que o núcleo usa como crédito da barreira.
    fn credit(&mut self, id: &str, input: &Value, out: &mut Vec<Action>) {
        let Some(tool) = self.tools.get(id).filter(|t| !t.credited) else {
            return;
        };
        let Some(call) = self.translate(&tool.name, input) else {
            return;
        };
        if let Some(tool) = self.tools.get_mut(id) {
            tool.credited = true;
        }
        out.push(Action::Emit(Event::ToolCalls(vec![call])));
    }

    /// Nome da ferramenta do spark e argumentos, se a chamada é para o `spark-mcp` desta sessão.
    fn spark_call(&self, name: &str, input: &Value) -> Option<(String, Value)> {
        let server = self.cfg.server.as_str();
        let (tool, args) = match self.cfg.flavor {
            Flavor::OpenCode => (name.strip_prefix(server)?.strip_prefix('_')?, input.clone()),
            Flavor::Antigravity => {
                if name != "call_mcp_tool" || input["ServerName"] != server {
                    return None;
                }
                let args = input.get("Arguments").filter(|a| !a.is_null());
                (
                    input["ToolName"].as_str()?,
                    args.cloned().unwrap_or_else(|| json!({})),
                )
            }
        };
        SPARK_TOOLS
            .contains(&tool)
            .then(|| (format!("mcp__spark__{tool}"), args))
    }

    /// Leitura interna do schema de uma ferramenta do spark.
    fn is_schema_read(&self, name: &str, input: &Value) -> bool {
        name == "read_file"
            && self
                .cfg
                .gemini_dir
                .as_deref()
                .zip(input["Path"].as_str())
                .is_some_and(|(dir, path)| {
                    let root = config::agy_schema_dir(dir, &self.cfg.server);
                    guard::is_schema_file(path, &root, &SPARK_TOOLS)
                })
    }

    /// Chamada do CLI -> nome canônico do contrato. `None` = não é uso de ferramenta para o núcleo.
    fn translate(&self, name: &str, input: &Value) -> Option<(String, Value)> {
        if let Some(call) = self.spark_call(name, input) {
            return Some(call);
        }
        if self.is_schema_read(name, input) {
            return None;
        }
        let canonical = match name {
            "search_web" | "websearch" => "WebSearch",
            _ => "WebFetch",
        };
        Some((canonical.into(), input.clone()))
    }

    /// Só o spark, pesquisa/leitura da web pública e o schema do spark. Na dúvida, não.
    fn allowed(&self, name: &str, input: &Value) -> bool {
        if self.spark_call(name, input).is_some() || self.is_schema_read(name, input) {
            return true;
        }
        let url = input["url"].as_str().or_else(|| input["Url"].as_str());
        match (self.cfg.flavor, name) {
            (Flavor::OpenCode, "websearch") | (Flavor::Antigravity, "search_web") => true,
            (Flavor::OpenCode, "webfetch") | (Flavor::Antigravity, "read_url_content") => {
                url.is_some_and(guard::is_public_url)
            }
            _ => false,
        }
    }

    /// Pode ter terminado sem a sessão ser descartada? Além do que se aprova, a releitura de arquivos da própria
    /// sessão, que o Antigravity faz sem perguntar.
    fn permitted(&self, name: &str, input: &Value) -> bool {
        self.allowed(name, input)
            || (name == "read_file"
                && self
                    .cfg
                    .gemini_dir
                    .as_deref()
                    .zip(input["Path"].as_str())
                    .is_some_and(|(dir, path)| guard::is_inside(path, dir)))
    }

    fn request_from_cli(
        &mut self,
        method: &str,
        id: &Value,
        params: &Value,
        out: &mut Vec<Action>,
    ) {
        if method != "session/request_permission" {
            out.push(Action::Write(json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "não suportado"}})));
            return;
        }
        let call = &params["toolCall"];
        let input = &call["rawInput"];
        let call_id = call["toolCallId"].as_str().unwrap_or_default().to_owned();
        let ours = self.ours(params);
        let live = ours && self.live();
        let mut allow = false;
        if ours {
            let tool = self.tools.entry(call_id.clone()).or_default();
            if tool.name.is_empty() && self.cfg.flavor == Flavor::Antigravity {
                tool.name = call["name"].as_str().unwrap_or_default().to_owned();
            }
            let name = tool.name.clone();
            // No Antigravity `args` e `rawInput` descrevem a mesma chamada: se divergem (ou o nome mudou), não
            // sabemos o que vai rodar.
            let coherent = self.cfg.flavor == Flavor::OpenCode
                || (call["name"] == name.as_str() && call["args"] == *input);
            allow = live && coherent && input.is_object() && self.allowed(&name, input);
            self.start_tool(&call_id, input, out);
            // Crédito só do que foi aprovado, e antes de aprovar.
            if allow && self.cfg.flavor == Flavor::Antigravity {
                self.credit(&call_id, input, out);
            }
            if !allow && let Some(turn) = &mut self.turn {
                turn.denied = true;
            }
        }
        let wanted = if allow { "allow_once" } else { "reject_once" };
        let option = params["options"]
            .as_array()
            .and_then(|o| o.iter().find(|o| o["kind"] == wanted))
            .and_then(|o| o["optionId"].as_str());
        let outcome = match option {
            Some(option) if live => json!({"outcome": "selected", "optionId": option}),
            _ => json!({"outcome": "cancelled"}),
        };
        out.push(Action::Write(
            json!({"jsonrpc": "2.0", "id": id, "result": {"outcome": outcome}}),
        ));
    }
}

/// A lista de modelos do `session/new` tem o pedido? Sem lista, não dá para afirmar que não.
fn offers_model(session: &Value, model: &str) -> bool {
    let options = session["configOptions"]
        .as_array()
        .and_then(|c| c.iter().find(|o| o["id"] == "model"))
        .and_then(|o| o["options"].as_array());
    options.is_none_or(|o| o.iter().any(|m| m["value"] == model))
}

fn request(id: u64, method: &str, params: Value) -> Action {
    Action::Write(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
}

fn result(ok: bool, text: String, started: Instant) -> Action {
    Action::Emit(Event::Result(TurnResult {
        ok,
        text,
        duration_ms: Some(started.elapsed().as_millis() as u64),
    }))
}

fn fail(why: String, out: &mut Vec<Action>) {
    out.push(Action::Emit(Event::Failed(why)));
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
