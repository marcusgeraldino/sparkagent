//! Integração da voz (`spark-voice`) com o motor e a interface.
//! Contrato: `docs/ARCHITECTURE.md`, seção "Fase 1: voz".
//!
//! Fluxo: "Spark" / segurar Ctrl+Espaço / botão → transcrição local → `engine::ask_text` →
//! os deltas desse turno são falados frase a frase.

use crate::island::{Appearance, Point};
use crate::settings::{self, Settings, SettingsPatch};
use serde::{Deserialize, Serialize};
use spark_voice::{DeviceInUse, ErrorSource, Synthesizer, Voice, VoiceConfig, VoiceEvent};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Listener, Manager, State};

/// Modelos da voz: os fixos mais a voz sintética escolhida.
fn model_ids(voice: &'static str) -> [&'static str; 4] {
    ["kws-en", "vad", "asr-pt", voice]
}

/// Ferramenta MCP que o modelo chama quando o usuário encerra a conversa por voz.
const END_TOOL: &str = "mcp__spark__encerrar_conversa";
const SCREEN_TOOL: &str = "mcp__spark__ver_tela";
/// Pausa entre o fim da fala e voltar a ouvir (o eco do alto-falante some; o KWS também espera ~300 ms).
const RESUME_DELAY: Duration = Duration::from_millis(350);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum VoiceState {
    Loading,
    Idle,
    Listening,
    Transcribing,
    Speaking,
    Off,
    Error,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct VoiceStatus {
    pub state: VoiceState,
    pub detail: Option<String>,
    /// Há sessão de voz em andamento, mesmo em `idle` (esperando o modelo ou na pausa antes de voltar a
    /// ouvir): a interface ainda oferece "parar".
    pub conversation: bool,
    /// Com `state: error`, o dispositivo que falhou (`"input"` ou `"output"`), vindo de quem emitiu o
    /// erro; `null` nos demais estados e erros. A interface só silencia `"output"` em repouso.
    pub error_source: Option<&'static str>,
}

/// Estado, detalhe e origem do erro a publicar.
type StatusChange = (VoiceState, Option<String>, Option<ErrorSource>);

/// O status a publicar, se algo mudou. `change`: estado e detalhe novos (`None` = só a conversa).
fn next_status(
    current: &VoiceStatus,
    change: Option<StatusChange>,
    conversation: bool,
) -> Option<VoiceStatus> {
    let (state, detail, error_source) = match change {
        Some((state, detail, source)) => (state, detail, source.map(ErrorSource::as_str)),
        None => (current.state, current.detail.clone(), current.error_source),
    };
    let new = VoiceStatus {
        state,
        detail,
        conversation,
        error_source,
    };
    (new != *current).then_some(new)
}

/// Status quando o download dos modelos falha: `error`, que a interface mostra (`off` só aparece na dica
/// do microfone).
fn download_failure(error: &str) -> (VoiceState, String) {
    (
        VoiceState::Error,
        format!("Voz indisponível: falha ao baixar os modelos ({error})"),
    )
}

/// Grava e troca as configurações, uma gravação por vez (`writing`). `settings` só fica travado para ler
/// e para trocar, nunca durante o disco: quem lê não espera. Devolve (antes, depois); se `save` falhar,
/// nada muda.
fn persist(
    writing: &Mutex<()>,
    settings: &Mutex<Settings>,
    save: impl FnOnce(&Settings) -> Result<(), String>,
    change: impl FnOnce(&Settings) -> Settings,
) -> Result<(Settings, Settings), String> {
    let _turn = lock(writing);
    let old = lock(settings).clone();
    let new = change(&old);
    save(&new)?;
    *lock(settings) = new.clone();
    Ok((old, new))
}

/// Etapa da confirmação por voz de uma ação.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConfirmStage {
    /// Esperando a frase em curso terminar.
    Waiting,
    /// Falando a pergunta.
    Title,
    /// Escutando a resposta (sem palavra de ativação).
    Listening,
}

/// Confirmação (id do `spark://confirm`) que está sendo conduzida por voz.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ConfirmVoice {
    id: u64,
    stage: ConfirmStage,
}

/// Máquina de estados da conversa por voz. É PURA (sem IO) e vive atrás de UM mutex
/// (`VoiceHub::conv`): validar e agir acontecem juntos, sob o mesmo lock.
///
/// Sessão = uma conversa por voz (do "Spark"/atalho/botão até o fim ou cancelamento). `session` muda
/// a cada início e a cada cancelamento, então um evento/agendamento de uma sessão antiga nunca age
/// na atual. Eventos do `spark-voice` emitidos ANTES do `Cancelled` correspondente pertencem à
/// sessão cancelada e são descartados (`pending_cancels > 0`).
#[derive(Debug, Default)]
struct Conv {
    session: u64,
    /// Conversa contínua em andamento: depois de cada resposta falada, volta a ouvir.
    conversation: bool,
    /// O modelo chamou `encerrar_conversa` neste turno: não volta a ouvir depois da resposta.
    end_requested: bool,
    /// Turno do motor cuja resposta deve ser falada (0 = nenhum).
    speak_turn: u64,
    /// Turno que já falou algo (texto ou o aviso de pesquisa).
    voiced_turn: u64,
    /// `cancel()` enviados ao `Voice` cujo `Cancelled` ainda não chegou.
    pending_cancels: u32,
    /// Invalida retomadas agendadas.
    resume_gen: u64,
    /// Confirmação de ação conduzida por voz (pergunta falada + uma escuta).
    confirm: Option<ConfirmVoice>,
}

impl Conv {
    /// Nova sessão (palavra de ativação, atalho ou botão).
    fn start(&mut self) -> u64 {
        self.session += 1;
        self.conversation = true;
        self.end_requested = false;
        self.speak_turn = 0;
        self.resume_gen += 1;
        self.confirm = None;
        self.session
    }

    /// Encerra a conversa contínua (a sessão segue válida para o que já está em curso).
    fn end(&mut self) {
        self.conversation = false;
        self.end_requested = false;
        self.resume_gen += 1;
    }

    /// Esc / `voice_cancel`. `voice_will_confirm`: há `Voice` que vai emitir `Cancelled`.
    fn cancel(&mut self, voice_will_confirm: bool) {
        self.end();
        self.session += 1;
        self.speak_turn = 0;
        self.confirm = None;
        if voice_will_confirm {
            self.pending_cancels += 1;
        }
    }

    /// Chegou um `Cancelled`. `true` se não sobrou sessão nem cancelamento pendente (publicar Idle).
    fn on_cancelled(&mut self) -> bool {
        self.pending_cancels = self.pending_cancels.saturating_sub(1);
        // Com um turno em andamento (`speak_turn`) o estado publicado também volta a Idle: é o caso
        // da escuta de confirmação abandonada (o usuário respondeu por clique/teclado).
        self.pending_cancels == 0 && (!self.conversation || self.speak_turn != 0)
    }

    /// Começa a conduzir a confirmação `id` por voz, se `turn_id` é o turno falado.
    fn confirm_begin(&mut self, id: u64, turn_id: u64) -> bool {
        if self.is_speak_turn(turn_id) && self.pending_cancels == 0 {
            self.confirm = Some(ConfirmVoice {
                id,
                stage: ConfirmStage::Waiting,
            });
            true
        } else {
            false
        }
    }

    /// A confirmação `id` ainda é a conduzida por voz?
    fn confirm_alive(&self, id: u64) -> bool {
        self.confirm.is_some_and(|c| c.id == id)
    }

    /// Avança a etapa; `false` se a confirmação não é mais a vigente (cancelada/resolvida).
    fn confirm_advance(&mut self, id: u64, stage: ConfirmStage) -> bool {
        match self.confirm.as_mut() {
            Some(c) if c.id == id => {
                c.stage = stage;
                true
            }
            _ => false,
        }
    }

    /// A confirmação terminou por outra via: devolve a etapa em que estava.
    fn confirm_end(&mut self, id: u64) -> Option<ConfirmStage> {
        match self.confirm {
            Some(c) if c.id == id => {
                self.confirm = None;
                Some(c.stage)
            }
            _ => None,
        }
    }

    /// Chegou uma transcrição/silêncio: se a confirmação está escutando, é a resposta dela.
    fn confirm_take_listening(&mut self) -> Option<u64> {
        match self.confirm {
            Some(c) if c.stage == ConfirmStage::Listening => {
                self.confirm = None;
                Some(c.id)
            }
            _ => None,
        }
    }

    /// Abandona a escuta de confirmação: o `Cancelled` correspondente ainda vai chegar.
    fn soft_cancel(&mut self) {
        self.pending_cancels += 1;
    }

    /// Eventos de sessão ainda não confirmados como cancelados: devem ser ignorados.
    fn stale(&self) -> bool {
        self.pending_cancels > 0
    }

    /// Sessão dona de um `Transcript` recém-chegado (None = descartar).
    fn accept_transcript(&self) -> Option<u64> {
        (self.pending_cancels == 0 && self.conversation).then_some(self.session)
    }

    /// Registra o turno do motor como o que deve ser falado, se a sessão ainda for a mesma.
    fn register_turn(&mut self, session: u64, turn_id: u64) -> bool {
        if session == self.session && self.pending_cancels == 0 && self.conversation {
            self.speak_turn = turn_id;
            true
        } else {
            false
        }
    }

    /// Encerra a conversa só se ainda for a sessão `session`.
    fn end_if_session(&mut self, session: u64) {
        if self.session == session {
            self.end();
        }
    }

    fn is_speak_turn(&self, turn_id: u64) -> bool {
        turn_id != 0 && turn_id == self.speak_turn
    }

    /// `done` do turno falado: devolve `true` uma única vez.
    fn finish_turn(&mut self, turn_id: u64) -> bool {
        if self.is_speak_turn(turn_id) {
            self.speak_turn = 0;
            true
        } else {
            false
        }
    }

    /// Erro do turno falado (ou erro geral do motor).
    fn error_turn(&mut self, turn_id: Option<u64>) -> bool {
        let cur = self.speak_turn;
        if cur != 0 && turn_id.is_none_or(|t| t == cur) {
            self.speak_turn = 0;
            self.end(); // não fica preso num ciclo de erros
            true
        } else {
            false
        }
    }

    /// Resposta e fala terminaram: agenda a retomada (devolve a geração a validar depois).
    fn plan_resume(&mut self) -> Option<u64> {
        if !self.conversation || self.speak_turn != 0 || self.pending_cancels > 0 {
            return None;
        }
        self.resume_gen += 1;
        Some(self.resume_gen)
    }

    fn resume_valid(&self, generation: u64) -> bool {
        self.resume_gen == generation
            && self.conversation
            && self.speak_turn == 0
            && self.pending_cancels == 0
    }
}

/// Estado gerenciado pelo Tauri.
pub struct VoiceHub {
    voice: Mutex<Option<Arc<Voice>>>,
    status: Mutex<VoiceStatus>,
    /// Mantém os `spark://voice` na ordem das mudanças (travado antes de `conv` e de `status`).
    publishing: Mutex<()>,
    /// Uma gravação do `settings.json` por vez.
    writing: Mutex<()>,
    /// Único dono do estado da conversa. Ordem de locks: motor → `conv` → `status`;
    /// nunca chamar o motor nem emitir eventos (que têm ouvintes aqui) com `conv` travado.
    conv: Mutex<Conv>,
    /// Configurações persistidas (`settings.json`); a fonte da verdade do que o usuário escolheu.
    settings: Mutex<Settings>,
    /// Dispositivos que o motor está usando agora (rótulos) e se caíram no padrão por falta do salvo.
    audio: Mutex<AudioInUse>,
    /// Há uma troca de voz (download e carga) em andamento.
    switching: AtomicBool,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct AudioInUse {
    output: String,
    input: String,
    output_fallback: bool,
    input_fallback: bool,
}

impl AudioInUse {
    /// Aviso para o status quando um dispositivo salvo não existe mais.
    fn notice(&self) -> Option<String> {
        match (self.output_fallback, self.input_fallback) {
            (true, true) => Some(
                "Saída e microfone salvos não foram encontrados; usando os padrões do Windows."
                    .into(),
            ),
            (true, false) => Some(
                "A saída de áudio salva não foi encontrada; usando o padrão do Windows.".into(),
            ),
            (false, true) => {
                Some("O microfone salvo não foi encontrado; usando o padrão do Windows.".into())
            }
            (false, false) => None,
        }
    }
}

#[derive(Deserialize)]
struct TurnText {
    turn_id: u64,
    #[serde(default)]
    text: String,
}

#[derive(Deserialize)]
struct TurnTool {
    turn_id: u64,
    name: String,
}

#[derive(Deserialize)]
struct TurnError {
    turn_id: Option<u64>,
}

#[derive(Clone, Serialize)]
struct ModelsProgress<'a> {
    id: &'a str,
    downloaded: u64,
    total: Option<u64>,
    done: bool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl VoiceHub {
    fn voice(&self) -> Option<Arc<Voice>> {
        lock(&self.voice).clone()
    }

    fn set_status(&self, app: &AppHandle, state: VoiceState, detail: Option<String>) {
        // Em repouso, o status carrega o aviso de dispositivo salvo ausente (se houver).
        let detail = detail.or_else(|| {
            (state == VoiceState::Idle)
                .then(|| lock(&self.audio).notice())
                .flatten()
        });
        self.publish(app, Some((state, detail, None)));
    }

    /// `error` com a origem informada pelo motor de voz.
    fn set_error(&self, app: &AppHandle, detail: String, source: Option<ErrorSource>) {
        self.publish(app, Some((VoiceState::Error, Some(detail), source)));
    }

    /// A conversa contínua pode ter começado ou acabado sem o estado mudar. Chamar sem `conv` travado.
    fn publish_conversation(&self, app: &AppHandle) {
        self.publish(app, None);
    }

    fn publish(&self, app: &AppHandle, change: Option<StatusChange>) {
        let _order = lock(&self.publishing);
        let conversation = lock(&self.conv).conversation;
        let new = {
            let mut cur = lock(&self.status);
            let Some(new) = next_status(&cur, change, conversation) else {
                return;
            };
            *cur = new.clone();
            new
        };
        crate::display::touch(false); // mudança de estado da voz = atividade
        let _ = app.emit("spark://voice", new);
    }

    fn state(&self) -> VoiceState {
        lock(&self.status).state
    }
}

fn hub(app: &AppHandle) -> Option<tauri::State<'_, VoiceHub>> {
    app.try_state::<VoiceHub>()
}

// ───────────────────────── setup ─────────────────────────

pub fn load_settings(app: &AppHandle) -> Settings {
    settings_path(app)
        .map(|p| settings::load(&p))
        .unwrap_or_default()
}

pub fn setup(app: &AppHandle, settings: Settings) {
    app.manage(VoiceHub {
        voice: Mutex::new(None),
        status: Mutex::new(VoiceStatus {
            state: VoiceState::Loading,
            detail: Some("Preparando voz…".into()),
            conversation: false,
            error_source: None,
        }),
        publishing: Mutex::new(()),
        writing: Mutex::new(()),
        conv: Mutex::new(Conv::default()),
        settings: Mutex::new(settings),
        audio: Mutex::new(AudioInUse::default()),
        switching: AtomicBool::new(false),
    });
    listen_engine(app);
    let app = app.clone();
    tauri::async_runtime::spawn(async move { init(app).await });
}

/// Texto do status durante o download: soma só os modelos que faltam.
fn download_message(missing: &[&spark_models::ModelSpec]) -> String {
    let mb: u32 = missing.iter().map(|s| s.size_hint_mb).sum();
    format!("Baixando modelos de voz (~{mb} MB)…")
}

fn models_dir(app: &AppHandle) -> Result<PathBuf, String> {
    app.path()
        .app_data_dir()
        .map(|d| d.join("models"))
        .map_err(|e| format!("Sem pasta de dados: {e}"))
}

/// Baixa o que faltar de `ids`, publicando o progresso em `spark://models`.
async fn download(app: &AppHandle, dir: &Path, ids: &[&str]) -> Result<(), String> {
    let progress_app = app.clone();
    let res = spark_models::ensure_all(dir, ids, move |p| {
        let _ = progress_app.emit(
            "spark://models",
            ModelsProgress {
                id: &p.id,
                downloaded: p.downloaded,
                total: p.total,
                done: false,
            },
        );
    })
    .await;
    let _ = app.emit(
        "spark://models",
        ModelsProgress {
            id: "",
            downloaded: 0,
            total: None,
            done: true,
        },
    );
    res.map_err(|e| e.to_string())
}

async fn init(app: AppHandle) {
    let Some(h) = hub(&app) else { return };
    let models_dir = match models_dir(&app) {
        Ok(d) => d,
        Err(e) => {
            h.set_status(&app, VoiceState::Off, Some(e));
            return;
        }
    };
    // Instância única: um lock que já existe é de um download interrompido.
    spark_models::clear_abandoned_locks(&models_dir);

    let voice_id = lock(&h.settings).voice_id();
    let ids = model_ids(voice_id);
    let missing: Vec<_> = ids
        .iter()
        .filter_map(|id| spark_models::spec(id))
        .filter(|s| !spark_models::is_ready(&models_dir, s))
        .collect();
    if !missing.is_empty() {
        h.set_status(&app, VoiceState::Loading, Some(download_message(&missing)));
        if let Err(e) = download(&app, &models_dir, &ids).await {
            log::warn!("falha ao baixar modelos de voz: {e}");
            let (state, detail) = download_failure(&e);
            h.set_status(&app, state, Some(detail));
            return;
        }
    }

    h.set_status(
        &app,
        VoiceState::Loading,
        Some("Carregando modelos de voz…".into()),
    );
    let (tx, rx) = std::sync::mpsc::channel();
    let mut cfg = VoiceConfig::new(models_dir);
    cfg.tts_model = voice_id.into();
    {
        let st = lock(&h.settings);
        cfg.output_device = st.output_device.clone();
        cfg.input_device = st.input_device.clone();
    }
    log::info!(
        "áudio: iniciando a voz (saída={}, entrada={})",
        cfg.output_device.as_deref().unwrap_or("padrão do Windows"),
        cfg.input_device.as_deref().unwrap_or("padrão do Windows")
    );
    let voice = match Voice::start(cfg, tx) {
        Ok(v) => Arc::new(v),
        Err(e) => {
            log::warn!("voz não iniciou: {e}");
            h.set_status(&app, VoiceState::Off, Some(e.to_string()));
            return;
        }
    };
    *lock(&h.voice) = Some(voice);

    // Os eventos do spark-voice chegam por um canal síncrono: uma thread dedicada os repassa.
    let ev_app = app.clone();
    let spawned = std::thread::Builder::new()
        .name("spark-voice-events".into())
        .spawn(move || {
            for ev in rx {
                on_voice_event(&ev_app, ev);
            }
        });
    if let Err(e) = spawned {
        h.set_status(
            &app,
            VoiceState::Off,
            Some(format!("Falha ao iniciar a voz: {e}")),
        );
    }
}

// ───────────────────────── eventos ─────────────────────────

/// Marca interna: o turno foi recusado porque a sessão de voz mudou (cancelada) — não é erro.
const SESSION_GONE: &str = "\u{0}sessão de voz encerrada";

fn on_voice_event(app: &AppHandle, ev: VoiceEvent) {
    let Some(h) = hub(app) else { return };
    // Tudo que veio antes do `Cancelled` pedido pertence à sessão cancelada.
    if lock(&h.conv).stale()
        && !matches!(
            ev,
            VoiceEvent::Cancelled
                | VoiceEvent::Ready
                | VoiceEvent::Error { .. }
                | VoiceEvent::Level(_)
                | VoiceEvent::OutputDevice(_)
                | VoiceEvent::InputDevice(_)
        )
    {
        return;
    }
    match ev {
        VoiceEvent::Ready => h.set_status(app, VoiceState::Idle, None),
        VoiceEvent::WakeWord => {
            // Interrompe o turno em andamento (`interrupt` no motor: a conversa é mantida) ANTES de
            // aceitar a nova fala; senão a próxima transcrição receberia "ainda respondendo".
            // O turno interrompido fica mudo no motor; a voz esquece o dono ANTES, para não falar
            // restos do buffer nem encerrar a conversa que vai recomeçar.
            lock(&h.conv).speak_turn = 0;
            crate::engine::cancel_turn(app);
            {
                let mut c = lock(&h.conv);
                c.start();
                if let Some(v) = h.voice() {
                    v.stop_speaking();
                }
            }
            crate::show_overlay(app, crate::island::Reason::Voice);
            h.set_status(app, VoiceState::Listening, None);
        }
        VoiceEvent::Listening => h.set_status(app, VoiceState::Listening, None),
        VoiceEvent::Level(level) => {
            #[derive(Clone, Serialize)]
            struct Level {
                level: f32,
            }
            let _ = app.emit("spark://voice-level", Level { level });
        }
        VoiceEvent::Transcribing => h.set_status(app, VoiceState::Transcribing, None),
        VoiceEvent::Transcript(text) => on_transcript(app, &h, text),
        // Silêncio depois de começar a ouvir: encerra a conversa contínua.
        VoiceEvent::NoSpeech => {
            // Silêncio na escuta de confirmação = negado; a conversa continua.
            let answering = lock(&h.conv).confirm_take_listening();
            if let Some(id) = answering {
                h.set_status(app, VoiceState::Idle, None);
                crate::confirm::answer_by_voice(app, id, "");
                return;
            }
            lock(&h.conv).end();
            h.set_status(app, VoiceState::Idle, None);
        }
        VoiceEvent::SpeakingStarted => h.set_status(app, VoiceState::Speaking, None),
        VoiceEvent::SpeakingFinished => {
            if h.state() == VoiceState::Speaking {
                h.set_status(app, VoiceState::Idle, None);
            }
            maybe_resume(app);
        }
        // O `Voice` confirmou o cancelamento: só agora o estado publicado volta a Idle.
        VoiceEvent::Cancelled => {
            let quiet = lock(&h.conv).on_cancelled();
            if quiet {
                h.set_status(app, VoiceState::Idle, None);
            }
        }
        VoiceEvent::OutputDevice(d) => on_audio_device(app, &h, d, false),
        VoiceEvent::InputDevice(d) => on_audio_device(app, &h, d, true),
        VoiceEvent::Error { message, source } => {
            log::warn!("voz: {message}");
            h.set_error(app, message, source);
        }
    }
}

/// Payload de `spark://audio-device`: rótulos dos dispositivos em uso ("" = ainda não aberto).
#[derive(Debug, Clone, Serialize)]
pub struct AudioDeviceEvent {
    output: String,
    input: String,
}

fn on_audio_device(app: &AppHandle, h: &VoiceHub, d: DeviceInUse, input: bool) {
    let (snapshot, changed) = {
        let mut a = lock(&h.audio);
        let before = a.clone();
        if input {
            a.input = d.label;
            a.input_fallback = d.fell_back;
        } else {
            a.output = d.label;
            a.output_fallback = d.fell_back;
        }
        (a.clone(), *a != before)
    };
    if !changed {
        return;
    }
    if !input
        && !snapshot.output.is_empty()
        && let Some(t) = crate::display::since_acquire()
    {
        log::info!(
            "áudio: saída '{}' disponível {} ms depois de acordar a tela",
            snapshot.output,
            t.as_millis()
        );
    }
    let _ = app.emit(
        "spark://audio-device",
        AudioDeviceEvent {
            output: snapshot.output,
            input: snapshot.input,
        },
    );
    // Reavalia o status em repouso para mostrar/limpar o aviso de dispositivo ausente.
    if h.state() == VoiceState::Idle {
        h.set_status(app, VoiceState::Idle, None);
    }
}

fn settings_path(app: &AppHandle) -> Option<std::path::PathBuf> {
    app.path()
        .app_data_dir()
        .ok()
        .map(|d| d.join("settings.json"))
}

fn on_transcript(app: &AppHandle, h: &VoiceHub, text: String) {
    // Escuta de confirmação: a transcrição é a resposta sim/não e NÃO vira pergunta ao motor.
    let answering = lock(&h.conv).confirm_take_listening();
    if let Some(id) = answering {
        h.set_status(app, VoiceState::Idle, None);
        // O KWS não roda durante a escuta: "Spark" aqui é a palavra de ativação = cancelar o turno
        // (negado `cancelado`), sem passar pelo matcher, e voltar a ouvir como no WakeWord.
        if crate::confirm::mentions_wake_word(&text) {
            lock(&h.conv).speak_turn = 0;
            crate::engine::cancel_turn(app);
            crate::confirm::deny_by_wake_word(app, id);
            listen_now(app);
            return;
        }
        crate::confirm::answer_by_voice(app, id, &text);
        return;
    }
    let session = lock(&h.conv).accept_transcript();
    let Some(session) = session else {
        h.set_status(app, VoiceState::Idle, None);
        return;
    };
    h.set_status(app, VoiceState::Idle, None);
    let text = text.trim().to_owned();
    if text.is_empty() {
        lock(&h.conv).end_if_session(session);
        h.publish_conversation(app);
        return;
    }
    // O motor chama o callback sob o lock dele, antes de executar o turno: o dono da fala é
    // registrado (e a sessão revalidada) sem janela para perder delta/tool/done.
    let res = crate::engine::ask_text(app, text.clone(), |turn_id| {
        if lock(&h.conv).register_turn(session, turn_id) {
            Ok(())
        } else {
            Err(SESSION_GONE.to_owned())
        }
    });
    match res {
        Ok(turn_id) => {
            #[derive(Clone, Serialize)]
            struct VoiceTurn {
                turn_id: u64,
                text: String,
            }
            let _ = app.emit("spark://voice-turn", VoiceTurn { turn_id, text });
        }
        Err(m) if m == SESSION_GONE => {} // cancelado no meio: descarta em silêncio
        Err(message) => {
            lock(&h.conv).end_if_session(session);
            h.publish_conversation(app);
            #[derive(Clone, Serialize)]
            struct Err {
                turn_id: Option<u64>,
                message: String,
            }
            let _ = app.emit(
                "spark://error",
                Err {
                    turn_id: None,
                    message,
                },
            );
        }
    }
}

/// Fala os deltas do turno que veio por voz. Cada ouvinte valida e age sob o mesmo lock.
fn listen_engine(app: &AppHandle) {
    let a = app.clone();
    app.listen("spark://delta", move |e| {
        let Some(h) = hub(&a) else { return };
        let Ok(p) = serde_json::from_str::<TurnText>(e.payload()) else {
            return;
        };
        let mut c = lock(&h.conv);
        if c.is_speak_turn(p.turn_id)
            && let Some(v) = h.voice()
        {
            c.voiced_turn = p.turn_id;
            v.speak(&p.text);
        }
    });
    // Pesquisa na web leva alguns segundos: avisa por voz, uma vez, se ainda não disse nada no turno.
    let a = app.clone();
    app.listen("spark://tool", move |e| {
        let Some(h) = hub(&a) else { return };
        let Ok(p) = serde_json::from_str::<TurnTool>(e.payload()) else {
            return;
        };
        let mut c = lock(&h.conv);
        if !c.is_speak_turn(p.turn_id) {
            return;
        }
        if p.name == END_TOOL {
            c.end_requested = true;
            return;
        }
        let notice = match p.name.as_str() {
            "WebSearch" | "WebFetch" => "Vou pesquisar. ",
            SCREEN_TOOL => "Vou olhar a tela. ",
            _ => return,
        };
        if c.voiced_turn != p.turn_id
            && let Some(v) = h.voice()
        {
            c.voiced_turn = p.turn_id;
            v.speak(notice);
        }
    });
    let a = app.clone();
    app.listen("spark://done", move |e| {
        let Some(h) = hub(&a) else { return };
        let Ok(p) = serde_json::from_str::<TurnText>(e.payload()) else {
            return;
        };
        let finished = {
            let mut c = lock(&h.conv);
            let f = c.finish_turn(p.turn_id);
            if f && let Some(v) = h.voice() {
                v.speak_end();
            }
            f
        };
        // Se a resposta já terminou de tocar (ou não tinha texto), nenhum SpeakingFinished virá.
        if finished {
            maybe_resume(&a);
        }
    });
    let a = app.clone();
    app.listen("spark://error", move |e| {
        let Some(h) = hub(&a) else { return };
        let Ok(p) = serde_json::from_str::<TurnError>(e.payload()) else {
            return;
        };
        // Erro do turno falado (ou erro geral do motor): fala o que já estava no buffer e encerra.
        {
            let mut c = lock(&h.conv);
            if c.error_turn(p.turn_id)
                && let Some(v) = h.voice()
            {
                v.speak_end();
            }
        }
        h.publish_conversation(&a);
    });
}

/// Conversa contínua: depois da resposta falada, volta a ouvir, a menos que o modelo tenha chamado
/// `encerrar_conversa`. Chamado ao fim do turno e ao fim da fala; só age quando os dois acabaram.
fn maybe_resume(app: &AppHandle) {
    let Some(h) = hub(app) else { return };
    let Some(generation) = lock(&h.conv).plan_resume() else {
        return;
    };
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(RESUME_DELAY).await;
        let Some(h) = hub(&app) else { return };
        let Some(v) = h.voice() else { return };
        // Validar e agir sob o mesmo lock: um cancelamento não entra entre a checagem e o `listen`.
        let mut c = lock(&h.conv);
        if !c.resume_valid(generation)
            || matches!(h.state(), VoiceState::Listening | VoiceState::Transcribing)
        {
            return;
        }
        if v.is_speaking() {
            return; // o SpeakingFinished chama de novo
        }
        if c.end_requested {
            c.end();
            drop(c);
            h.publish_conversation(&app);
            return;
        }
        v.listen();
    });
}

// ───────────────────────── API para lib.rs e comandos ─────────────────────────

// ───────────────────────── confirmação de ações por voz ─────────────────────────

/// Intervalo de checagem enquanto espera a fala terminar.
const CONFIRM_POLL: Duration = Duration::from_millis(60);

/// Se o turno `turn_id` é de voz, conduz a confirmação `id`: termina a frase em curso, fala o
/// `titulo` e escuta UMA resposta (a transcrição vai para [`crate::confirm::answer_by_voice`]).
pub fn start_confirm(app: &AppHandle, id: u64, turn_id: u64, titulo: &str) {
    let Some(h) = hub(app) else { return };
    if h.voice().is_none() || !lock(&h.conv).confirm_begin(id, turn_id) {
        return;
    }
    let app = app.clone();
    let titulo = titulo.to_owned();
    tauri::async_runtime::spawn(async move { run_confirm(app, id, titulo).await });
}

/// Espera a fala acabar. `false` se a confirmação deixou de existir no meio.
async fn wait_quiet(h: &VoiceHub, v: &Voice, id: u64) -> bool {
    loop {
        if !lock(&h.conv).confirm_alive(id) {
            return false;
        }
        if !v.is_speaking() {
            return true;
        }
        tokio::time::sleep(CONFIRM_POLL).await;
    }
}

async fn run_confirm(app: AppHandle, id: u64, titulo: String) {
    let Some(h) = hub(&app) else { return };
    let Some(v) = h.voice() else { return };
    v.speak_end(); // fecha a frase que o modelo estava dizendo (se houver)
    if !wait_quiet(&h, &v, id).await {
        return;
    }
    {
        let mut c = lock(&h.conv);
        if !c.confirm_advance(id, ConfirmStage::Title) {
            return;
        }
        v.speak(&format!("{titulo} "));
        v.speak_end();
    }
    if !wait_quiet(&h, &v, id).await {
        return;
    }
    let mut c = lock(&h.conv);
    if c.confirm_advance(id, ConfirmStage::Listening) {
        v.listen();
    }
}

/// A confirmação `id` terminou (clique, teclado, tempo, cancelamento): a voz para de falar/escutar por ela.
pub fn confirm_ended(app: &AppHandle, id: u64) {
    let Some(h) = hub(app) else { return };
    let mut c = lock(&h.conv);
    match c.confirm_end(id) {
        Some(ConfirmStage::Title) => {
            if let Some(v) = h.voice() {
                v.stop_speaking();
            }
        }
        Some(ConfirmStage::Listening) => {
            if let Some(v) = h.voice() {
                c.soft_cancel();
                v.cancel();
            }
        }
        _ => {}
    }
}

/// Começa a ouvir agora (segurar o atalho ou botão). Devolve a sessão iniciada
/// (`None` se não há voz carregada).
pub fn listen_now(app: &AppHandle) -> Option<u64> {
    let h = hub(app)?;
    let v = h.voice()?;
    let session = {
        let mut c = lock(&h.conv);
        let session = c.start();
        v.listen();
        session
    };
    h.publish_conversation(app);
    crate::display::touch(true);
    Some(session)
}

/// Começa a carregar o modelo de transcrição em segundo plano (ilha chamada / atalho pressionado).
pub fn preload(app: &AppHandle) {
    if let Some(v) = hub(app).and_then(|h| h.voice()) {
        v.preload();
    }
}

/// Soltou o atalho: encerra a captura e transcreve.
pub fn finish_listening(app: &AppHandle) {
    if let Some(v) = hub(app).and_then(|h| h.voice()) {
        v.finish_listening();
    }
}

/// A opção "acordar o monitor" está ligada?
pub fn wake_display_enabled(app: &AppHandle) -> bool {
    hub(app).is_none_or(|h| lock(&h.settings).wake_display)
}

/// A opção "visão da tela" está ligada?
pub fn screen_vision_enabled(app: &AppHandle) -> bool {
    hub(app).is_some_and(|h| lock(&h.settings).screen_vision)
}

/// A opção "memória" está ligada?
pub fn memory_enabled(app: &AppHandle) -> bool {
    hub(app).is_some_and(|h| lock(&h.settings).memory)
}

/// A opção "histórico das conversas" está ligada?
pub fn history_enabled(app: &AppHandle) -> bool {
    hub(app).is_some_and(|h| lock(&h.settings).history)
}

/// Opções de atualização: (verificar sozinho, instalar sem perguntar).
pub fn update_options(app: &AppHandle) -> (bool, bool) {
    hub(app).map_or((true, false), |h| {
        let s = lock(&h.settings);
        (s.auto_update_check, s.auto_update_install)
    })
}

/// Muda um pedaço do `settings.json` (atômico): o resto fica como está.
fn change_settings(app: &AppHandle, f: impl FnOnce(&mut Settings)) -> Result<(), String> {
    let h = hub(app).ok_or("O Spark ainda está iniciando.")?;
    let path = settings_path(app).ok_or("Sem pasta de dados para salvar as configurações.")?;
    persist(
        &h.writing,
        &h.settings,
        |s| settings::save(&path, s),
        |current| {
            let mut new = current.clone();
            f(&mut new);
            new
        },
    )
    .map(|_| ())
}

pub fn save_engine(app: &AppHandle, engine: settings::EngineSettings) -> Result<(), String> {
    change_settings(app, |s| s.engine = engine)
}

/// Grava as opções de atualização, sem mexer no resto.
pub fn save_update_options(app: &AppHandle, check: bool, install: bool) -> Result<(), String> {
    change_settings(app, |s| {
        s.auto_update_check = check;
        s.auto_update_install = install;
    })
}

/// Aparência da ilha e posição do mascote.
pub fn island_settings(app: &AppHandle) -> (Appearance, Option<Point>) {
    hub(app).map_or_else(Default::default, |h| {
        let s = lock(&h.settings);
        (s.appearance, s.mascot_position)
    })
}

/// O atalho global salvo (`null` = o padrão).
pub fn saved_hotkey(app: &AppHandle) -> Option<String> {
    hub(app).and_then(|h| lock(&h.settings).hotkey.clone())
}

pub fn save_hotkey(app: &AppHandle, hotkey: Option<String>) -> Result<(), String> {
    change_settings(app, |s| s.hotkey = hotkey)
}

pub fn save_appearance(app: &AppHandle, appearance: Appearance) -> Result<(), String> {
    change_settings(app, |s| s.appearance = appearance)
}

pub fn save_mascot_position(app: &AppHandle, position: Point) -> Result<(), String> {
    change_settings(app, |s| s.mascot_position = Some(position))
}

/// Há uma interação por voz em curso (ouvindo, transcrevendo, falando ou conversa contínua)?
/// Se o estado da conversa está momentaneamente travado por outra thread, assume que sim (conservador).
pub fn interaction_active(app: &AppHandle) -> bool {
    let Some(h) = hub(app) else { return false };
    if matches!(
        h.state(),
        VoiceState::Listening | VoiceState::Transcribing | VoiceState::Speaking
    ) {
        return true;
    }
    match h.conv.try_lock() {
        Ok(c) => c.conversation,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner().conversation,
        Err(std::sync::TryLockError::WouldBlock) => true,
    }
}

/// Há motor de voz carregado e utilizável?
pub fn available(app: &AppHandle) -> bool {
    hub(app).is_some_and(|h| {
        h.voice().is_some() && !matches!(h.state(), VoiceState::Loading | VoiceState::Off)
    })
}

pub fn shutdown(app: &AppHandle) {
    if let Some(h) = hub(app) {
        lock(&h.conv).cancel(false);
        // Soltar o `Voice` encerra as threads e fecha os dispositivos.
        lock(&h.voice).take();
    }
}

/// Encerra a sessão de voz inteira (conversa contínua inclusive): para a captura, a transcrição e a
/// fala. O estado publicado só volta a Idle quando o `Voice` confirma com `Cancelled`.
pub fn cancel(app: &AppHandle) {
    let Some(h) = hub(app) else { return };
    let voice = h.voice();
    {
        let mut c = lock(&h.conv);
        c.cancel(voice.is_some());
        if let Some(v) = voice {
            v.cancel();
            v.stop_speaking();
        }
    }
    h.publish_conversation(app);
}

#[tauri::command]
pub fn voice_listen(app: AppHandle) -> Result<(), String> {
    if !available(&app) {
        return Err(hub(&app)
            .and_then(|h| lock(&h.status).detail.clone())
            .unwrap_or_else(|| "Voz indisponível".into()));
    }
    // Um atalho segurado deixa de valer: o botão assume a captura.
    crate::hotkey_invalidate();
    listen_now(&app);
    Ok(())
}

#[tauri::command]
pub fn voice_cancel(app: AppHandle) {
    crate::hotkey_invalidate(); // Esc também invalida um "segurar para falar" em andamento
    cancel(&app);
}

#[tauri::command]
pub fn voice_status(state: State<'_, VoiceHub>) -> VoiceStatus {
    lock(&state.status).clone()
}

// ───────────────────────── dispositivos de áudio ─────────────────────────

#[derive(Debug, Clone, Serialize)]
pub struct Dev {
    id: String,
    label: String,
    is_default: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct AudioDevices {
    outputs: Vec<Dev>,
    inputs: Vec<Dev>,
}

fn dev(d: spark_voice::AudioDevice) -> Dev {
    Dev {
        id: d.id,
        label: d.label,
        is_default: d.is_default,
    }
}

/// A enumeração fala com o WASAPI (COM): nunca na thread principal.
#[tauri::command]
pub async fn audio_devices() -> Result<AudioDevices, String> {
    let d = tauri::async_runtime::spawn_blocking(spark_voice::audio_devices)
        .await
        .map_err(|e| format!("falha ao listar os dispositivos: {e}"))?;
    Ok(AudioDevices {
        outputs: d.outputs.into_iter().map(dev).collect(),
        inputs: d.inputs.into_iter().map(dev).collect(),
    })
}

/// `async`: fora da thread principal. Não espera gravação em andamento (ver `persist`).
#[tauri::command]
pub async fn get_settings(state: State<'_, VoiceHub>) -> Result<Settings, String> {
    Ok(lock(&state.settings).clone())
}

/// Rótulos dos dispositivos em uso agora (também chegam por `spark://audio-device`).
#[tauri::command]
pub fn audio_in_use(state: State<'_, VoiceHub>) -> AudioDeviceEvent {
    let a = lock(&state.audio);
    AudioDeviceEvent {
        output: a.output.clone(),
        input: a.input.clone(),
    }
}

/// Valida os ids, grava (atômico) e aplica na hora. Aceita o objeto parcial: campo ausente fica como
/// está. Com a voz ainda carregando, vale na partida dela.
#[tauri::command]
pub async fn set_settings(
    app: AppHandle,
    state: State<'_, VoiceHub>,
    settings: SettingsPatch,
) -> Result<(), String> {
    let patch = settings.normalized();
    let check = patch.clone();
    tauri::async_runtime::spawn_blocking(move || {
        if let Some(Some(id)) = &check.output_device
            && !spark_voice::device_exists(false, id)
        {
            return Err(format!(
                "A saída de áudio escolhida não existe mais ({id}). Atualize a lista de dispositivos."
            ));
        }
        if let Some(Some(id)) = &check.input_device
            && !spark_voice::device_exists(true, id)
        {
            return Err(format!(
                "O microfone escolhido não existe mais ({id}). Atualize a lista de dispositivos."
            ));
        }
        Ok(())
    })
    .await
    .map_err(|e| format!("falha ao validar os dispositivos: {e}"))??;

    let path = settings_path(&app).ok_or("Sem pasta de dados para salvar as configurações.")?;
    let saver = app.clone();
    // A mescla parte do que estiver gravado na hora, depois da validação acima.
    let (old, new) = tauri::async_runtime::spawn_blocking(move || {
        let h = hub(&saver).ok_or("O Spark ainda está iniciando.")?;
        persist(
            &h.writing,
            &h.settings,
            |s| settings::save(&path, s),
            |current| patch.apply(current),
        )
    })
    .await
    .map_err(|e| format!("falha ao salvar as configurações: {e}"))??;
    log::info!(
        "áudio: configurações salvas (saída={}, entrada={})",
        new.output_device.as_deref().unwrap_or("padrão do Windows"),
        new.input_device.as_deref().unwrap_or("padrão do Windows")
    );
    crate::display::touch(false); // a opção de acordar o monitor pode ter mudado
    if old.screen_vision != new.screen_vision {
        crate::vision::apply(&app, new.screen_vision);
    }
    if let Some(v) = state.voice() {
        if old.output_device != new.output_device {
            v.set_output_device(new.output_device.clone());
        }
        if old.input_device != new.input_device {
            v.set_input_device(new.input_device.clone());
        }
    }
    Ok(())
}

// ───────────────────────── voz do Spark ─────────────────────────

#[derive(Debug, Clone, Serialize)]
pub struct VoiceOption {
    id: &'static str,
    name: &'static str,
    description: &'static str,
    /// Tamanho do download.
    size_mb: u32,
    installed: bool,
    current: bool,
}

/// Vozes disponíveis, com o que já foi baixado e qual está em uso.
#[tauri::command]
pub async fn voice_options(
    app: AppHandle,
    state: State<'_, VoiceHub>,
) -> Result<Vec<VoiceOption>, String> {
    let dir = models_dir(&app)?;
    let current = lock(&state.settings).voice_id();
    Ok(spark_models::VOICES
        .iter()
        .filter_map(|v| {
            let spec = spark_models::spec(v.id)?;
            Some(VoiceOption {
                id: v.id,
                name: v.name,
                description: v.description,
                size_mb: spec.size_hint_mb,
                installed: spark_models::is_ready(&dir, spec),
                current: v.id == current,
            })
        })
        .collect())
}

/// Marca a troca de voz em andamento; desmarca ao sair de escopo, inclusive em erro.
struct Switching<'a>(&'a AtomicBool);

impl<'a> Switching<'a> {
    fn begin(flag: &'a AtomicBool) -> Option<Self> {
        // `then`, não `then_some`: um guarda criado à toa desmarcaria a troca em andamento.
        (!flag.swap(true, Ordering::SeqCst)).then(|| Self(flag))
    }
}

impl Drop for Switching<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// Troca a voz do Spark: baixa se faltar, carrega, grava e aplica, sem reiniciar. Só grava depois de a
/// voz carregar; qualquer falha deixa a anterior valendo. Sem conversa em curso, diz uma frase na nova.
#[tauri::command]
pub async fn set_voice(
    app: AppHandle,
    state: State<'_, VoiceHub>,
    id: String,
) -> Result<(), String> {
    let voice = spark_models::voice(&id).ok_or("Essa voz não existe.")?;
    let _switching =
        Switching::begin(&state.switching).ok_or("Já há uma troca de voz em andamento.")?;
    // A partida lê a voz uma vez e pode estar baixando modelos.
    if state.state() == VoiceState::Loading {
        return Err("A voz ainda está sendo preparada; tente de novo em instantes.".into());
    }
    let dir = models_dir(&app)?;
    download(&app, &dir, &[voice.id])
        .await
        .map_err(|e| format!("Não foi possível baixar a voz: {e}"))?;

    let engine = state.voice();
    let loaded = if engine.is_some() {
        let synth =
            tauri::async_runtime::spawn_blocking(move || Synthesizer::load_voice(&dir, voice.id))
                .await
                .map_err(|e| format!("falha ao carregar a voz: {e}"))?
                .map_err(|e| e.to_string())?;
        Some(synth)
    } else {
        None // o motor não iniciou: vale na próxima partida
    };

    let saver = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        change_settings(&saver, |s| s.voice = Some(voice.id.into()))
    })
    .await
    .map_err(|e| format!("falha ao salvar as configurações: {e}"))??;
    log::info!("voz: trocada para {}", voice.id);

    if let (Some(v), Some(synth)) = (engine, loaded) {
        v.set_voice(synth);
        if available(&app) && !interaction_active(&app) {
            v.speak("Oi! Agora eu falo assim. ");
            v.speak_end();
        }
    }
    Ok(())
}

/// Fala uma frase curta no dispositivo de saída atual.
#[tauri::command]
pub fn test_output(app: AppHandle) -> Result<(), String> {
    let Some(h) = hub(&app) else {
        return Err("A voz ainda não foi preparada.".into());
    };
    let Some(v) = h.voice().filter(|_| available(&app)) else {
        return Err(lock(&h.status)
            .detail
            .clone()
            .unwrap_or_else(|| "A voz ainda está carregando; tente de novo em instantes.".into()));
    };
    v.stop_speaking();
    v.speak("Teste de som do Spark. ");
    v.speak_end();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_notice_reflects_fallbacks() {
        let mut a = AudioInUse::default();
        assert_eq!(a.notice(), None);
        a.output_fallback = true;
        assert!(a.notice().unwrap().contains("saída"));
        a.input_fallback = true;
        assert!(a.notice().unwrap().contains("Saída e microfone"));
        a.output_fallback = false;
        assert!(a.notice().unwrap().contains("microfone"));
    }

    #[test]
    fn only_one_voice_switch_at_a_time() {
        let flag = AtomicBool::new(false);
        let first = Switching::begin(&flag);
        assert!(first.is_some());
        assert!(Switching::begin(&flag).is_none());
        // A tentativa recusada não libera a que está em andamento.
        assert!(Switching::begin(&flag).is_none());
        drop(first);
        assert!(Switching::begin(&flag).is_some());
    }

    #[test]
    fn download_message_sums_only_missing_models() {
        let kws = spark_models::spec("kws-en").unwrap();
        assert_eq!(
            download_message(&[kws]),
            "Baixando modelos de voz (~31 MB)…"
        );

        let all: Vec<_> = model_ids(spark_models::DEFAULT_VOICE)
            .iter()
            .map(|id| spark_models::spec(id).unwrap())
            .collect();
        let total: u32 = all.iter().map(|s| s.size_hint_mb).sum();
        assert_eq!(
            download_message(&all),
            format!("Baixando modelos de voz (~{total} MB)…")
        );
    }

    #[test]
    fn status_is_published_when_only_the_conversation_changes() {
        let idle = VoiceStatus {
            state: VoiceState::Idle,
            detail: Some("aviso".into()),
            conversation: false,
            error_source: None,
        };
        assert_eq!(next_status(&idle, None, false), None);
        let talking = next_status(&idle, None, true).unwrap();
        assert!(talking.conversation);
        assert_eq!((talking.state, &talking.detail), (idle.state, &idle.detail));
        let change = Some((VoiceState::Listening, None, None));
        let listening = next_status(&talking, change.clone(), true).unwrap();
        assert!(listening.conversation && listening.state == VoiceState::Listening);
        assert_eq!(next_status(&listening, change, true), None);
    }

    #[test]
    fn the_error_source_is_published_with_the_error_and_leaves_with_it() {
        let idle = VoiceStatus {
            state: VoiceState::Idle,
            detail: None,
            conversation: false,
            error_source: None,
        };
        let failed = |source| Some((VoiceState::Error, Some("falhou".to_string()), source));
        let mic = next_status(&idle, failed(Some(ErrorSource::Input)), false).unwrap();
        assert_eq!(mic.error_source, Some("input"));
        // a conversa mudando não perde a origem
        let talking = next_status(&mic, None, true).unwrap();
        assert_eq!(talking.error_source, Some("input"));
        // mesmo texto, outra origem: publica
        let out = next_status(&mic, failed(Some(ErrorSource::Output)), false).unwrap();
        assert_eq!(out.error_source, Some("output"));
        // erro que não é de dispositivo e saída do erro: null
        let other = next_status(&out, failed(None), false).unwrap();
        assert_eq!(other.error_source, None);
        let back = next_status(&mic, Some((VoiceState::Idle, None, None)), false).unwrap();
        assert_eq!(back.error_source, None);
        // o campo vai sempre no payload, como `null` quando não há origem
        let json = |s: &VoiceStatus| serde_json::to_value(s).unwrap();
        assert_eq!(json(&mic)["error_source"], "input");
        assert!(
            json(&back)
                .as_object()
                .unwrap()
                .contains_key("error_source")
        );
        assert!(json(&back)["error_source"].is_null());
    }

    #[test]
    fn a_failed_download_is_an_error_with_the_cause() {
        let (state, detail) = download_failure("sem rede");
        assert_eq!(state, VoiceState::Error);
        assert!(detail.contains("sem rede"), "{detail}");
    }

    #[test]
    fn reading_settings_never_waits_for_the_disk() {
        let writing = Mutex::new(());
        let settings = Mutex::new(Settings::default());
        let off = |s: &Settings| Settings {
            wake_display: false,
            ..s.clone()
        };
        let (old, new) = persist(
            &writing,
            &settings,
            |_| {
                // No meio da gravação: a leitura passa e ainda vê o valor gravado.
                assert!(settings.try_lock().expect("livre").wake_display);
                assert!(writing.try_lock().is_err(), "uma gravação por vez");
                Ok(())
            },
            off,
        )
        .unwrap();
        assert!(old.wake_display && !new.wake_display);
        assert!(!lock(&settings).wake_display);

        let failed = persist(
            &writing,
            &settings,
            |_| Err("disco cheio".into()),
            |_| Settings::default(),
        );
        assert!(failed.is_err());
        assert!(!lock(&settings).wake_display, "falhou: nada muda");
    }

    fn started() -> (Conv, u64) {
        let mut c = Conv::default();
        let s = c.start();
        (c, s)
    }

    #[test]
    fn transcript_after_cancel_is_dropped() {
        let (mut c, s) = started();
        assert_eq!(c.accept_transcript(), Some(s));
        c.cancel(true);
        assert!(c.stale());
        assert_eq!(
            c.accept_transcript(),
            None,
            "Transcript enfileirado antes do Cancelled"
        );
        assert!(
            !c.register_turn(s, 5),
            "sessão cancelada não registra turno"
        );
        assert!(
            c.on_cancelled(),
            "confirmado e sem nova sessão: publicar Idle"
        );
        assert!(!c.stale());
    }

    #[test]
    fn register_turn_checks_session() {
        let (mut c, s1) = started();
        let s2 = c.start();
        assert!(!c.register_turn(s1, 1));
        assert!(c.register_turn(s2, 2));
        assert!(c.is_speak_turn(2));
    }

    #[test]
    fn cancel_then_new_session_keeps_conversation_state() {
        let (mut c, _) = started();
        c.cancel(true);
        let s2 = c.start(); // listen logo após o cancel
        assert!(!c.on_cancelled(), "há sessão nova: não publicar Idle");
        assert_eq!(c.accept_transcript(), Some(s2));
    }

    #[test]
    fn cancel_without_voice_has_no_pending() {
        let (mut c, _) = started();
        c.cancel(false);
        assert!(!c.stale());
        assert!(c.speak_turn == 0 && !c.conversation);
    }

    #[test]
    fn resume_is_invalidated_by_cancel_and_restart() {
        let (mut c, _) = started();
        let g = c.plan_resume().expect("conversa ativa");
        assert!(c.resume_valid(g));
        c.cancel(true);
        assert!(!c.resume_valid(g));
        assert_eq!(c.plan_resume(), None);

        let (mut c, _) = started();
        let g = c.plan_resume().unwrap();
        c.start();
        assert!(!c.resume_valid(g));
    }

    #[test]
    fn resume_waits_for_turn_to_finish() {
        let (mut c, s) = started();
        assert!(c.register_turn(s, 9));
        assert_eq!(c.plan_resume(), None, "turno ainda falando");
        assert!(c.finish_turn(9));
        assert!(!c.finish_turn(9), "done só vale uma vez");
        assert!(c.plan_resume().is_some());
    }

    #[test]
    fn error_turn_ends_conversation() {
        let (mut c, s) = started();
        c.register_turn(s, 3);
        assert!(!c.error_turn(Some(4)), "erro de outro turno");
        assert!(c.error_turn(Some(3)));
        assert!(!c.conversation);
        let (mut c, s) = started();
        c.register_turn(s, 3);
        assert!(c.error_turn(None), "erro geral do motor");
    }

    #[test]
    fn done_of_interrupted_turn_is_ignored_by_voice() {
        let (mut c, s) = started();
        assert!(c.register_turn(s, 5));
        // WakeWord: esquece o dono ANTES de o motor interromper e emitir o `done` do turno 5.
        c.speak_turn = 0;
        let s2 = c.start();
        assert!(
            !c.finish_turn(5),
            "o done terminal do turno interrompido não é falado"
        );
        assert!(c.register_turn(s2, 6));
        assert!(!c.finish_turn(5), "e não afeta o turno novo");
        assert!(c.finish_turn(6));
    }

    #[test]
    fn confirm_only_for_voice_turn() {
        let (mut c, s) = started();
        assert!(!c.confirm_begin(1, 7), "turno que não é de voz");
        c.register_turn(s, 7);
        assert!(c.confirm_begin(1, 7));
        assert!(c.confirm_alive(1));
        assert!(c.confirm_advance(1, ConfirmStage::Title));
        assert!(!c.confirm_advance(2, ConfirmStage::Title), "id errado");
        assert_eq!(c.confirm_take_listening(), None, "ainda falando a pergunta");
        assert!(c.confirm_advance(1, ConfirmStage::Listening));
        assert_eq!(c.confirm_take_listening(), Some(1));
        assert_eq!(c.confirm_take_listening(), None, "uma única escuta");
        assert!(!c.confirm_alive(1));
    }

    #[test]
    fn confirm_ended_reports_stage_once() {
        let (mut c, s) = started();
        c.register_turn(s, 7);
        c.confirm_begin(5, 7);
        c.confirm_advance(5, ConfirmStage::Listening);
        assert_eq!(c.confirm_end(4), None);
        assert_eq!(c.confirm_end(5), Some(ConfirmStage::Listening));
        assert_eq!(c.confirm_end(5), None);
    }

    #[test]
    fn confirm_dropped_by_new_session_or_cancel() {
        let (mut c, s) = started();
        c.register_turn(s, 7);
        c.confirm_begin(1, 7);
        c.start(); // wake word / atalho: nova sessão
        assert!(!c.confirm_alive(1));
        let s = c.session;
        c.register_turn(s, 8);
        c.confirm_begin(2, 8);
        c.cancel(true);
        assert!(!c.confirm_alive(2));
        assert!(
            !c.confirm_begin(3, 8),
            "sessão cancelada não confirma por voz"
        );
    }

    #[test]
    fn soft_cancel_returns_to_idle_during_turn() {
        let (mut c, s) = started();
        c.register_turn(s, 7);
        c.soft_cancel();
        assert!(c.stale(), "transcrição da escuta abandonada é descartada");
        assert!(
            c.on_cancelled(),
            "turno em andamento e nada ouvindo: publicar Idle"
        );
        assert!(c.conversation, "a conversa continua");
    }

    #[test]
    fn end_if_session_ignores_newer_session() {
        let (mut c, s1) = started();
        c.start();
        c.end_if_session(s1);
        assert!(
            c.conversation,
            "a sessão nova não pode ser encerrada pela antiga"
        );
    }
}
