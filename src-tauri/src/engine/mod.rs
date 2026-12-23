//! Motor de IA do Spark: mantém conversas prontas para uso,
//! executa um turno por vez e emite os eventos `spark://*` do contrato.

pub(crate) mod clock;
pub(crate) mod config;
pub mod options;
mod turn;

use crate::confirm::{self, Hub};
use crate::settings::EngineSettings;
use config::Config;
use serde::Serialize;
use serde_json::json;
use spark_engine::{Event, Io, McpServer, Provider, Secret, SpawnSpec, Worker, job};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, State};
use turn::{TurnSignals, TurnSlot};

const MSG_BUSY: &str = "Spark ainda está respondendo";
const MSG_CHANGING: &str = "Trocando o motor, tente de novo em instantes";
const MSG_CLOSING: &str = "O Spark está encerrando";
const MSG_MCP_MISSING: &str = "Ferramentas do Spark (abrir apps, volume…) indisponíveis: spark-mcp.exe não foi encontrado ao lado do Spark. Reinstale o Spark.";
const WATCHDOG_INTERVAL: Duration = Duration::from_secs(15);
/// Intervalo máximo entre revisões do prazo do turno (que se estende enquanto há confirmação pendente).
const DEADLINE_TICK: Duration = Duration::from_secs(1);
/// Prazo para o motor encerrar o turno depois de um `interrupt`; passou disso, promove o reserva.
const INTERRUPT_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EngineState {
    Starting,
    Ready,
    Busy,
    Error,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EngineStatus {
    pub provider: Provider,
    pub provider_name: &'static str,
    pub state: EngineState,
    pub model: String,
    pub detail: Option<String>,
    /// Aviso que não impede o uso (ex.: `spark-mcp.exe` ausente: sem ferramentas). Persiste entre estados.
    pub warning: Option<String>,
}

struct Core {
    status: EngineStatus,
    choice: EngineSettings,
    generation: u64,
    changing: bool,
    retry: Retry,
    active: Option<Worker>,
    spare: Option<Worker>,
    busy: bool,
    /// O processo principal já teve algum turno (há conversa a descartar).
    used: bool,
    warming: bool,
    closing: bool,
    last_activity: Instant,
    /// Turno vigente; cancelado por reset/promoção/falha.
    turn: TurnSlot,
}

#[derive(Default)]
struct Retry {
    failures: u32,
    last: Option<Instant>,
}

impl Retry {
    fn failed(&mut self, now: Instant) {
        self.failures = (self.failures + 1).min(6);
        self.last = Some(now);
    }

    fn allowed(&self, now: Instant, manual: bool) -> bool {
        let Some(last) = self.last else { return true };
        // 30 s a 15 min. Consultar o status antecipa uma tentativa, mas também tem limite.
        let secs = (15_u64 << self.failures).min(900);
        now.duration_since(last) >= Duration::from_secs(if manual { secs / 5 } else { secs })
    }
}

impl Core {
    fn new(choice: EngineSettings, cfg: &Config, warning: Option<String>) -> Self {
        let provider = choice.provider;
        Self {
            status: EngineStatus {
                provider,
                provider_name: provider.name(),
                model: choice.model(provider, &cfg.model),
                state: EngineState::Starting,
                detail: None,
                warning,
            },
            choice,
            generation: 0,
            changing: false,
            retry: Retry::default(),
            active: None,
            spare: None,
            busy: false,
            used: false,
            warming: false,
            closing: false,
            last_activity: Instant::now(),
            turn: TurnSlot::default(),
        }
    }

    fn check_available(&self) -> Result<(), String> {
        if self.closing {
            return Err(MSG_CLOSING.into());
        }
        if self.changing {
            return Err(MSG_CHANGING.into());
        }
        Ok(())
    }

    fn check_ask(&self) -> Result<(), String> {
        self.check_available()?;
        if self.busy {
            return Err(MSG_BUSY.into());
        }
        Ok(())
    }

    fn reserve_change(&mut self, restart: bool, voice: bool, pending: bool) -> Result<(), String> {
        self.check_available()?;
        if restart && (self.busy || voice || pending) {
            return Err("Encerre a interação atual antes de trocar o motor.".into());
        }
        self.changing = true;
        Ok(())
    }

    fn finish_change(
        &mut self,
        saved: Result<(), String>,
        choice: EngineSettings,
        cfg: &Config,
        unavailable: Option<String>,
    ) -> Result<[Option<Worker>; 2], String> {
        self.changing = false;
        saved?;
        let old = [self.active.take(), self.spare.take()];
        let mut next = Self::new(choice, cfg, self.status.warning.take());
        next.generation = self.generation + 1;
        next.closing = self.closing;
        if unavailable.is_some() {
            next.status.state = EngineState::Unavailable;
            next.status.detail = unavailable;
        }
        *self = next;
        Ok(old)
    }

    fn missing(&self) -> bool {
        self.active.is_none() || (self.choice.provider.keeps_spare() && self.spare.is_none())
    }

    fn needs_reset(&self) -> bool {
        !self.changing && !self.closing && (self.busy || self.used || self.active.is_none())
    }

    fn close(&mut self) -> [Option<Worker>; 2] {
        self.closing = true;
        self.turn.cancel();
        [self.active.take(), self.spare.take()]
    }

    fn begin_warm(&mut self, now: Instant, manual: bool) -> bool {
        if self.changing
            || self.closing
            || self.warming
            || !self.missing()
            || !self.retry.allowed(now, manual)
        {
            return false;
        }
        self.warming = true;
        true
    }

    fn accepts(&self, generation: u64) -> bool {
        generation == self.generation && !self.closing
    }

    /// Um aquecimento antigo não pode nem limpar a marca do novo.
    fn warmed(&mut self, generation: u64, w: Worker) -> Option<Worker> {
        if !self.accepts(generation) {
            return Some(w);
        }
        self.warming = false;
        self.retry = Retry::default();
        if self.active.is_none() {
            self.active = Some(w);
        } else if self.spare.is_none() && self.choice.provider.keeps_spare() {
            self.spare = Some(w);
        } else {
            return Some(w);
        }
        None
    }

    fn idle_expired(&self, minutes: u64, watchdog: bool) -> bool {
        // Sem reserva é o watchdog que limpa a conversa em segundo plano.
        (if self.choice.provider.keeps_spare() {
            !watchdog && self.spare.is_some()
        } else {
            watchdog
        }) && minutes > 0
            && self.used
            && self.last_activity.elapsed() > Duration::from_secs(minutes.saturating_mul(60))
    }
}

struct Inner {
    app: AppHandle,
    cfg: Config,
    /// Confirmação de ações sensíveis do `spark-mcp`.
    confirm: Arc<Hub>,
    /// Nome do pipe de confirmação (`None` = indisponível: o `spark-mcp` nega tudo).
    pipe: Option<String>,
    /// Caminho do `spark-mcp`, se existir ao lado do executável.
    mcp_exe: Option<PathBuf>,
    core: Mutex<Core>,
    next_worker: AtomicU64,
    next_turn: AtomicU64,
}

/// Estado gerenciado pelo Tauri.
#[derive(Clone)]
pub struct Engine(Arc<Inner>);

enum Outcome {
    /// Turno concluído (texto, duração em ms).
    Done(String, u64),
    /// Erro reportado pelo próprio motor; o processo segue utilizável.
    SoftError(String),
    /// Processo inutilizável (timeout, queda, falha de escrita).
    Fatal(String),
    /// O turno foi cancelado (reset/promoção); nada mais deve ser emitido.
    Cancelled,
    /// O motor encerrou o turno depois de um `interrupt`; o processo e a sessão seguem utilizáveis.
    Interrupted,
}

// ───────────────────────── setup / API pública ─────────────────────────

pub fn setup(app: &AppHandle) -> Result<crate::settings::Settings, Box<dyn std::error::Error>> {
    let handle = app.clone();
    let (cfg, settings, mcp_exe) =
        tauri::async_runtime::block_on(tauri::async_runtime::spawn_blocking(move || {
            let cfg = handle
                .path()
                .app_config_dir()
                .map(|dir| Config::load(&dir.join("config.json")))
                .unwrap_or_default();
            spark_engine::claude::remove_stale_configs();
            (cfg, crate::voice::load_settings(&handle), find_mcp_exe())
        }))?;
    let hub = confirm::setup(app, cfg.confirmar_acoes);
    let pipe = mcp_exe.as_ref().and_then(|_| confirm::start_server(&hub));
    let warning = mcp_exe.is_none().then(|| MSG_MCP_MISSING.to_string());
    let core = Core::new(settings.engine.clone(), &cfg, warning);
    let inner = Arc::new(Inner {
        app: app.clone(),
        cfg,
        confirm: hub,
        pipe,
        mcp_exe,
        core: Mutex::new(core),
        next_worker: AtomicU64::new(1),
        next_turn: AtomicU64::new(1),
    });
    app.manage(Engine(inner.clone()));
    inner.kick_warm();
    let w = inner.clone();
    tauri::async_runtime::spawn(async move { w.watchdog().await });
    Ok(settings)
}

#[tauri::command]
pub async fn ask(text: String, state: State<'_, Engine>) -> Result<u64, String> {
    state.0.clone().ask(text, |_| Ok(()))
}

#[tauri::command]
pub async fn reset_conversation(state: State<'_, Engine>) -> Result<(), String> {
    state.0.reset();
    Ok(())
}

#[tauri::command]
pub async fn engine_status(state: State<'_, Engine>) -> Result<EngineStatus, String> {
    let inner = state.0.clone();
    inner.try_warm(true);
    // A interface chama isto depois de registrar os ouvintes: um pedido de confirmação que ela
    // tenha perdido enquanto carregava vai de novo.
    inner.confirm.resend_pending();
    Ok(inner.lock().status.clone())
}

/// Pergunta vinda do próprio núcleo (ex.: voz). Mesmo contrato do comando `ask`.
///
/// `on_turn` recebe o `turn_id` reservado e roda SOB o lock do motor, ANTES de o turno começar a
/// executar: o chamador registra o dono do turno (ex.: a voz) sem perder nenhum delta/tool/done. Se
/// devolver `Err`, o turno é abortado sem efeitos. Regra de ordem de locks: o motor é sempre adquirido
/// ANTES de qualquer lock do chamador; `on_turn` não pode chamar o motor.
pub fn ask_text(
    app: &AppHandle,
    text: String,
    on_turn: impl FnOnce(u64) -> Result<(), String>,
) -> Result<u64, String> {
    match app.try_state::<Engine>() {
        Some(e) => e.0.clone().ask(text, on_turn),
        None => Err("Spark ainda está iniciando".into()),
    }
}

/// Há um turno em andamento (pergunta enviada e resposta ainda não concluída)?
pub fn is_busy(app: &AppHandle) -> bool {
    app.try_state::<Engine>().is_some_and(|e| e.0.lock().busy)
}

/// Cancela o turno em andamento (se houver), como o reset faz, sem tocar numa conversa ociosa.
pub fn cancel_turn(app: &AppHandle) {
    if let Some(e) = app.try_state::<Engine>() {
        e.0.cancel_turn();
    }
}

pub async fn reset(app: &AppHandle) {
    if let Some(e) = app.try_state::<Engine>() {
        e.0.reset();
    }
}

pub fn shutdown<R: tauri::Runtime>(app: &AppHandle<R>) {
    let workers = app
        .try_state::<Engine>()
        .map(|e| {
            let mut c = e.0.lock();
            let workers = c.close();
            e.0.confirm.cancel_all();
            workers
        })
        .unwrap_or_default();
    // O atualizador já está no Tokio e sai logo após o callback. Encerramos aqui,
    // fora do lock, inclusive os processos que ainda estão aquecendo.
    job::terminate_all();
    for mut worker in workers.into_iter().flatten() {
        worker.kill();
    }
}

fn prompt(cfg: &Config, provider: Provider) -> String {
    if provider == Provider::Claude {
        cfg.system_prompt.clone()
    } else {
        cfg.system_prompt.replace(
            "WebSearch/WebFetch",
            "a ferramenta de pesquisa na web do motor",
        )
    }
}

/// spark-mcp ao lado do executável, se existir.
fn find_mcp_exe() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let mcp = exe
        .parent()?
        .join(format!("spark-mcp{}", std::env::consts::EXE_SUFFIX));
    if mcp.is_file() {
        Some(mcp)
    } else {
        log::warn!(
            "{} não encontrado; o Spark seguirá sem ferramentas MCP",
            mcp.display()
        );
        None
    }
}

pub(crate) fn mcp_server(command: PathBuf, pipe: Option<&str>, token: Option<&str>) -> McpServer {
    let mut env = Vec::new();
    if let (Some(pipe), Some(token)) = (pipe, token) {
        // O PID deixa o spark-mcp conferir quem serve o pipe.
        env.push(("SPARK_CONFIRM_PIPE".into(), Secret(pipe.into())));
        env.push(("SPARK_CONFIRM_TOKEN".into(), Secret(token.into())));
        env.push((
            "SPARK_CONFIRM_PID".into(),
            Secret(std::process::id().to_string()),
        ));
    }
    McpServer { command, env }
}

/// O leitor fecha o canal na saída do motor. Não precisamos consultar processos sob o lock.
fn disconnected(worker: &Worker) -> bool {
    worker.io.as_ref().is_some_and(|io| {
        io.rx.is_closed() || matches!(&io.input, spark_engine::Input::Driver(tx) if tx.is_closed())
    })
}

/// O diagnóstico é só para a interface. Descartamos linhas que possam conter credenciais.
fn fatal_message(mut message: String, stderr: &str, token: Option<&str>) -> String {
    let token = token.filter(|t| !t.is_empty());
    if let Some(t) = token {
        message = message.replace(t, "[oculto]");
    }
    let detail = stderr
        .split(" | ")
        .map(str::trim)
        .filter(|line| {
            if line.is_empty() || token.is_some_and(|t| line.contains(t)) {
                return false;
            }
            let lower = line.to_ascii_lowercase();
            ![
                "authorization",
                "bearer ",
                "api_key",
                "api-key",
                "token=",
                "sk-",
            ]
            .iter()
            .any(|marker| lower.contains(marker))
        })
        .collect::<Vec<_>>()
        .join(" | ");
    if !detail.is_empty() && !message.contains(&detail) {
        message.push_str(": ");
        message.extend(detail.chars().filter(|c| !c.is_control()).take(500));
    }
    message
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, Core> {
        self.core.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn emit<S: Serialize + Clone>(&self, event: &str, payload: S) {
        if let Err(e) = self.app.emit(event, payload) {
            log::debug!("falha ao emitir {event}: {e}");
        }
    }

    fn set_status(&self, c: &mut Core, state: EngineState, detail: Option<String>) {
        if c.status.state != state || c.status.detail != detail {
            c.status.state = state;
            c.status.detail = detail;
            self.emit("spark://status", c.status.clone());
        }
    }

    /// Evento terminal de um turno cancelado/interrompido: `done` (parcial) se foi interrompido pela
    /// voz, erro "Conversa reiniciada" se foi um reset. Sai uma única vez por turno.
    fn emit_turn_end(&self, end: &turn::TurnEnd) {
        if end.interrupted {
            self.emit(
                "spark://done",
                json!({"turn_id": end.id, "text": end.partial, "duration_ms": end.duration_ms}),
            );
        } else {
            self.emit(
                "spark://error",
                json!({"turn_id": end.id, "message": "Conversa reiniciada"}),
            );
        }
    }

    /// Promove o reserva a principal (descartando o atual). Chamar `kick_warm` depois.
    fn promote(&self, c: &mut Core) {
        // Cancela o turno em andamento: este é o ÚLTIMO evento dele (erro terminal);
        // depois disso `emit_if_current` bloqueia qualquer delta/tool/done/error do turno.
        if let Some(end) = c.turn.cancel() {
            self.emit_turn_end(&end);
        }
        // Confirmação pendente = negada (`cancelado`); a conversa recomeça sem histórico de web.
        self.confirm.cancel_all();
        if let Some(old) = c.active.take() {
            self.retire(old);
        }
        c.active = c.spare.take();
        if c.active.as_ref().is_some_and(disconnected)
            && let Some(dead) = c.active.take()
        {
            self.retire(dead);
        }
        c.busy = false;
        c.used = false;
        c.last_activity = Instant::now();
        if c.active.is_some() {
            self.set_status(c, EngineState::Ready, None);
        } else {
            self.set_status(c, EngineState::Starting, None);
        }
    }

    /// Interrompe o turno em andamento SEM perder a conversa: manda `interrupt` ao motor (o processo e
    /// a sessão continuam) e silencia o turno (nenhum evento dele chega à interface nem à voz).
    /// Se o motor não encerrar o turno em `INTERRUPT_TIMEOUT`, cai no `promote` (descarta o processo).
    fn cancel_turn(self: &Arc<Self>) {
        let turn_id = {
            let mut c = self.lock();
            if !c.busy {
                return;
            }
            let id = c.turn.current_id();
            if id.is_none() || !c.turn.interrupt() {
                if id.is_none() {
                    self.promote(&mut c);
                    drop(c);
                    self.kick_warm();
                }
                return;
            }
            // O turno ficou mudo: nenhuma ação dele pode mais ser confirmada.
            self.confirm.cancel_all();
            id
        };
        let Some(turn_id) = turn_id else { return };
        let me = self.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(INTERRUPT_TIMEOUT + Duration::from_millis(500)).await;
            {
                let mut c = me.lock();
                // Ainda interrompido e não encerrado: o motor não respondeu
                // (`promote` emite o `done` terminal do turno).
                if !c.turn.is_interrupted(turn_id) {
                    return;
                }
                log::warn!("interrupção do turno {turn_id} sem resposta; promovendo o reserva");
                me.promote(&mut c);
            }
            me.kick_warm();
        });
    }

    fn reset(self: &Arc<Self>) {
        {
            let mut c = self.lock();
            if !c.needs_reset() {
                return;
            }
            if c.busy || c.used {
                self.promote(&mut c);
            }
        }
        // "Nova conversa" também permite tentar de novo quando a primeira falhou.
        self.try_warm(true);
    }

    /// O encerramento também apaga arquivos temporários. Nunca fazê-lo sob o lock.
    fn retire(&self, mut worker: Worker) {
        if let Some(t) = &worker.token {
            self.confirm.forget_worker(t);
        }
        tauri::async_runtime::spawn_blocking(move || worker.kill());
    }

    fn kick_warm(self: &Arc<Self>) {
        self.try_warm(false);
    }

    fn try_warm(self: &Arc<Self>, manual: bool) {
        let (generation, provider, model) = {
            let mut c = self.lock();
            if !c.begin_warm(Instant::now(), manual) {
                return;
            }
            (c.generation, c.choice.provider, c.status.model.clone())
        };
        let me = self.clone();
        tauri::async_runtime::spawn(async move {
            let result = me.spawn_worker(provider, model).await;
            let mut c = me.lock();
            match result {
                Ok(w) => {
                    let first = c.active.is_none();
                    if let Some(old) = c.warmed(generation, w) {
                        me.retire(old);
                        return;
                    }
                    if first {
                        me.set_status(&mut c, EngineState::Ready, None);
                    }
                    drop(c);
                    me.kick_warm();
                }
                Err((state, message)) => {
                    if !c.accepts(generation) {
                        return;
                    }
                    c.warming = false;
                    c.retry.failed(Instant::now());
                    if c.active.is_none() {
                        me.set_status(&mut c, state, Some(message));
                    }
                }
            }
        });
    }

    async fn spawn_worker(
        self: &Arc<Self>,
        provider: Provider,
        model: String,
    ) -> Result<Worker, (EngineState, String)> {
        let me = self.clone();
        let mut w = tauri::async_runtime::spawn_blocking(move || {
            let (launcher, api) = options::connection(&me.cfg, provider)
                .map_err(|e| (EngineState::Unavailable, e))?;
            if provider == Provider::OpenRouter && api.is_none() {
                return Err((EngineState::Unavailable, options::NO_KEY.into()));
            }
            let id = me.next_worker.fetch_add(1, Ordering::Relaxed);
            let token = me.pipe.as_ref().and_then(|_| confirm::random_hex(16).ok());
            let spec = SpawnSpec {
                provider,
                launcher,
                api,
                model,
                system_prompt: prompt(&me.cfg, provider),
                mcp: me
                    .mcp_exe
                    .clone()
                    .map(|exe| mcp_server(exe, me.pipe.as_deref(), token.as_deref())),
            };
            let mut w = spark_engine::spawn(&spec, id).map_err(|e| (EngineState::Error, e))?;
            // O encerramento pode ter passado pelo job antes da associação do processo.
            if job::is_shutdown() {
                w.kill();
                return Err((EngineState::Unavailable, MSG_CLOSING.into()));
            }
            w.token = token;
            Ok(w)
        })
        .await
        .map_err(|_| {
            (
                EngineState::Error,
                format!("Falha ao iniciar {}.", provider.name()),
            )
        })??;
        if let Err(e) = w.warm_up().await {
            self.retire(w);
            return Err((EngineState::Error, e));
        }
        // Alguns drivers podem encerrar logo depois do Init. Também precisam da espera.
        if !w.is_alive() || disconnected(&w) {
            self.retire(w);
            return Err((
                EngineState::Error,
                format!("{} encerrou ao iniciar.", provider.name()),
            ));
        }
        Ok(w)
    }

    async fn watchdog(self: Arc<Self>) {
        loop {
            tokio::time::sleep(WATCHDOG_INTERVAL).await;
            {
                let mut c = self.lock();
                if c.closing {
                    return;
                }
                if !c.busy && !c.changing {
                    self.check_workers(&mut c, true);
                }
            }
            self.kick_warm();
        }
    }

    fn check_workers(&self, c: &mut Core, watchdog: bool) {
        if c.spare.as_ref().is_some_and(disconnected)
            && let Some(w) = c.spare.take()
        {
            self.retire(w);
        }
        if c.active.as_ref().is_some_and(disconnected)
            || c.idle_expired(self.cfg.idle_reset_minutes, watchdog)
        {
            self.promote(c);
        }
    }

    fn ask(
        self: Arc<Self>,
        text: String,
        on_turn: impl FnOnce(u64) -> Result<(), String>,
    ) -> Result<u64, String> {
        let text = text.trim().to_owned();
        if text.is_empty() {
            return Err("Mensagem vazia".into());
        }
        let started = {
            let mut c = self.lock();
            c.check_ask()?;
            self.check_workers(&mut c, false);
            match c
                .active
                .as_mut()
                .and_then(|w| w.io.take().map(|io| (w.token.clone(), w.root_pid(), io)))
            {
                Some((token, pid, io)) => {
                    let turn_id = self.next_turn.fetch_add(1, Ordering::Relaxed);
                    // O dono do turno (voz) se registra antes de qualquer evento poder sair.
                    if let Err(e) = on_turn(turn_id) {
                        if let Some(w) = c.active.as_mut() {
                            w.io = Some(io);
                        }
                        return Err(e);
                    }
                    c.busy = true;
                    let first = !c.used;
                    let signals = c.turn.begin(turn_id);
                    crate::vision::freeze(turn_id);
                    if let Some(t) = &token {
                        self.confirm.begin_turn(turn_id, t, pid);
                    }
                    self.set_status(&mut c, EngineState::Busy, None);
                    Ok((turn_id, io, signals, token, first))
                }
                None => Err(match c.status.state {
                    EngineState::Unavailable | EngineState::Error => c
                        .status
                        .detail
                        .clone()
                        .unwrap_or_else(|| "Spark indisponível".into()),
                    _ => "Spark está iniciando, tente de novo em instantes".into(),
                }),
            }
        };
        self.kick_warm();
        let (turn_id, io, signals, token, first) = started?;
        let question = text;
        let mut text = clock::with_clock(&question);
        if first {
            // Começo de conversa: o processo ainda não conhece a memória.
            text.insert_str(0, &crate::memory::block(&self.app));
        }
        let me = self.clone();
        tauri::async_runtime::spawn(async move {
            me.run_turn(turn_id, io, signals, token, question, text)
                .await
        });
        Ok(turn_id)
    }

    async fn run_turn(
        self: Arc<Self>,
        turn_id: u64,
        mut io: Io,
        signals: TurnSignals,
        token: Option<String>,
        question: String,
        text: String,
    ) {
        let started = Instant::now();
        let outcome = self
            .drive(turn_id, &mut io, &text, started, signals, token.as_deref())
            .await;
        // O turno acabou (qualquer desfecho): confirmação pendente = negada; ações novas = sem turno.
        self.confirm.end_turn(turn_id);
        crate::vision::unfreeze(turn_id);
        // Antes de um `promote` esquecer o worker. Sem token as ferramentas não são observadas: assume que sim.
        let external = token
            .as_deref()
            .is_none_or(|t| self.confirm.saw_external(t));

        {
            let mut c = self.lock();
            // Cancelado (reset/promoção/shutdown): o erro terminal já foi emitido por
            // `promote`; aqui não se emite mais NADA deste turno.
            let Some(end) = c.turn.finish(turn_id) else {
                return;
            };
            if end.interrupted {
                // Turno interrompido pela voz: um único `done` terminal com o parcial.
                // Sai ANTES de `busy` voltar a falso, logo antes de qualquer turno novo.
                self.emit_turn_end(&end);
                crate::history::record(&self.app, question, end.partial, external);
                match outcome {
                    Outcome::Fatal(_) => self.promote(&mut c),
                    Outcome::Cancelled => {}
                    _ => self.finish_ok(&mut c, io),
                }
                drop(c);
                self.kick_warm();
                return;
            }
            match outcome {
                Outcome::Cancelled | Outcome::Interrupted => {}
                Outcome::Done(text, ms) => {
                    self.emit(
                        "spark://done",
                        json!({"turn_id": turn_id, "text": text, "duration_ms": ms}),
                    );
                    crate::history::record(&self.app, question, text, external);
                    self.finish_ok(&mut c, io);
                }
                Outcome::SoftError(msg) => {
                    self.emit("spark://error", json!({"turn_id": turn_id, "message": msg}));
                    self.finish_ok(&mut c, io);
                }
                Outcome::Fatal(msg) => {
                    log::warn!("turno {turn_id} falhou em {}", c.status.provider_name);
                    let stderr = c
                        .active
                        .as_ref()
                        .map(Worker::stderr_summary)
                        .unwrap_or_default();
                    let msg = fatal_message(msg, &stderr, token.as_deref());
                    self.emit("spark://error", json!({"turn_id": turn_id, "message": msg}));
                    self.promote(&mut c);
                }
            }
        }
        self.kick_warm();
    }

    fn finish_ok(&self, c: &mut Core, io: Io) {
        if let Some(w) = c.active.as_mut() {
            w.io = Some(io);
        }
        c.busy = false;
        c.used = true;
        c.last_activity = Instant::now();
        self.set_status(c, EngineState::Ready, None);
    }

    /// Emite um evento do turno SOMENTE se ele ainda for o vigente (checagem e emissão
    /// sob o mesmo lock, então nada sai depois de um cancelamento ou interrupção).
    fn emit_if_current(
        &self,
        turn_id: u64,
        event: &str,
        payload: serde_json::Value,
        partial: Option<&str>,
    ) -> Emit {
        let mut c = self.lock();
        if c.turn.is_current(turn_id) {
            if let Some(t) = partial {
                c.turn.push_partial(turn_id, t);
            }
            self.emit(event, payload);
            Emit::Sent
        } else if c.turn.is_interrupted(turn_id) {
            Emit::Muted
        } else {
            Emit::Cancelled
        }
    }

    /// Todo evento lido do stdout do worker passa por aqui ANTES de qualquer checagem de turno:
    /// `tool_use` de WebSearch/WebFetch contaminam o worker; os de `abrir_app`/`definir_volume`
    /// são a barreira de ordenação stdout × pipe do canal de confirmação.
    ///
    /// `credit`: o `tool_use` completo das ferramentas de ação vira crédito de barreira (só para
    /// eventos do turno atual; a drenagem de resíduos passa `false`).
    fn observe(&self, token: Option<&str>, ev: &Event, credit: bool) {
        let Some(t) = token else { return };
        match ev {
            Event::ToolStart(name) => self.confirm.observe_tool(t, name),
            Event::ToolCalls(calls) => {
                for (name, input) in calls {
                    self.confirm.observe_call(t, name, input, credit);
                }
            }
            _ => {}
        }
    }

    /// Envia a mensagem e repassa os eventos até o `result`. Escrita e leitura compartilham
    /// o MESMO prazo; o cancelamento interrompe ambas. Uma interrupção (voz) manda `interrupt`
    /// ao motor, descarta os eventos restantes e espera o `result` por `INTERRUPT_TIMEOUT`.
    async fn drive(
        &self,
        turn_id: u64,
        io: &mut Io,
        text: &str,
        started: Instant,
        signals: TurnSignals,
        token: Option<&str>,
    ) -> Outcome {
        let TurnSignals {
            mut cancel,
            mut interrupt,
        } = signals;
        // Descarta resíduos do turno anterior (ex.: `init` tardio). Eles ainda contam para a
        // contaminação por web do worker: a marcação vale para TODO evento lido dele.
        while let Ok(ev) = io.rx.try_recv() {
            self.observe(token, &ev, false);
            if let Event::Failed(reason) = ev {
                return Outcome::Fatal(reason);
            }
        }
        log::debug!(
            "turno {turn_id}: enviando {} caracteres",
            text.chars().count()
        );
        let name = self.lock().status.provider_name;
        let deadline =
            tokio::time::Instant::now() + Duration::from_secs(self.cfg.turn_timeout_secs.max(1));
        let work = async {
            // A escrita não é interrompível: abortar no meio corromperia a linha no stdin.
            // Uma interrupção pedida durante o envio é tratada logo depois dele.
            match tokio::time::timeout_at(deadline, io.send(text)).await {
                Err(_) => return Outcome::Fatal("tempo esgotado ao enviar a mensagem".into()),
                Ok(Err(e)) => {
                    return Outcome::Fatal(format!("falha ao escrever no {name}: {e}"));
                }
                Ok(Ok(())) => {}
            }
            let mut interrupt_deadline: Option<tokio::time::Instant> = None;
            loop {
                // O tempo esperando confirmação do usuário não conta para o prazo do turno.
                let turn_limit = deadline + self.confirm.paused(turn_id);
                let limit = interrupt_deadline.map_or(turn_limit, |t| t.min(turn_limit));
                let slice = (tokio::time::Instant::now() + DEADLINE_TICK).min(limit);
                let wake = tokio::select! {
                    biased;
                    r = interrupt.changed(), if interrupt_deadline.is_none() => match r {
                        Ok(()) => Wake::Interrupt,
                        Err(_) => return Outcome::Cancelled,
                    },
                    r = tokio::time::timeout_at(slice, io.rx.recv()) => Wake::Event(r),
                };
                let ev = match wake {
                    Wake::Interrupt => {
                        if let Err(e) = io.interrupt(&format!("spark_int_{turn_id}")).await {
                            return Outcome::Fatal(format!("falha ao interromper o {name}: {e}"));
                        }
                        interrupt_deadline = Some(tokio::time::Instant::now() + INTERRUPT_TIMEOUT);
                        continue;
                    }
                    Wake::Event(Err(_)) if tokio::time::Instant::now() < limit => continue,
                    Wake::Event(Err(_)) => {
                        return Outcome::Fatal(if interrupt_deadline.is_some() {
                            format!("o {name} não encerrou o turno interrompido")
                        } else {
                            "tempo esgotado esperando a resposta".into()
                        });
                    }
                    Wake::Event(Ok(None)) => {
                        return Outcome::Fatal(format!("o {name} encerrou inesperadamente"));
                    }
                    Wake::Event(Ok(Some(ev))) => ev,
                };
                // Antes de qualquer checagem de turno atual/mudo/interrompido.
                self.observe(token, &ev, true);
                match ev {
                    Event::Failed(reason) => return Outcome::Fatal(reason),
                    Event::Result(_) if interrupt_deadline.is_some() => {
                        return Outcome::Interrupted;
                    }
                    _ if interrupt_deadline.is_some() => continue,
                    Event::Delta(t) => {
                        match self.emit_if_current(
                            turn_id,
                            "spark://delta",
                            json!({"turn_id": turn_id, "text": t}),
                            Some(&t),
                        ) {
                            Emit::Sent | Emit::Muted => {}
                            Emit::Cancelled => return Outcome::Cancelled,
                        }
                    }
                    Event::ToolStart(name) => {
                        match self.emit_if_current(
                            turn_id,
                            "spark://tool",
                            json!({"turn_id": turn_id, "name": name}),
                            None,
                        ) {
                            Emit::Sent | Emit::Muted => {}
                            Emit::Cancelled => return Outcome::Cancelled,
                        }
                    }
                    Event::Result(r) if r.ok => {
                        let ms = r
                            .duration_ms
                            .unwrap_or_else(|| started.elapsed().as_millis() as u64);
                        return Outcome::Done(r.text, ms);
                    }
                    Event::Result(r) => return Outcome::SoftError(r.text),
                    Event::Init | Event::Other | Event::ToolCalls(_) => {}
                }
            }
        };
        tokio::select! {
            biased;
            _ = cancel.changed() => Outcome::Cancelled,
            out = work => out,
        }
    }
}

enum Emit {
    Sent,
    /// Turno interrompido: o evento é descartado, mas o turno segue até o `result`.
    Muted,
    Cancelled,
}

enum Wake {
    Interrupt,
    Event(Result<Option<Event>, tokio::time::error::Elapsed>),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn worker(id: u64, provider: Provider) -> Worker {
        Worker {
            id,
            provider,
            io: None,
            token: None,
            proc: None,
            cfg_file: None,
        }
    }

    fn core() -> Core {
        Core::new(EngineSettings::default(), &Config::default(), None)
    }

    fn codex() -> EngineSettings {
        EngineSettings {
            provider: Provider::Codex,
            models: [(Provider::Codex, "luna".into())].into(),
        }
    }

    #[test]
    fn closing_cancels_the_turn_and_takes_both_workers_once() {
        let mut c = core();
        c.active = Some(worker(1, Provider::Claude));
        c.spare = Some(worker(2, Provider::Claude));
        c.busy = true;
        let signals = c.turn.begin(1);
        let workers = c.close();
        assert_eq!(workers.map(|w| w.unwrap().id), [1, 2]);
        assert!(*signals.cancel.borrow());
        assert!(!c.begin_warm(Instant::now(), true));
        assert!(!c.needs_reset());
        assert!(c.close().iter().all(Option::is_none));
    }

    #[cfg(windows)]
    #[test]
    fn shutdown_with_and_without_tokio() {
        use spark_engine::proc::Proc;
        use tokio::runtime::Builder;

        // terminate_all é definitivo. Cada cenário precisa do próprio job do app.
        const MODE: &str = "SPARK_TEST_SHUTDOWN_RUNTIME";
        let Ok(mode) = std::env::var(MODE) else {
            for mode in ["multi_thread", "current_thread", "fora"] {
                let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--nocapture",
                        "--exact",
                        std::thread::current().name().unwrap(),
                    ])
                    .env(MODE, mode)
                    .stdout(std::process::Stdio::null())
                    .spawn()
                    .unwrap();
                let start = Instant::now();
                loop {
                    if let Some(status) = child.try_wait().unwrap() {
                        assert!(status.success(), "{mode}: {status}");
                        break;
                    }
                    if start.elapsed() > Duration::from_secs(20) {
                        let _ = child.kill();
                        let _ = child.wait();
                        panic!("shutdown travou em {mode}");
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
            return;
        };

        let app = tauri::test::mock_app();
        let rt = if mode == "multi_thread" {
            Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap()
        } else {
            Builder::new_current_thread().enable_all().build().unwrap()
        };
        // Um processo ainda em aquecimento pertence ao job, mas não está no Core.
        let (mut proc, _stdin, _stdout) = {
            let _enter = rt.enter();
            Proc::spawn(
                "teste",
                &"cmd.exe".into(),
                &["/d".into(), "/q".into()],
                &[],
                &std::env::temp_dir(),
            )
            .unwrap()
        };
        assert!(proc.is_alive() && !job::is_shutdown());
        if mode == "fora" {
            shutdown(app.handle());
        } else {
            let handle = app.handle().clone();
            rt.block_on(async {
                tokio::spawn(async move { shutdown(&handle) })
                    .await
                    .unwrap()
            });
        }
        assert!(job::is_shutdown());
        let start = Instant::now();
        while proc.is_alive() {
            assert!(start.elapsed() < Duration::from_secs(3), "processo órfão");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn fatal_error_keeps_the_diagnostic_but_not_credentials() {
        let msg = "O Claude Code encerrou";
        let why = "Opção desconhecida";
        assert_eq!(fatal_message(msg.into(), "", None), msg);
        assert_eq!(
            fatal_message(msg.into(), why, None),
            format!("{msg}: {why}")
        );
        let summary = format!("Authorization: Bearer teste | valor-privado | {why}");
        assert_eq!(
            fatal_message(
                "Falha valor-privado".into(),
                &summary,
                Some("valor-privado")
            ),
            format!("Falha [oculto]: {why}")
        );
    }

    #[test]
    fn ask_distinguishes_a_turn_from_switching_and_shutdown() {
        let mut c = core();
        c.busy = true;
        assert_eq!(c.check_ask().unwrap_err(), MSG_BUSY);
        c.busy = false;
        c.reserve_change(true, false, false).unwrap();
        assert_eq!(c.check_ask().unwrap_err(), MSG_CHANGING);
        c.closing = true;
        assert_eq!(c.check_ask().unwrap_err(), MSG_CLOSING);
    }

    #[test]
    fn warmup_waits_for_the_switch_even_on_manual_retry() {
        let mut c = core();
        c.reserve_change(true, false, false).unwrap();
        let now = Instant::now();
        assert!(!c.begin_warm(now, false));
        assert!(!c.begin_warm(now, true));
        assert!(!c.warming);
        c.finish_change(Ok(()), codex(), &Config::default(), None)
            .unwrap();
        assert!(c.begin_warm(now, false));
        assert!(!c.begin_warm(now, true));
    }

    #[test]
    fn reset_retries_a_failed_warmup_but_keeps_an_unused_worker() {
        let mut c = core();
        c.active = Some(worker(1, Provider::Claude));
        assert!(!c.needs_reset());
        c.active = None;
        c.status.state = EngineState::Error;
        assert!(c.needs_reset());
        let now = Instant::now();
        c.retry.failed(now);
        assert!(!c.begin_warm(now, true));
        let later = now + Duration::from_secs(6);
        assert!(!c.begin_warm(later, false));
        assert!(c.begin_warm(later, true));
    }

    #[test]
    fn switch_refuses_live_interactions_and_concurrent_saves() {
        let mut c = core();
        c.busy = true;
        assert!(c.reserve_change(true, false, false).is_err());
        c.busy = false;
        assert!(c.reserve_change(true, true, false).is_err());
        assert!(c.reserve_change(true, false, true).is_err());
        c.reserve_change(true, false, false).unwrap();
        assert!(c.reserve_change(true, false, false).is_err());
    }

    #[test]
    fn switch_only_discards_conversation_and_spare_after_save() {
        let mut c = core();
        c.active = Some(worker(1, Provider::Claude));
        c.spare = Some(worker(2, Provider::Claude));
        c.used = true;
        let cfg = Config::default();
        c.reserve_change(true, false, false).unwrap();
        assert!(
            c.finish_change(Err("disco".into()), codex(), &cfg, None)
                .is_err()
        );
        assert!(c.used && !c.changing);
        assert_eq!(c.generation, 0);
        assert_eq!(c.status.provider, Provider::Claude);
        assert_eq!(c.status.model, "haiku");
        c.reserve_change(true, false, false).unwrap();
        let old = c.finish_change(Ok(()), codex(), &cfg, None).unwrap();
        assert_eq!(old.map(|w| w.unwrap().id), [1, 2]);
        assert!(!c.used && !c.changing && c.active.is_none() && c.spare.is_none());
        assert_eq!(c.status.provider, Provider::Codex);
        assert_eq!(c.status.provider_name, "Codex");
        assert_eq!(c.status.model, "luna");
        assert_eq!(c.status.state, EngineState::Starting);
    }

    #[test]
    fn removing_current_api_key_invalidates_workers() {
        let cfg = Config::default();
        let choice = EngineSettings {
            provider: Provider::OpenRouter,
            ..Default::default()
        };
        let mut c = Core::new(choice.clone(), &cfg, None);
        c.active = Some(worker(1, choice.provider));
        c.spare = Some(worker(2, choice.provider));
        c.reserve_change(true, false, false).unwrap();
        c.finish_change(Ok(()), choice, &cfg, Some(options::NO_KEY.into()))
            .unwrap();
        assert_eq!(c.status.state, EngineState::Unavailable);
        assert_eq!(c.status.model, "openrouter/auto");
        assert!(c.active.is_none() && c.spare.is_none());
        assert!(!c.accepts(0));
    }

    #[test]
    fn previous_generation_cannot_replace_current_warmup() {
        let mut c = core();
        let generation = c.generation;
        c.warming = true;
        c.retry.failed(Instant::now());
        c.finish_change(Ok(()), codex(), &Config::default(), None)
            .unwrap();
        assert!(!c.warming && c.retry.allowed(Instant::now(), false));
        c.warming = true;
        let stale = c.warmed(generation, worker(1, Provider::Claude));
        assert_eq!(stale.unwrap().id, 1);
        assert!(c.active.is_none() && c.warming);
        assert!(c.warmed(c.generation, worker(2, Provider::Codex)).is_none());
        assert!(!c.warming && !c.missing());
    }

    #[test]
    fn retry_slows_down_even_with_status_requests() {
        let mut retry = Retry::default();
        let now = Instant::now();
        for seconds in [30, 60, 120, 240, 480, 900, 900] {
            retry.failed(now);
            for (manual, delay) in [(false, seconds), (true, seconds / 5)] {
                assert!(!retry.allowed(now + Duration::from_secs(delay - 1), manual));
                assert!(retry.allowed(now + Duration::from_secs(delay), manual));
            }
        }
    }

    #[test]
    fn idle_without_spare_resets_in_watchdog() {
        for provider in Provider::ALL {
            let mut c = Core::new(
                EngineSettings {
                    provider,
                    ..Default::default()
                },
                &Config::default(),
                None,
            );
            c.active = Some(worker(1, provider));
            assert_eq!(c.missing(), provider.keeps_spare());
            if provider.keeps_spare() {
                c.spare = Some(worker(2, provider));
            }
            c.used = true;
            c.last_activity -= Duration::from_secs(61);
            assert!(!c.idle_expired(0, true));
            assert_eq!(c.idle_expired(1, true), !provider.keeps_spare());
            assert_eq!(c.idle_expired(1, false), provider.keeps_spare());
        }
    }

    #[test]
    fn mcp_env_is_per_worker_and_requires_both_values() {
        let mcp = |token| mcp_server("spark-mcp.exe".into(), Some("pipe"), token);
        let env = mcp(Some("teste")).env;
        assert_eq!(env[0], ("SPARK_CONFIRM_PIPE".into(), Secret("pipe".into())));
        assert_eq!(
            env[1],
            ("SPARK_CONFIRM_TOKEN".into(), Secret("teste".into()))
        );
        assert_eq!(
            env[2],
            (
                "SPARK_CONFIRM_PID".into(),
                Secret(std::process::id().to_string())
            )
        );
        assert!(mcp(None).env.is_empty());
    }

    #[test]
    fn prompt_only_changes_web_tool_names() {
        let cfg = Config::default();
        assert_eq!(
            prompt(&cfg, Provider::Claude),
            config::DEFAULT_SYSTEM_PROMPT
        );
        for provider in Provider::ALL.into_iter().skip(1) {
            let adapted = prompt(&cfg, provider);
            assert!(!adapted.contains("WebSearch/WebFetch"));
            assert_eq!(
                adapted.replace(
                    "a ferramenta de pesquisa na web do motor",
                    "WebSearch/WebFetch"
                ),
                cfg.system_prompt
            );
        }
    }
}
