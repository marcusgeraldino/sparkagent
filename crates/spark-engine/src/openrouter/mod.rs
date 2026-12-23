//! OpenRouter (API HTTP): o laço de ferramentas roda aqui, com o `spark-mcp` como cliente MCP.

mod error;
mod history;
mod mcp;
mod sse;
#[cfg(test)]
mod tests;

use crate::launcher::Launcher;
use crate::proc::Proc;
use crate::{Api, Command, Event, Input, Io, ModelInfo, Provider, SpawnSpec, TurnResult, Worker};
use futures_util::StreamExt;
use history::{History, ImageData, Message, ToolCallMsg, Turn};
use mcp::{McpClient, ToolExecError};
use reqwest::Client;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, RETRY_AFTER};
use rmcp::model::JsonObject;
use serde::Deserialize;
use serde_json::{Value, json};
use sse::{ChunkOutcome, SseDecoder, StreamAccumulator};
use std::collections::VecDeque;
use std::ffi::OsString;
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;

pub const BASE_URL: &str = "https://openrouter.ai/api/v1";

/// Máximo de rodadas de ferramenta permitidas num único turno.
const MAX_TOOL_ROUNDS: usize = 8;
/// Limite de saída por requisição: evita pré-autorização excessiva de créditos no OpenRouter.
const MAX_TOKENS: u32 = 4096;
/// Prazo para handshake + listagem de ferramentas do `spark-mcp`.
const MCP_INIT_TIMEOUT: Duration = Duration::from_secs(15);
/// Prazo de conexão TCP/TLS.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Prazo para consultas rápidas (`check_key`, `list_models`).
const QUICK_HTTP_TIMEOUT: Duration = Duration::from_secs(20);
/// Prazo para receber o cabeçalho da resposta do stream.
const STREAM_HEADER_TIMEOUT: Duration = Duration::from_secs(45);
/// Prazo máximo de silêncio entre pedaços do stream (keepalives `:` renovam).
const STREAM_CHUNK_TIMEOUT: Duration = Duration::from_secs(60);
/// Prazo máximo para ler o corpo de uma resposta de erro HTTP; estourado, classifica só pelo status.
const ERROR_BODY_TIMEOUT: Duration = Duration::from_secs(5);
/// Teto ao ler corpos de erro HTTP (protege a memória contra páginas grandes).
const MAX_ERROR_BODY: usize = 16 * 1024;
/// Teto ao ler o catálogo de modelos.
const MAX_MODELS_BODY: usize = 16 * 1024 * 1024;

/// Reaproveita o provedor criptográfico `ring` já usado pelo `tauri-plugin-updater`
/// em vez de puxar `aws-lc-sys`.
#[allow(deprecated)]
fn ensure_tls_provider() {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
}

/// Constrói o cliente HTTP sem redirecionamentos (nunca vaza a chave para outro host)
/// e sem cabeçalhos de atribuição/identificação.
fn build_http_client() -> Result<Client, String> {
    ensure_tls_provider();
    Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| "Não foi possível inicializar o cliente HTTP do OpenRouter.".into())
}

fn normalized_base(base_url: &str) -> &str {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        BASE_URL
    } else {
        trimmed
    }
}

/// Ferramenta de pesquisa na web executada no servidor do OpenRouter.
fn web_search_tool() -> Value {
    json!({
        "type": "openrouter:web_search",
        "parameters": {
            "max_results": 5,
            "max_total_results": 10
        }
    })
}

pub fn spawn(spec: &SpawnSpec, id: u64) -> Result<Worker, String> {
    let api = spec
        .api
        .as_ref()
        .ok_or_else(|| "Chave da API do OpenRouter não configurada.".to_owned())?;
    if api.key.0.trim().is_empty() {
        return Err("Chave da API do OpenRouter não configurada.".into());
    }

    let client = build_http_client()?;
    let model = if spec.model.trim().is_empty() {
        Provider::OpenRouter.default_model().to_owned()
    } else {
        spec.model.trim().to_owned()
    };
    let config = DriverConfig {
        base_url: normalized_base(&api.base_url).to_owned(),
        api_key: api.key.0.clone(),
        model,
        system_prompt: spec.system_prompt.clone(),
    };

    let (proc, mcp_pipes) = match &spec.mcp {
        Some(mcp_spec) => {
            let env: Vec<(OsString, OsString)> = mcp_spec
                .env
                .iter()
                .map(|(k, v)| (OsString::from(k), OsString::from(&v.0)))
                .collect();
            let (proc, stdin, stdout) = Proc::spawn(
                "spark-mcp",
                &Launcher::exe(&mcp_spec.command),
                &[],
                &env,
                &crate::workdir(),
            )?;
            (Some(proc), Some((stdout, stdin)))
        }
        None => (None, None),
    };

    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (ev_tx, ev_rx) = mpsc::unbounded_channel();

    tokio::spawn(async move {
        run_driver(client, config, mcp_pipes, cmd_rx, ev_tx).await;
    });

    Ok(Worker {
        id,
        provider: Provider::OpenRouter,
        io: Some(Io {
            input: Input::Driver(cmd_tx),
            rx: ev_rx,
        }),
        token: None,
        proc,
        cfg_file: None,
    })
}

/// A chave é aceita? `Err` traz o motivo legível.
pub async fn check_key(api: &Api) -> Result<(), String> {
    if api.key.0.trim().is_empty() {
        return Err("Chave da API do OpenRouter não informada.".into());
    }
    let client = build_http_client()?;
    let url = format!("{}/key", normalized_base(&api.base_url));
    let resp = client
        .get(&url)
        .header(AUTHORIZATION, format!("Bearer {}", api.key.0))
        .header(ACCEPT, "application/json")
        .timeout(QUICK_HTTP_TIMEOUT)
        .send()
        .await
        .map_err(|e| error::from_reqwest(&e))?;

    let status = resp.status();
    if status.is_success() {
        let bytes = read_bounded_bytes(resp, MAX_ERROR_BODY).await?;
        let text = String::from_utf8_lossy(&bytes);
        if let Ok(v) = serde_json::from_str::<Value>(&text) {
            if let Some(err) = v.get("error").filter(|e| !e.is_null()) {
                return Err(error::from_error_object(
                    err,
                    Some(status.as_u16()),
                    None,
                    &api.key.0,
                ));
            }
            return Ok(());
        }
        return Err("Resposta inesperada ao validar a chave no OpenRouter.".into());
    }

    let retry_after = resp
        .headers()
        .get(RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let body = read_bounded_text(resp, MAX_ERROR_BODY).await;
    Err(error::from_http(
        status,
        retry_after.as_deref(),
        &body,
        &api.key.0,
    ))
}

#[derive(Deserialize)]
struct ModelsResponse {
    #[serde(default)]
    data: Vec<RawModel>,
}

#[derive(Deserialize)]
struct RawModel {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    pricing: Option<RawPricing>,
}

#[derive(Deserialize)]
struct RawPricing {
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    completion: Option<String>,
}

/// Lista modelos do OpenRouter que suportam ferramentas (`GET /models?supported_parameters=tools`).
/// O endpoint público dispensa chave de API.
pub async fn list_models(api: Option<&Api>) -> Result<Vec<ModelInfo>, String> {
    let client = build_http_client()?;
    let base = api
        .map(|a| normalized_base(&a.base_url))
        .unwrap_or(BASE_URL);
    let url = format!("{base}/models?supported_parameters=tools");

    let resp = client
        .get(&url)
        .header(ACCEPT, "application/json")
        .timeout(QUICK_HTTP_TIMEOUT)
        .send()
        .await
        .map_err(|e| error::from_reqwest(&e))?;

    let status = resp.status();
    let api_key = api.map(|a| a.key.0.as_str()).unwrap_or("");
    if !status.is_success() {
        let retry_after = resp
            .headers()
            .get(RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let body = read_bounded_text(resp, MAX_ERROR_BODY).await;
        return Err(error::from_http(
            status,
            retry_after.as_deref(),
            &body,
            api_key,
        ));
    }

    let bytes = read_bounded_bytes(resp, MAX_MODELS_BODY).await?;
    let parsed: ModelsResponse = serde_json::from_slice(&bytes)
        .map_err(|_| "Não foi possível ler a lista de modelos do OpenRouter.".to_owned())?;

    Ok(format_model_list(parsed.data))
}

fn format_model_list(raw_models: Vec<RawModel>) -> Vec<ModelInfo> {
    const AUTO_ID: &str = "openrouter/auto";
    const AUTO_DETAIL: &str = "Escolhe o modelo automaticamente";

    let mut auto_entry: Option<ModelInfo> = None;
    let mut others = Vec::with_capacity(raw_models.len());

    for raw in raw_models {
        let id = raw.id.trim().to_owned();
        if id.is_empty() {
            continue;
        }
        let name = if raw.name.trim().is_empty() {
            id.clone()
        } else {
            raw.name.trim().to_owned()
        };
        let detail = format_pricing(raw.pricing.as_ref());

        if id == AUTO_ID {
            auto_entry = Some(ModelInfo {
                id,
                name,
                detail: detail.or_else(|| Some(AUTO_DETAIL.into())),
            });
        } else {
            others.push(ModelInfo { id, name, detail });
        }
    }

    let first = auto_entry.unwrap_or_else(|| ModelInfo {
        id: AUTO_ID.into(),
        name: "Automático (OpenRouter)".into(),
        detail: Some(AUTO_DETAIL.into()),
    });

    let mut out = Vec::with_capacity(others.len() + 1);
    out.push(first);
    out.extend(others);
    out
}

fn format_pricing(pricing: Option<&RawPricing>) -> Option<String> {
    let p = pricing?;
    let prompt: f64 = p.prompt.as_deref()?.trim().parse().ok()?;
    let completion: f64 = p.completion.as_deref()?.trim().parse().ok()?;
    if !prompt.is_finite() || !completion.is_finite() || prompt < 0.0 || completion < 0.0 {
        return None;
    }
    if prompt == 0.0 && completion == 0.0 {
        return Some("grátis".into());
    }
    let in_per_m = prompt * 1_000_000.0;
    let out_per_m = completion * 1_000_000.0;
    Some(format!(
        "US$ {} / US$ {} por 1M tokens",
        format_usd(in_per_m),
        format_usd(out_per_m)
    ))
}

fn format_usd(amount: f64) -> String {
    if amount == 0.0 {
        return "0".into();
    }
    if amount < 0.01 {
        let s = format!("{amount:.3}");
        let trimmed = s.trim_end_matches('0').trim_end_matches('.');
        return trimmed.replace('.', ",");
    }
    let s = format!("{amount:.2}");
    let trimmed = s.strip_suffix(".00").unwrap_or(&s);
    trimmed.replace('.', ",")
}

async fn read_bounded_bytes(resp: reqwest::Response, max_bytes: usize) -> Result<Vec<u8>, String> {
    let mut stream = resp.bytes_stream();
    let mut out = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| error::from_reqwest(&e))?;
        let remaining = max_bytes.saturating_sub(out.len());
        if remaining == 0 {
            break;
        }
        out.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
    }
    Ok(out)
}

async fn read_bounded_text(resp: reqwest::Response, max_bytes: usize) -> String {
    match read_bounded_bytes(resp, max_bytes).await {
        Ok(b) => String::from_utf8_lossy(&b).into_owned(),
        Err(_) => String::new(),
    }
}

// ───────────────────────── driver e laço de turno ─────────────────────────

struct DriverConfig {
    base_url: String,
    api_key: String,
    model: String,
    system_prompt: String,
}

enum DriverExit {
    Continue,
    Stop,
}

async fn run_driver<R, W>(
    client: Client,
    config: DriverConfig,
    mcp_pipes: Option<(R, W)>,
    mut cmd_rx: mpsc::UnboundedReceiver<Command>,
    ev_tx: mpsc::UnboundedSender<Event>,
) where
    R: AsyncRead + Send + Unpin + 'static,
    W: AsyncWrite + Send + Unpin + 'static,
{
    let mcp = match mcp_pipes {
        Some((read, write)) => {
            match tokio::time::timeout(MCP_INIT_TIMEOUT, McpClient::connect(read, write)).await {
                Ok(Ok(client)) => Some(client),
                Ok(Err(e)) => {
                    let _ = ev_tx.send(Event::Failed(format!(
                        "Não foi possível iniciar as ferramentas do Spark: {e}"
                    )));
                    return;
                }
                Err(_) => {
                    let _ = ev_tx.send(Event::Failed(
                        "O servidor de ferramentas do Spark demorou demais para iniciar.".into(),
                    ));
                    return;
                }
            }
        }
        None => None,
    };

    let mut tools = Vec::new();
    tools.push(web_search_tool());
    if let Some(m) = &mcp {
        tools.extend(m.tool_defs().iter().cloned());
    }

    if ev_tx.send(Event::Init).is_err() {
        return;
    }

    let mut history = History::default();
    let mut pending_sends: VecDeque<String> = VecDeque::new();

    loop {
        let user_text = if let Some(queued) = pending_sends.pop_front() {
            queued
        } else {
            match cmd_rx.recv().await {
                Some(Command::Send(text)) => text,
                // Interrupt fora de turno é ignorado (regra do contrato).
                Some(Command::Interrupt) => continue,
                None => break,
            }
        };

        if let Some(m) = &mcp
            && m.is_closed()
        {
            let msg = "O servidor de ferramentas encerrou inesperadamente.".to_owned();
            let _ = ev_tx.send(Event::Result(TurnResult {
                ok: false,
                text: msg.clone(),
                duration_ms: Some(0),
            }));
            let _ = ev_tx.send(Event::Failed(msg));
            break;
        }

        let mut ctx = TurnCtx {
            client: &client,
            config: &config,
            tools: &tools,
            mcp: mcp.as_ref(),
            history: &mut history,
            cmd_rx: &mut cmd_rx,
            pending_sends: &mut pending_sends,
            ev_tx: &ev_tx,
        };
        if matches!(run_turn(&mut ctx, user_text).await, DriverExit::Stop) {
            break;
        }
    }
}

struct TurnCtx<'a> {
    client: &'a Client,
    config: &'a DriverConfig,
    tools: &'a [Value],
    mcp: Option<&'a McpClient>,
    history: &'a mut History,
    cmd_rx: &'a mut mpsc::UnboundedReceiver<Command>,
    pending_sends: &'a mut VecDeque<String>,
    ev_tx: &'a mpsc::UnboundedSender<Event>,
}

enum StreamResult {
    Complete {
        acc: StreamAccumulator,
        saw_done: bool,
    },
    Interrupted(StreamAccumulator),
    Error {
        message: String,
        acc: StreamAccumulator,
    },
    Closed,
}

/// Emite `ToolStart("WebSearch")` + `ToolCalls` no máximo uma vez por resposta.
fn emit_web_search_once(acc: &mut StreamAccumulator, ev_tx: &mpsc::UnboundedSender<Event>) -> bool {
    if acc.web_search_emitted {
        return true;
    }
    acc.web_search_emitted = true;
    ev_tx.send(Event::ToolStart("WebSearch".into())).is_ok()
        && ev_tx
            .send(Event::ToolCalls(vec![("WebSearch".into(), json!({}))]))
            .is_ok()
}

fn empty_response_error(finish_reason: Option<&str>) -> String {
    match finish_reason {
        Some("length") => {
            "A resposta do modelo atingiu o limite de tamanho antes de gerar texto.".into()
        }
        Some("content_filter") => {
            "A resposta foi bloqueada pelo filtro de conteúdo do modelo.".into()
        }
        _ => "O modelo devolveu uma resposta vazia.".into(),
    }
}

async fn run_turn(ctx: &mut TurnCtx<'_>, user_text: String) -> DriverExit {
    let started = Instant::now();
    let mut active_turn = Turn::new(user_text);
    let mut tool_rounds = 0usize;
    let mut turn_partial = String::new();

    loop {
        let messages = ctx
            .history
            .build_messages(&ctx.config.system_prompt, &active_turn);
        let body = json!({
            "model": ctx.config.model,
            "messages": messages,
            "stream": true,
            "max_tokens": MAX_TOKENS,
            "tools": ctx.tools,
        });

        let (mut acc, saw_done) = match stream_completion(ctx, body, &mut turn_partial).await {
            StreamResult::Complete { acc, saw_done } => (acc, saw_done),
            StreamResult::Interrupted(mut acc) => {
                // Na dúvida, contamina: texto parcial sem `usage` final pode ter vindo da web.
                if (acc.used_web_search || (!acc.text.is_empty() && !acc.saw_usage))
                    && !emit_web_search_once(&mut acc, ctx.ev_tx)
                {
                    return DriverExit::Stop;
                }
                // Garante histórico válido com o parcial já recebido e exatamente um Result.
                let partial = if !acc.text.trim().is_empty() {
                    acc.text
                } else {
                    "[resposta interrompida pelo usuário]".to_owned()
                };
                active_turn.push(Message::assistant_text(partial));
                ctx.history.push_turn(active_turn);
                return emit_result(ctx.ev_tx, true, turn_partial, started);
            }
            StreamResult::Error { message, mut acc } => {
                // Erro no meio ou EOF sem fim após texto sem `usage`: contamina antes do Result.
                if (acc.used_web_search || (!acc.text.is_empty() && !acc.saw_usage))
                    && !emit_web_search_once(&mut acc, ctx.ev_tx)
                {
                    return DriverExit::Stop;
                }
                // Preserva ações já executadas em rodadas anteriores para evitar duplicação.
                if tool_rounds > 0 {
                    let closing = if !acc.text.trim().is_empty() {
                        acc.text
                    } else {
                        "[resposta falhou depois das ferramentas]".to_owned()
                    };
                    active_turn.push(Message::assistant_text(closing));
                    ctx.history.push_turn(active_turn);
                }
                return emit_result(ctx.ev_tx, false, message, started);
            }
            StreamResult::Closed => return DriverExit::Stop,
        };

        // Contaminação: pesquisa na web (ou EOF sem `[DONE]` e sem `usage` após texto) sai ANTES das ferramentas.
        if (acc.used_web_search || (!saw_done && !acc.saw_usage && !acc.text.is_empty()))
            && !emit_web_search_once(&mut acc, ctx.ev_tx)
        {
            return DriverExit::Stop;
        }

        if acc.tool_calls.is_empty() {
            if acc.text.trim().is_empty() && turn_partial.trim().is_empty() {
                let msg = empty_response_error(acc.finish_reason.as_deref());
                if tool_rounds > 0 {
                    active_turn.push(Message::assistant_text(
                        "[resposta vazia depois das ferramentas]".into(),
                    ));
                    ctx.history.push_turn(active_turn);
                }
                return emit_result(ctx.ev_tx, false, msg, started);
            }
            let final_text = if acc.text.trim().is_empty() {
                turn_partial
            } else {
                acc.text.clone()
            };
            let stored = if acc.text.trim().is_empty() {
                "[concluído]".to_owned()
            } else {
                acc.text
            };
            active_turn.push(Message::assistant_text(stored));
            ctx.history.push_turn(active_turn);
            return emit_result(ctx.ev_tx, true, final_text, started);
        }

        if tool_rounds >= MAX_TOOL_ROUNDS {
            active_turn.push(Message::assistant_text(
                "[limite de rodadas de ferramentas atingido]".into(),
            ));
            ctx.history.push_turn(active_turn);
            return emit_result(
                ctx.ev_tx,
                false,
                "Limite de uso de ferramentas atingido neste turno.".into(),
                started,
            );
        }
        tool_rounds += 1;

        let prepared = prepare_tool_calls(tool_rounds, &acc, ctx.mcp);
        let assistant_calls: Vec<ToolCallMsg> = prepared
            .iter()
            .map(|c| ToolCallMsg {
                id: c.id.clone(),
                name: c.name.clone(),
                arguments: c.raw_arguments.clone(),
            })
            .collect();
        active_turn.push(Message::assistant_tool_calls(acc.text, assistant_calls));

        // Emite ToolStart + ToolCalls com a entrada crua ANTES de executar qualquer ferramenta no MCP.
        let mut to_emit = Vec::new();
        for call in &prepared {
            if let ToolAction::Execute { args, .. } = &call.action {
                if ctx.ev_tx.send(Event::ToolStart(call.name.clone())).is_err() {
                    return DriverExit::Stop;
                }
                to_emit.push((call.name.clone(), Value::Object(args.clone())));
            }
        }
        if !to_emit.is_empty() && ctx.ev_tx.send(Event::ToolCalls(to_emit)).is_err() {
            return DriverExit::Stop;
        }

        let mut round_images: Vec<ImageData> = Vec::new();
        for (idx, call) in prepared.iter().enumerate() {
            match &call.action {
                ToolAction::Reject(err_msg) => {
                    active_turn.push(Message::tool(call.id.clone(), err_msg.clone()));
                }
                ToolAction::Execute { real_name, args } => {
                    let Some(mcp) = ctx.mcp else {
                        active_turn.push(Message::tool(
                            call.id.clone(),
                            "Erro: ferramentas indisponíveis nesta sessão.".into(),
                        ));
                        continue;
                    };
                    match exec_tool_interruptible(mcp, real_name, args.clone(), ctx).await {
                        ToolWait::Done(Ok(out)) => {
                            active_turn.push(Message::tool(call.id.clone(), out.text));
                            round_images.extend(out.images);
                        }
                        ToolWait::Done(Err(ToolExecError::Tool(err))) => {
                            active_turn.push(Message::tool(
                                call.id.clone(),
                                format!("Erro ao executar a ferramenta: {err}"),
                            ));
                        }
                        ToolWait::Done(Err(ToolExecError::Fatal(msg))) => {
                            let _ = emit_result(ctx.ev_tx, false, msg.clone(), started);
                            let _ = ctx.ev_tx.send(Event::Failed(msg));
                            return DriverExit::Stop;
                        }
                        ToolWait::Interrupted => {
                            // Fecha todos os tool_call_ids pendentes para manter o histórico válido.
                            for rem in &prepared[idx..] {
                                active_turn.push(Message::tool(
                                    rem.id.clone(),
                                    "Execução interrompida pelo usuário.".into(),
                                ));
                            }
                            // Preserva o marcador de imagem omitida caso uma ferramenta anterior já tenha capturado a tela.
                            if !round_images.is_empty() {
                                active_turn.push(Message::UserImages {
                                    intro: "Imagens retornadas pela ferramenta:".into(),
                                    images: round_images,
                                });
                            }
                            active_turn.push(Message::assistant_text(
                                "[resposta interrompida pelo usuário]".into(),
                            ));
                            ctx.history.push_turn(active_turn);
                            return emit_result(ctx.ev_tx, true, turn_partial, started);
                        }
                        ToolWait::Closed => return DriverExit::Stop,
                    }
                }
            }
        }

        // `role: "tool"` só aceita texto: imagens seguem numa mensagem `user` logo após os resultados.
        if !round_images.is_empty() {
            active_turn.push(Message::UserImages {
                intro: "Imagens retornadas pela ferramenta:".into(),
                images: round_images,
            });
        }
    }
}

struct PreparedCall {
    id: String,
    name: String,
    raw_arguments: String,
    action: ToolAction,
}

enum ToolAction {
    Execute { real_name: String, args: JsonObject },
    Reject(String),
}

fn prepare_tool_calls(
    round: usize,
    acc: &StreamAccumulator,
    mcp: Option<&McpClient>,
) -> Vec<PreparedCall> {
    acc.tool_calls
        .iter()
        .map(|(&idx, tc)| {
            let id = if tc.id.trim().is_empty() {
                format!("call_{round}_{idx}")
            } else {
                tc.id.clone()
            };
            let raw_arguments = if tc.arguments.trim().is_empty() {
                "{}".to_owned()
            } else {
                tc.arguments.clone()
            };
            let action = match mcp.and_then(|m| m.resolve_allowed(&tc.name)) {
                None => ToolAction::Reject(format!(
                    "Erro: a ferramenta '{}' não existe ou não está permitida.",
                    tc.name
                )),
                Some(real_name) => match parse_tool_arguments(&raw_arguments) {
                    Ok(args) => ToolAction::Execute {
                        real_name: real_name.to_owned(),
                        args,
                    },
                    Err(msg) => ToolAction::Reject(msg),
                },
            };
            PreparedCall {
                id,
                name: tc.name.clone(),
                raw_arguments,
                action,
            }
        })
        .collect()
}

fn parse_tool_arguments(raw: &str) -> Result<JsonObject, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(JsonObject::new());
    }
    let value: Value = serde_json::from_str(trimmed)
        .map_err(|_| "Erro: argumentos da ferramenta não são um JSON válido.".to_owned())?;
    match value {
        Value::Object(map) => Ok(map),
        Value::Null => Ok(JsonObject::new()),
        _ => Err("Erro: os argumentos da ferramenta precisam ser um objeto JSON.".into()),
    }
}

enum ToolWait {
    Done(Result<mcp::ToolOutput, ToolExecError>),
    Interrupted,
    Closed,
}

async fn exec_tool_interruptible(
    mcp: &McpClient,
    real_name: &str,
    args: JsonObject,
    ctx: &mut TurnCtx<'_>,
) -> ToolWait {
    let call_fut = mcp.call(real_name, args);
    tokio::pin!(call_fut);
    loop {
        tokio::select! {
            biased;
            cmd = ctx.cmd_rx.recv() => match cmd {
                Some(Command::Interrupt) => return ToolWait::Interrupted,
                Some(Command::Send(next)) => ctx.pending_sends.push_back(next),
                None => return ToolWait::Closed,
            },
            res = &mut call_fut => return ToolWait::Done(res),
        }
    }
}

enum ErrorBodyWait {
    Body(String),
    Interrupted,
    Closed,
}

async fn read_error_body_interruptible(
    resp: reqwest::Response,
    ctx: &mut TurnCtx<'_>,
    max_bytes: usize,
) -> ErrorBodyWait {
    let deadline = tokio::time::Instant::now() + ERROR_BODY_TIMEOUT;
    let mut stream = resp.bytes_stream();
    let mut out = Vec::new();
    loop {
        tokio::select! {
            biased;
            cmd = ctx.cmd_rx.recv() => match cmd {
                Some(Command::Interrupt) => return ErrorBodyWait::Interrupted,
                Some(Command::Send(next)) => ctx.pending_sends.push_back(next),
                None => return ErrorBodyWait::Closed,
            },
            _ = tokio::time::sleep_until(deadline) => {
                // Corpo travou: retorna o que já chegou para classificar pelo status HTTP.
                return ErrorBodyWait::Body(String::from_utf8_lossy(&out).into_owned());
            }
            item = stream.next() => match item {
                Some(Ok(chunk)) => {
                    let remaining = max_bytes.saturating_sub(out.len());
                    if remaining == 0 {
                        return ErrorBodyWait::Body(String::from_utf8_lossy(&out).into_owned());
                    }
                    out.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
                }
                Some(Err(_)) | None => {
                    return ErrorBodyWait::Body(String::from_utf8_lossy(&out).into_owned());
                }
            }
        }
    }
}

async fn stream_completion(
    ctx: &mut TurnCtx<'_>,
    body: Value,
    turn_partial: &mut String,
) -> StreamResult {
    let url = format!("{}/chat/completions", ctx.config.base_url);
    let send_fut = tokio::time::timeout(
        STREAM_HEADER_TIMEOUT,
        ctx.client
            .post(&url)
            .header(AUTHORIZATION, format!("Bearer {}", ctx.config.api_key))
            .header(CONTENT_TYPE, "application/json")
            .header(ACCEPT, "text/event-stream")
            .json(&body)
            .send(),
    );
    tokio::pin!(send_fut);

    let resp = loop {
        tokio::select! {
            biased;
            cmd = ctx.cmd_rx.recv() => match cmd {
                Some(Command::Interrupt) => return StreamResult::Interrupted(StreamAccumulator::default()),
                Some(Command::Send(next)) => ctx.pending_sends.push_back(next),
                None => return StreamResult::Closed,
            },
            res = &mut send_fut => match res {
                Ok(Ok(r)) => break r,
                Ok(Err(e)) => return StreamResult::Error {
                    message: error::from_reqwest(&e),
                    acc: StreamAccumulator::default(),
                },
                Err(_) => return StreamResult::Error {
                    message: "O OpenRouter demorou demais para responder (tempo esgotado).".into(),
                    acc: StreamAccumulator::default(),
                },
            },
        }
    };

    let status = resp.status();
    if !status.is_success() {
        let retry_after = resp
            .headers()
            .get(RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let text = match read_error_body_interruptible(resp, ctx, MAX_ERROR_BODY).await {
            ErrorBodyWait::Body(t) => t,
            ErrorBodyWait::Interrupted => {
                return StreamResult::Interrupted(StreamAccumulator::default());
            }
            ErrorBodyWait::Closed => return StreamResult::Closed,
        };
        return StreamResult::Error {
            message: error::from_http(status, retry_after.as_deref(), &text, &ctx.config.api_key),
            acc: StreamAccumulator::default(),
        };
    }

    let mut decoder = SseDecoder::default();
    let mut acc = StreamAccumulator::default();
    let mut stream = resp.bytes_stream();

    loop {
        let next_chunk = tokio::time::timeout(STREAM_CHUNK_TIMEOUT, stream.next());
        tokio::pin!(next_chunk);

        let item = loop {
            tokio::select! {
                biased;
                cmd = ctx.cmd_rx.recv() => match cmd {
                    Some(Command::Interrupt) => return StreamResult::Interrupted(acc),
                    Some(Command::Send(next)) => ctx.pending_sends.push_back(next),
                    None => return StreamResult::Closed,
                },
                res = &mut next_chunk => match res {
                    Ok(item) => break item,
                    Err(_) => return StreamResult::Error {
                        message: "Tempo esgotado aguardando o restante da resposta do OpenRouter.".into(),
                        acc,
                    },
                },
            }
        };

        let Some(chunk_res) = item else {
            if let Some(last) = decoder.finish()
                && let Some(stop) = apply_sse_data(&mut acc, &last, ctx, turn_partial)
            {
                return stop;
            }
            if acc.finish_reason.is_some() {
                return StreamResult::Complete {
                    acc,
                    saw_done: false,
                };
            }
            return StreamResult::Error {
                message: "A resposta do OpenRouter foi interrompida antes do fim.".into(),
                acc,
            };
        };

        let chunk = match chunk_res {
            Ok(c) => c,
            Err(e) => {
                return StreamResult::Error {
                    message: error::from_reqwest(&e),
                    acc,
                };
            }
        };

        let lines = match decoder.push(&chunk) {
            Ok(l) => l,
            Err(e) => return StreamResult::Error { message: e, acc },
        };

        for data in lines {
            if let Some(stop) = apply_sse_data(&mut acc, &data, ctx, turn_partial) {
                return stop;
            }
        }
    }
}

fn apply_sse_data(
    acc: &mut StreamAccumulator,
    data: &str,
    ctx: &TurnCtx<'_>,
    turn_partial: &mut String,
) -> Option<StreamResult> {
    let outcome = acc.feed(data);
    // Assim que qualquer sinal de web aparecer no stream, marca contaminação imediatamente.
    if acc.used_web_search && !emit_web_search_once(acc, ctx.ev_tx) {
        return Some(StreamResult::Closed);
    }
    match outcome {
        ChunkOutcome::Continue { delta_text } => {
            if let Some(text) = delta_text {
                turn_partial.push_str(&text);
                if ctx.ev_tx.send(Event::Delta(text)).is_err() {
                    return Some(StreamResult::Closed);
                }
            }
            None
        }
        ChunkOutcome::Done => Some(StreamResult::Complete {
            acc: std::mem::take(acc),
            saw_done: true,
        }),
        ChunkOutcome::Error(err_obj) => Some(StreamResult::Error {
            message: error::from_error_object(&err_obj, None, None, &ctx.config.api_key),
            acc: std::mem::take(acc),
        }),
    }
}

fn emit_result(
    ev_tx: &mpsc::UnboundedSender<Event>,
    ok: bool,
    text: String,
    started: Instant,
) -> DriverExit {
    let ev = Event::Result(TurnResult {
        ok,
        text,
        duration_ms: Some(started.elapsed().as_millis() as u64),
    });
    if ev_tx.send(ev).is_err() {
        DriverExit::Stop
    } else {
        DriverExit::Continue
    }
}
