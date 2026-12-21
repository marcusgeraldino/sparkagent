//! Motor de IA do Spark: mantém processos `claude` aquecidos (principal + reserva),
//! executa um turno por vez e emite os eventos `spark://*` do contrato.

mod clock;
mod config;
mod job;
mod parser;
mod process;
mod turn;

use config::Config;
use parser::Parsed;
use process::{Io, SpawnSpec, Worker};
use serde::Serialize;
use serde_json::json;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, State};
use turn::{TurnSignals, TurnSlot};

const MSG_BUSY: &str = "Spark ainda está respondendo";
const MSG_NOT_FOUND: &str =
    "Claude CLI não encontrado — instale o Claude Code e rode `claude` uma vez para logar";
const WATCHDOG_INTERVAL: Duration = Duration::from_secs(15);
/// Prazo para o claude encerrar o turno depois de um `interrupt`; passou disso, promove o reserva.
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
    pub state: EngineState,
    pub model: String,
    pub detail: Option<String>,
}

struct Core {
    status: EngineStatus,
    spec: Option<SpawnSpec>,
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

struct Inner {
    app: AppHandle,
    cfg: Config,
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
    /// Erro reportado pelo próprio claude; o processo segue utilizável.
    SoftError(String),
    /// Processo inutilizável (timeout, queda, falha de escrita).
    Fatal(String),
    /// O turno foi cancelado (reset/promoção); nada mais deve ser emitido.
    Cancelled,
    /// O claude encerrou o turno depois de um `interrupt`; o processo e a sessão seguem utilizáveis.
    Interrupted,
}

// ───────────────────────── setup / API pública ─────────────────────────

pub fn setup(app: &AppHandle) -> Result<(), Box<dyn std::error::Error>> {
    let cfg = match app.path().app_config_dir() {
        Ok(dir) => Config::load(&dir.join("config.json")),
        Err(e) => {
            log::warn!("sem diretório de configuração: {e}");
            Config::default()
        }
    };
    let spec = build_spec(&cfg);
    let status = match &spec {
        Some(_) => EngineStatus {
            state: EngineState::Starting,
            model: cfg.model.clone(),
            detail: None,
        },
        None => EngineStatus {
            state: EngineState::Unavailable,
            model: cfg.model.clone(),
            detail: Some(MSG_NOT_FOUND.into()),
        },
    };
    let inner = Arc::new(Inner {
        app: app.clone(),
        cfg,
        core: Mutex::new(Core {
            status,
            spec,
            active: None,
            spare: None,
            busy: false,
            used: false,
            warming: false,
            closing: false,
            last_activity: Instant::now(),
            turn: TurnSlot::default(),
        }),
        next_worker: AtomicU64::new(1),
        next_turn: AtomicU64::new(1),
    });
    app.manage(Engine(inner.clone()));
    inner.kick_warm();
    let w = inner.clone();
    tauri::async_runtime::spawn(async move { w.watchdog().await });
    Ok(())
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
    inner.kick_warm(); // reavalia "unavailable" (ex.: usuário instalou o claude depois)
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

pub fn shutdown(app: &AppHandle) {
    if let Some(e) = app.try_state::<Engine>() {
        let mut c = e.0.lock();
        c.closing = true;
        let core = &mut *c;
        core.turn.cancel();
        for w in [core.active.take(), core.spare.take()]
            .into_iter()
            .flatten()
        {
            let mut w = w;
            w.kill();
        }
    }
    // Cobre também workers ainda em `warm_up` (não registrados no Core).
    job::terminate_all();
}

// ───────────────────────── implementação ─────────────────────────

fn build_spec(cfg: &Config) -> Option<SpawnSpec> {
    let Some(claude) = process::resolve_claude(&cfg.claude_path) else {
        log::warn!("claude '{}' não encontrado no PATH", cfg.claude_path);
        return None;
    };
    Some(SpawnSpec {
        claude,
        model: cfg.model.clone(),
        system_prompt: cfg.system_prompt.clone(),
        mcp_config: prepare_mcp_config(),
    })
}

/// Escreve o JSON de configuração MCP se `spark-mcp` existir ao lado do executável.
fn prepare_mcp_config() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let mcp = exe
        .parent()?
        .join(format!("spark-mcp{}", std::env::consts::EXE_SUFFIX));
    if !mcp.is_file() {
        log::warn!(
            "{} não encontrado; o Spark seguirá sem ferramentas MCP",
            mcp.display()
        );
        return None;
    }
    let cfg = json!({"mcpServers":{"spark":{"command": mcp.to_string_lossy(), "args": []}}});
    let path = std::env::temp_dir().join("spark-mcp.json");
    match std::fs::write(&path, cfg.to_string()) {
        Ok(()) => Some(path),
        Err(e) => {
            log::warn!(
                "não foi possível escrever {}: {e}; seguindo sem MCP",
                path.display()
            );
            None
        }
    }
}

/// Descarta o worker se o processo já terminou.
fn keep_if_alive(w: Option<Worker>) -> Option<Worker> {
    let mut w = w?;
    match w.child.try_wait() {
        Ok(None) => Some(w),
        _ => None,
    }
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
        let new = EngineStatus {
            state,
            model: self.cfg.model.clone(),
            detail,
        };
        if c.status != new {
            c.status = new.clone();
            self.emit("spark://status", new);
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
        if let Some(mut old) = c.active.take() {
            old.kill();
        }
        c.active = keep_if_alive(c.spare.take());
        c.busy = false;
        c.used = false;
        c.last_activity = Instant::now();
        if c.active.is_some() {
            self.set_status(c, EngineState::Ready, None);
        } else {
            self.set_status(c, EngineState::Starting, None);
        }
    }

    /// Interrompe o turno em andamento SEM perder a conversa: manda `interrupt` ao claude (o processo e
    /// a sessão continuam) e silencia o turno (nenhum evento dele chega à interface nem à voz).
    /// Se o claude não encerrar o turno em `INTERRUPT_TIMEOUT`, cai no `promote` (descarta o processo).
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
            id
        };
        let Some(turn_id) = turn_id else { return };
        let me = self.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(INTERRUPT_TIMEOUT + Duration::from_millis(500)).await;
            {
                let mut c = me.lock();
                // Ainda interrompido e não encerrado: o claude não respondeu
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
            if !c.busy && !c.used && c.active.is_some() {
                return; // nada a descartar
            }
            self.promote(&mut c);
        }
        self.kick_warm();
    }

    /// Garante (em segundo plano) que principal e reserva existam.
    fn kick_warm(self: &Arc<Self>) {
        {
            let mut c = self.lock();
            if c.warming || c.closing {
                return;
            }
            if c.spec.is_none() {
                c.spec = build_spec(&self.cfg);
                if c.spec.is_none() {
                    return; // continua "unavailable"
                }
                self.set_status(&mut c, EngineState::Starting, None);
            }
            if c.active.is_some() && c.spare.is_some() {
                return;
            }
            c.warming = true;
        }
        let me = self.clone();
        tauri::async_runtime::spawn(async move { me.warm_loop().await });
    }

    async fn warm_loop(self: Arc<Self>) {
        loop {
            let spec = {
                let mut c = self.lock();
                let missing = c.active.is_none() || c.spare.is_none();
                match (&c.spec, missing, c.closing) {
                    (Some(s), true, false) => s.clone(),
                    _ => {
                        c.warming = false;
                        return;
                    }
                }
            };
            let id = self.next_worker.fetch_add(1, Ordering::Relaxed);
            let res = async {
                let mut w = process::spawn(&spec, id)?;
                w.warm_up().await?;
                Ok::<Worker, String>(w)
            }
            .await;
            let mut c = self.lock();
            match res {
                Ok(mut w) => {
                    if c.closing {
                        w.kill();
                        c.warming = false;
                        return;
                    }
                    if c.active.is_none() {
                        c.active = Some(w);
                        if !c.busy {
                            self.set_status(&mut c, EngineState::Ready, None);
                        }
                    } else if c.spare.is_none() {
                        c.spare = Some(w);
                    } else {
                        w.kill();
                    }
                }
                Err(e) => {
                    log::warn!("falha ao aquecer o claude: {e}");
                    c.warming = false;
                    if c.active.is_none() {
                        self.set_status(&mut c, EngineState::Error, Some(e));
                    }
                    return;
                }
            }
        }
    }

    /// Detecta quedas de processo enquanto o Spark está ocioso.
    async fn watchdog(self: Arc<Self>) {
        loop {
            tokio::time::sleep(WATCHDOG_INTERVAL).await;
            let need_kick = {
                let mut c = self.lock();
                if c.closing {
                    return;
                }
                if !c.busy {
                    c.spare = keep_if_alive(c.spare.take());
                    let active_dead = match c.active.as_mut() {
                        Some(w) => !matches!(w.child.try_wait(), Ok(None)),
                        None => false,
                    };
                    if active_dead {
                        log::warn!("processo principal do claude caiu; promovendo o reserva");
                        self.promote(&mut c);
                    }
                }
                c.active.is_none() || c.spare.is_none()
            };
            if need_kick {
                self.kick_warm();
            }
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
        let idle = Duration::from_secs(self.cfg.idle_reset_minutes.saturating_mul(60));
        let mut need_warm = false;
        let started = {
            let mut c = self.lock();
            if c.busy {
                return Err(MSG_BUSY.into());
            }
            let idle_expired =
                self.cfg.idle_reset_minutes > 0 && c.used && c.last_activity.elapsed() > idle;
            let dead = match c.active.as_mut() {
                Some(w) => !matches!(w.child.try_wait(), Ok(None)),
                None => false,
            };
            if (idle_expired && c.spare.is_some()) || dead {
                self.promote(&mut c);
                need_warm = true;
            }
            match c
                .active
                .as_mut()
                .and_then(|w| w.io.take().map(|io| (w.id, io)))
            {
                Some((_worker_id, io)) => {
                    let turn_id = self.next_turn.fetch_add(1, Ordering::Relaxed);
                    // O dono do turno (voz) se registra antes de qualquer evento poder sair.
                    if let Err(e) = on_turn(turn_id) {
                        if let Some(w) = c.active.as_mut() {
                            w.io = Some(io);
                        }
                        return Err(e);
                    }
                    c.busy = true;
                    let signals = c.turn.begin(turn_id);
                    self.set_status(&mut c, EngineState::Busy, None);
                    Ok((turn_id, io, signals))
                }
                None => {
                    need_warm = true;
                    Err(match c.status.state {
                        EngineState::Unavailable | EngineState::Error => c
                            .status
                            .detail
                            .clone()
                            .unwrap_or_else(|| "Spark indisponível".into()),
                        _ => "Spark está iniciando, tente de novo em instantes".into(),
                    })
                }
            }
        };
        if need_warm {
            self.kick_warm();
        }
        let (turn_id, io, signals) = started?;
        let me = self.clone();
        tauri::async_runtime::spawn(async move { me.run_turn(turn_id, io, signals, text).await });
        Ok(turn_id)
    }

    async fn run_turn(
        self: Arc<Self>,
        turn_id: u64,
        mut io: Io,
        signals: TurnSignals,
        text: String,
    ) {
        let started = Instant::now();
        let outcome = self.drive(turn_id, &mut io, &text, started, signals).await;

        let mut need_warm = false;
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
                match outcome {
                    Outcome::Fatal(msg) => {
                        log::warn!("turno {turn_id} interrompido e o claude falhou: {msg}");
                        self.promote(&mut c);
                        need_warm = true;
                    }
                    Outcome::Cancelled => {}
                    _ => self.finish_ok(&mut c, io),
                }
                if !c.busy && c.spare.is_none() {
                    need_warm = true;
                }
                drop(c);
                if need_warm {
                    self.kick_warm();
                }
                return;
            }
            match outcome {
                Outcome::Cancelled | Outcome::Interrupted => {}
                Outcome::Done(text, ms) => {
                    self.emit(
                        "spark://done",
                        json!({"turn_id": turn_id, "text": text, "duration_ms": ms}),
                    );
                    self.finish_ok(&mut c, io);
                }
                Outcome::SoftError(msg) => {
                    self.emit("spark://error", json!({"turn_id": turn_id, "message": msg}));
                    self.finish_ok(&mut c, io);
                }
                Outcome::Fatal(msg) => {
                    let extra = c
                        .active
                        .as_ref()
                        .map(|w| w.stderr_summary())
                        .unwrap_or_default();
                    let msg = if extra.is_empty() {
                        msg
                    } else {
                        format!("{msg}: {extra}")
                    };
                    log::warn!("turno {turn_id} falhou: {msg}");
                    self.emit("spark://error", json!({"turn_id": turn_id, "message": msg}));
                    self.promote(&mut c);
                    need_warm = true;
                }
            }
            if !c.busy && c.spare.is_none() {
                need_warm = true;
            }
        }
        if need_warm {
            self.kick_warm();
        }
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

    /// Envia a mensagem e repassa os eventos até o `result`. Escrita e leitura compartilham
    /// o MESMO prazo; o cancelamento interrompe ambas. Uma interrupção (voz) manda `interrupt`
    /// ao claude, descarta os eventos restantes e espera o `result` por `INTERRUPT_TIMEOUT`.
    async fn drive(
        &self,
        turn_id: u64,
        io: &mut Io,
        text: &str,
        started: Instant,
        signals: TurnSignals,
    ) -> Outcome {
        let TurnSignals {
            mut cancel,
            mut interrupt,
        } = signals;
        // Descarta resíduos do turno anterior (ex.: `init` tardio).
        while io.rx.try_recv().is_ok() {}
        log::debug!(
            "turno {turn_id}: enviando {} caracteres",
            text.chars().count()
        );
        let deadline =
            tokio::time::Instant::now() + Duration::from_secs(self.cfg.turn_timeout_secs.max(1));
        let work = async {
            // A escrita não é interrompível: abortar no meio corromperia a linha no stdin.
            // Uma interrupção pedida durante o envio é tratada logo depois dele.
            match tokio::time::timeout_at(deadline, io.send(&clock::with_clock(text))).await {
                Err(_) => return Outcome::Fatal("tempo esgotado ao enviar a mensagem".into()),
                Ok(Err(e)) => {
                    return Outcome::Fatal(format!("falha ao escrever no Claude CLI: {e}"));
                }
                Ok(Ok(())) => {}
            }
            let mut interrupt_deadline: Option<tokio::time::Instant> = None;
            loop {
                let limit = interrupt_deadline.map_or(deadline, |t| t.min(deadline));
                let wake = tokio::select! {
                    biased;
                    r = interrupt.changed(), if interrupt_deadline.is_none() => match r {
                        Ok(()) => Wake::Interrupt,
                        Err(_) => return Outcome::Cancelled,
                    },
                    r = tokio::time::timeout_at(limit, io.rx.recv()) => Wake::Event(r),
                };
                let ev = match wake {
                    Wake::Interrupt => {
                        if let Err(e) = io.interrupt(&format!("spark_int_{turn_id}")).await {
                            return Outcome::Fatal(format!(
                                "falha ao interromper o Claude CLI: {e}"
                            ));
                        }
                        interrupt_deadline = Some(tokio::time::Instant::now() + INTERRUPT_TIMEOUT);
                        continue;
                    }
                    Wake::Event(Err(_)) => {
                        return Outcome::Fatal(if interrupt_deadline.is_some() {
                            "o Claude CLI não encerrou o turno interrompido".into()
                        } else {
                            "tempo esgotado esperando a resposta".into()
                        });
                    }
                    Wake::Event(Ok(None)) => {
                        return Outcome::Fatal("o Claude CLI encerrou inesperadamente".into());
                    }
                    Wake::Event(Ok(Some(ev))) => ev,
                };
                if interrupt_deadline.is_some() {
                    // Interrompido: só interessa o `result` que encerra o turno.
                    if matches!(ev, Parsed::Result(_)) {
                        return Outcome::Interrupted;
                    }
                    continue;
                }
                match ev {
                    Parsed::Delta(t) => {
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
                    Parsed::ToolStart(name) => {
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
                    Parsed::Result(r) if r.ok => {
                        let ms = r
                            .duration_ms
                            .unwrap_or_else(|| started.elapsed().as_millis() as u64);
                        return Outcome::Done(r.text, ms);
                    }
                    Parsed::Result(r) => return Outcome::SoftError(r.text),
                    Parsed::Init | Parsed::Other => {}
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
    Event(Result<Option<Parsed>, tokio::time::error::Elapsed>),
}
