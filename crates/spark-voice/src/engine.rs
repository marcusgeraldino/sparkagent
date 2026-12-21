//! Threads do motor: worker (microfone → KWS → VAD → ASR) e sintetizador/reprodução (TTS → saída).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sherpa_onnx::LinearResampler;

use crate::audio::{self, Open};
use crate::models::{self, Synthesizer, Transcriber};
use crate::ring::Ring;
use crate::{VoiceConfig, VoiceError, VoiceEvent};

/// Limiar de KWS padrão (calibrado com o modelo gigaspeech 3.3M; veja README/relatório).
pub const DEFAULT_KWS_THRESHOLD: f32 = 0.25;
/// Reforço (boost) padrão por token da palavra-chave.
const KWS_BOOST: f32 = 1.5;
const SAMPLE_RATE: usize = 16_000;
/// Depois do fim da fala do TTS, a ativação por voz continua suspensa por este tempo.
const WAKE_RESUME_DELAY: Duration = Duration::from_millis(300);
/// Áudio logo antes da detecção que entra na captura (a palavra-chave só é detectada depois de dita).
const PREROLL_SAMPLES: usize = SAMPLE_RATE / 5;
const REOPEN_EVERY: Duration = Duration::from_secs(3);
const STALL_AFTER: Duration = Duration::from_secs(3);
const MAX_QUEUED_CHUNKS: usize = 200;
/// Tamanho da fatia (amostras a 16 kHz) com que o VAD é alimentado e consultado.
const VAD_SLICE: usize = 512;

pub enum Msg {
    Listen,
    Finish,
    Cancel,
    SetWake(bool),
    SetIdleLevel(bool),
    Audio(Vec<f32>),
    /// Áudio 16 kHz injetado (testes/simulação): passa a ignorar o microfone.
    Inject(Vec<f32>),
    Transcribed(u64, String),
    /// Resultado da carga sob demanda do ASR.
    AsrLoaded(Result<Transcriber, String>),
    Preload,
    Shutdown,
}

pub struct Job {
    epoch: u64,
    text: String,
}

// ------------------------------------------------------------------ reprodução

/// Capacidade do ring de saída em amostras (~21 s a 48 kHz). O produtor espera quando enche.
const OUT_RING_SAMPLES: usize = 1 << 20;
const CTL_TICK: Duration = Duration::from_millis(10);
const OUTPUT_STALL_AFTER: Duration = Duration::from_secs(2);

/// Estado compartilhado entre a API (`Voice`), a thread de síntese, o callback de saída e a thread
/// de controle.
///
/// * `state` = `epoch << 32 | frases_pendentes`, alterado atomicamente: `stop()` incrementa a época e
///   zera as pendentes num só passo, e conclusões de frases de épocas antigas são ignoradas.
/// * O ring é SPSC de verdade: só o produtor (síntese) escreve `tail` e só o callback de saída escreve
///   `head`. `stop()` não toca no ring: publica `valid_from = tail` e o callback pula tudo antes disso.
///   `gate` serializa (threads não-RT) o `stop()` com cada push do produtor, então nenhuma amostra de
///   época antiga entra depois do `stop()` e nenhuma de época nova é descartada por ele.
/// * O callback de saída só lê atômicos e o ring: sem alocação, sem locks, sem eventos.
///   `SpeakingStarted/Finished` saem da thread de controle (`tick`).
pub struct Playback {
    state: AtomicU64,
    ring: Ring,
    /// Amostras do ring antes deste índice estão descartadas (ver `stop`).
    valid_from: AtomicUsize,
    gate: Mutex<()>,
    speaking: AtomicBool,
    /// ms desde `base` (+1) do último fim de fala; 0 = nunca.
    ended_ms: AtomicU64,
    cb_ticks: AtomicU64,
    base: Instant,
    events: Sender<VoiceEvent>,
}

impl Playback {
    /// Cria o estado e a thread de controle (que termina quando o último `Arc` some).
    pub fn new(events: Sender<VoiceEvent>) -> Arc<Self> {
        let pb = Arc::new(Self {
            state: AtomicU64::new(0),
            ring: Ring::new(OUT_RING_SAMPLES),
            valid_from: AtomicUsize::new(0),
            gate: Mutex::new(()),
            speaking: AtomicBool::new(false),
            ended_ms: AtomicU64::new(0),
            cb_ticks: AtomicU64::new(0),
            base: Instant::now(),
            events,
        });
        let weak = Arc::downgrade(&pb);
        let _ = std::thread::Builder::new()
            .name("spark-voice-ctl".into())
            .spawn(move || {
                while let Some(pb) = weak.upgrade() {
                    pb.tick();
                    drop(pb);
                    std::thread::sleep(CTL_TICK);
                }
            });
        pb
    }

    pub fn epoch(&self) -> u64 {
        self.state.load(Ordering::SeqCst) >> 32
    }

    fn pending(&self) -> u64 {
        self.state.load(Ordering::SeqCst) & 0xFFFF_FFFF
    }

    /// Registra `sentences` como pendentes e as envia à síntese (na época atual).
    pub fn enqueue(&self, jobs: &Sender<Job>, sentences: Vec<String>) {
        if sentences.is_empty() {
            return;
        }
        let n = sentences.len() as u64;
        let prev = self.state.fetch_add(n, Ordering::SeqCst);
        let epoch = prev >> 32;
        for text in sentences {
            let _ = jobs.send(Job { epoch, text });
        }
    }

    /// Marca uma frase como concluída (áudio já no ring, ou descartada). Ignora épocas antigas.
    fn finish_job(&self, epoch: u64) {
        let _ = self
            .state
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |s| {
                (s >> 32 == epoch && s & 0xFFFF_FFFF > 0).then(|| s - 1)
            });
    }

    /// Interrompe a fala imediatamente e invalida tudo o que está na fila. Ao retornar, `busy()` já é
    /// `false`; `SpeakingFinished` (se estava falando) sai logo em seguida pela thread de controle.
    pub fn stop(&self) {
        {
            let _g = self.gate.lock().unwrap_or_else(|e| e.into_inner());
            let _ = self
                .state
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |s| {
                    Some(((s >> 32) + 1) << 32)
                });
            self.valid_from.store(self.ring.tail(), Ordering::Release);
        }
        if self.speaking.load(Ordering::SeqCst) {
            // a retomada do KWS conta ~300 ms a partir daqui, sem esperar o tick de controle
            self.ended_ms
                .store(self.base.elapsed().as_millis() as u64 + 1, Ordering::SeqCst);
        }
    }

    /// Descarta o que está no ring sem mudar a época (usado ao reabrir a saída; só o produtor chama).
    fn invalidate(&self) {
        let _g = self.gate.lock().unwrap_or_else(|e| e.into_inner());
        self.valid_from.store(self.ring.tail(), Ordering::Release);
    }

    /// Coloca áudio no ring (produtor único: a thread de síntese). Espera se encher. Devolve `false`
    /// se a época mudou (o que já entrou é descartado pelo `stop`) ou se `give_up()` mandou desistir.
    fn push_audio(&self, epoch: u64, samples: &[f32], mut give_up: impl FnMut() -> bool) -> bool {
        let mut off = 0;
        while off < samples.len() {
            if give_up() {
                return false;
            }
            let n = {
                let _g = self.gate.lock().unwrap_or_else(|e| e.into_inner());
                if self.epoch() != epoch {
                    return false;
                }
                self.ring
                    .push_slice(&samples[off..(off + 4096).min(samples.len())])
            };
            off += n;
            if n == 0 {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        true
    }

    fn live(&self) -> usize {
        self.ring.len_from(self.valid_from.load(Ordering::Acquire))
    }

    /// `true` enquanto há áudio no ring ou frases pendentes (síntese/enfileiradas).
    pub fn busy(&self) -> bool {
        self.pending() > 0 || self.live() > 0
    }

    /// `true` enquanto `busy()` e até ~300 ms depois do fim da fala.
    pub fn wake_suppressed(&self) -> bool {
        if self.busy() {
            return true;
        }
        let ended = self.ended_ms.load(Ordering::SeqCst);
        ended != 0
            && (self.base.elapsed().as_millis() as u64).saturating_sub(ended - 1)
                < WAKE_RESUME_DELAY.as_millis() as u64
    }

    /// Callback de saída (tempo real): preenche `out` (mono). Sem alocação, locks bloqueantes ou eventos.
    pub fn fill(&self, out: &mut [f32]) {
        self.cb_ticks.fetch_add(1, Ordering::Relaxed);
        let n = self
            .ring
            .pop_from(out, self.valid_from.load(Ordering::Acquire));
        out[n..].fill(0.0);
    }

    /// Thread de controle: deriva `SpeakingStarted/Finished` do estado atômico.
    fn tick(&self) {
        let speaking = self.speaking.load(Ordering::SeqCst);
        if !speaking && self.live() > 0 {
            self.speaking.store(true, Ordering::SeqCst);
            let _ = self.events.send(VoiceEvent::SpeakingStarted);
        } else if speaking && self.live() == 0 && self.pending() == 0 {
            self.speaking.store(false, Ordering::SeqCst);
            self.ended_ms
                .store(self.base.elapsed().as_millis() as u64 + 1, Ordering::SeqCst);
            let _ = self.events.send(VoiceEvent::SpeakingFinished);
        }
    }

    fn cb_ticks(&self) -> u64 {
        self.cb_ticks.load(Ordering::Relaxed)
    }
}

/// Saída de áudio gerenciada pela thread de síntese: abre, detecta queda/travamento e reabre.
struct Output {
    dev: Option<Open>,
    device: Option<String>,
    last_try: Instant,
    err_reported: bool,
    stall: (u64, Instant),
}

impl Output {
    fn new(device: Option<String>) -> Self {
        Self {
            dev: None,
            device,
            last_try: Instant::now() - REOPEN_EVERY,
            err_reported: false,
            stall: (0, Instant::now()),
        }
    }

    /// Detecta saída quebrada (erro do dispositivo ou callback parado com áudio no ring). Se quebrou,
    /// fecha, descarta a fila (emitindo `SpeakingFinished` via controle) e avisa uma vez.
    fn check_health(&mut self, pb: &Playback, events: &Sender<VoiceEvent>) -> bool {
        let Some(o) = &self.dev else { return true };
        let ticks = pb.cb_ticks();
        if ticks != self.stall.0 || pb.live() == 0 {
            self.stall = (ticks, Instant::now());
        }
        let stalled = self.stall.1.elapsed() > OUTPUT_STALL_AFTER;
        if o.broken.load(Ordering::SeqCst) || stalled {
            log::warn!(
                "saída de áudio quebrada (erro={}, travada={stalled})",
                o.broken.load(Ordering::SeqCst)
            );
            self.dev = None;
            self.last_try = Instant::now();
            pb.stop();
            if !self.err_reported {
                self.err_reported = true;
                let _ = events.send(VoiceEvent::Error("Saída de áudio desconectada".into()));
            }
            return false;
        }
        true
    }

    /// Garante a saída aberta. `urgent`: há frase esperando (tenta com mais frequência).
    fn ensure(
        &mut self,
        pb: &Arc<Playback>,
        events: &Sender<VoiceEvent>,
        urgent: bool,
    ) -> Option<u32> {
        if let Some(o) = &self.dev {
            return Some(o.rate);
        }
        if urgent {
            // Há frase esperando: não a descarte só porque a última tentativa foi há pouco.
            let min_gap = Duration::from_millis(500);
            if let Some(rest) = min_gap.checked_sub(self.last_try.elapsed()) {
                std::thread::sleep(rest);
            }
        } else if self.last_try.elapsed() < REOPEN_EVERY {
            return None;
        }
        self.last_try = Instant::now();
        let pbc = pb.clone();
        match audio::open_output(self.device.as_deref(), move |buf| pbc.fill(buf)) {
            Ok(o) => {
                log::info!("saída: {} ({} Hz)", o.name, o.rate);
                let rate = o.rate;
                pb.invalidate();
                self.stall = (pb.cb_ticks(), Instant::now());
                self.dev = Some(o);
                self.err_reported = false;
                Some(rate)
            }
            Err(e) => {
                log::warn!("saída de áudio: {e}");
                if urgent && !self.err_reported {
                    self.err_reported = true;
                    let _ = events.send(VoiceEvent::Error(format!(
                        "Sem saída de áudio para falar ({e}). Vou tentar de novo com o dispositivo padrão."
                    )));
                }
                None
            }
        }
    }
}

fn synth_thread(
    rx: Receiver<Job>,
    tts: Arc<Synthesizer>,
    pb: Arc<Playback>,
    events: Sender<VoiceEvent>,
    output_device: Option<String>,
) {
    let mut out = Output::new(output_device);
    let mut resampler: Option<(u32, LinearResampler)> = None;
    let tts_rate = tts.sample_rate();

    // Abre a saída já na partida para o primeiro som sair rápido (e para detectar problemas cedo).
    let _ = out.ensure(&pb, &events, false);

    loop {
        let job = match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(j) => j,
            Err(RecvTimeoutError::Timeout) => {
                // Ocioso (ou com áudio travado): monitora a saída e tenta reabrir periodicamente.
                if out.check_health(&pb, &events) {
                    let _ = out.ensure(&pb, &events, false);
                }
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => break,
        };
        out.check_health(&pb, &events);
        if job.epoch != pb.epoch() {
            continue;
        }
        let Some(rate) = out.ensure(&pb, &events, true) else {
            pb.finish_job(job.epoch); // sem saída: descarta a frase
            continue;
        };
        let epoch = job.epoch;
        let pbk = pb.clone();
        let samples = tts.synthesize(&job.text, move || pbk.epoch() == epoch);
        if job.epoch != pb.epoch() {
            continue; // interrompido durante a síntese
        }
        match samples {
            Some(mut s) if !s.is_empty() => {
                if rate as i32 != tts_rate {
                    if resampler.as_ref().is_none_or(|(r, _)| *r != rate) {
                        resampler =
                            LinearResampler::create(tts_rate, rate as i32).map(|r| (rate, r));
                    }
                    if let Some((_, r)) = &resampler {
                        r.reset();
                        s = r.resample(&s, true);
                    }
                }
                let pbc = pb.clone();
                let mut check = || {
                    // desiste se a saída caiu enquanto esperávamos espaço no ring
                    out.dev
                        .as_ref()
                        .is_none_or(|o| o.broken.load(Ordering::SeqCst))
                        || {
                            let t = pbc.cb_ticks();
                            if t != out.stall.0 {
                                out.stall = (t, Instant::now());
                            }
                            out.stall.1.elapsed() > OUTPUT_STALL_AFTER
                        }
                };
                pb.push_audio(epoch, &s, &mut check);
                pb.finish_job(epoch);
            }
            _ => {
                pb.finish_job(epoch);
                let _ = events.send(VoiceEvent::Error(
                    "Não consegui sintetizar uma frase da resposta.".into(),
                ));
            }
        }
    }
}

// ------------------------------------------------------------------ worker

#[derive(PartialEq)]
enum Phase {
    Idle,
    Listening,
    Transcribing(u64),
}

struct Utt {
    samples: Vec<f32>,
    /// Amostras (16 kHz) desde o início da captura.
    total: usize,
    heard: bool,
    silence: usize,
}

struct Worker {
    cfg: VoiceConfig,
    events: Sender<VoiceEvent>,
    msg_tx: Sender<Msg>,
    pb: Arc<Playback>,
    /// ASR sob demanda: `None` = descarregado.
    asr: Option<Arc<Transcriber>>,
    asr_loading: bool,
    asr_load_started: Instant,
    asr_last_use: Instant,
    /// Fala capturada esperando o ASR terminar de carregar.
    waiting: Option<Vec<f32>>,
    kws: sherpa_onnx::KeywordSpotter,
    kws_stream: sherpa_onnx::OnlineStream,
    vad: sherpa_onnx::VoiceActivityDetector,
    phase: Phase,
    utt: Utt,
    preroll: VecDeque<f32>,
    kws_dirty: bool,
    wake_enabled: bool,
    idle_level: bool,
    injecting: bool,
    job_id: u64,
    // microfone
    input: Option<Open>,
    resampler: Option<LinearResampler>,
    last_open_try: Instant,
    last_audio: Instant,
    mic_error_reported: bool,
    queued: Arc<AtomicUsize>,
    // nível
    level_sumsq: f64,
    level_n: usize,
    level_every: usize,
}

pub fn spawn(
    cfg: VoiceConfig,
    events: Sender<VoiceEvent>,
    msg_tx: Sender<Msg>,
    rx: Receiver<Msg>,
    jobs_rx: Receiver<Job>,
    pb: Arc<Playback>,
) -> Result<(), VoiceError> {
    std::thread::Builder::new()
        .name("spark-voice".into())
        .spawn(move || {
            if let Err(e) = run(cfg, events.clone(), msg_tx, rx, jobs_rx, pb) {
                let _ = events.send(VoiceEvent::Error(e.to_string()));
            }
        })
        .map(|_| ())
        .map_err(|e| VoiceError::Thread(e.to_string()))
}

fn run(
    cfg: VoiceConfig,
    events: Sender<VoiceEvent>,
    msg_tx: Sender<Msg>,
    rx: Receiver<Msg>,
    jobs_rx: Receiver<Job>,
    pb: Arc<Playback>,
) -> Result<(), VoiceError> {
    // Carrega os quatro modelos em paralelo.
    let dir = cfg.models_dir.clone();
    let (kws, vad, tts) = std::thread::scope(|s| {
        let k = s.spawn(|| models::load_kws(&dir, &cfg.keyword, cfg.kws_threshold, KWS_BOOST));
        let v = s.spawn(|| models::load_vad(&dir));
        let t = s.spawn(|| Synthesizer::load(&dir));
        fn j<T>(r: std::thread::Result<Result<T, VoiceError>>) -> Result<T, VoiceError> {
            r.unwrap_or_else(|_| Err(VoiceError::Thread("falha ao carregar modelos".into())))
        }
        (j(k.join()), j(v.join()), j(t.join()))
    });
    let (kws, vad, tts) = (kws?, vad?, tts?);

    let tts = Arc::new(tts);
    {
        let (pb, events, dev) = (pb.clone(), events.clone(), cfg.output_device.clone());
        std::thread::Builder::new()
            .name("spark-voice-tts".into())
            .spawn(move || synth_thread(jobs_rx, tts, pb, events, dev))
            .map_err(|e| VoiceError::Thread(e.to_string()))?;
    }

    let kws_stream = kws.create_stream();
    let mut w = Worker {
        events: events.clone(),
        msg_tx,
        pb,
        asr: None,
        asr_loading: false,
        asr_load_started: Instant::now(),
        asr_last_use: Instant::now(),
        waiting: None,
        kws,
        kws_stream,
        vad,
        phase: Phase::Idle,
        utt: Utt {
            samples: Vec::new(),
            total: 0,
            heard: false,
            silence: 0,
        },
        preroll: VecDeque::new(),
        kws_dirty: false,
        wake_enabled: true,
        idle_level: false,
        injecting: false,
        job_id: 0,
        input: None,
        resampler: None,
        last_open_try: Instant::now() - REOPEN_EVERY,
        last_audio: Instant::now(),
        mic_error_reported: false,
        queued: Arc::new(AtomicUsize::new(0)),
        level_sumsq: 0.0,
        level_n: 0,
        level_every: 0,
        cfg,
    };
    let _ = w.events.send(VoiceEvent::Ready);
    w.maintain_input();

    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(Msg::Shutdown) => break,
            Ok(m) => w.handle(m),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        w.maintain_input();
        w.maybe_unload_asr();
    }
    Ok(())
}

impl Worker {
    fn emit(&self, e: VoiceEvent) {
        let _ = self.events.send(e);
    }

    fn handle(&mut self, m: Msg) {
        match m {
            Msg::Audio(chunk) => {
                self.queued.fetch_sub(1, Ordering::SeqCst);
                self.last_audio = Instant::now();
                if !self.injecting {
                    self.on_audio(chunk);
                }
            }
            Msg::Inject(chunk) => {
                self.injecting = true;
                self.last_audio = Instant::now();
                match self.phase {
                    Phase::Idle => self.on_idle_audio(chunk),
                    Phase::Listening => self.on_listening_audio(chunk),
                    Phase::Transcribing(_) => {}
                }
            }
            Msg::Listen => {
                if self.phase != Phase::Listening {
                    self.job_id += 1;
                    self.begin_listening(false);
                }
            }
            Msg::Finish => {
                if self.phase == Phase::Listening {
                    self.end_listening();
                }
            }
            Msg::Cancel => {
                // Invalida qualquer transcrição em andamento (resultado descartado ao chegar) e confirma.
                // Eventos saem desta thread em ordem: nada da sessão cancelada vem depois do `Cancelled`.
                self.job_id += 1;
                if self.phase != Phase::Idle {
                    self.go_idle();
                }
                self.emit(VoiceEvent::Cancelled);
            }
            Msg::SetWake(on) => {
                self.wake_enabled = on;
                self.kws_dirty = true;
            }
            Msg::SetIdleLevel(on) => self.idle_level = on,
            Msg::Preload => {
                self.asr_last_use = Instant::now();
                self.ensure_asr();
            }
            Msg::AsrLoaded(res) => self.on_asr_loaded(res),
            Msg::Transcribed(id, text) => {
                self.asr_last_use = Instant::now();
                if self.phase == Phase::Transcribing(id) {
                    self.go_idle();
                    if text.is_empty() {
                        self.emit(VoiceEvent::NoSpeech);
                    } else {
                        log::debug!("transcrição: {text}");
                        self.emit(VoiceEvent::Transcript(text));
                    }
                }
            }
            Msg::Shutdown => {}
        }
    }

    fn go_idle(&mut self) {
        self.phase = Phase::Idle;
        self.waiting = None;
        self.utt.samples = Vec::new();
        self.preroll.clear();
        self.kws_dirty = true;
    }

    fn begin_listening(&mut self, with_preroll: bool) {
        self.vad.reset();
        self.utt = Utt {
            samples: Vec::new(),
            total: 0,
            heard: false,
            silence: 0,
        };
        if with_preroll {
            self.utt.samples.extend(self.preroll.iter());
        }
        self.preroll.clear();
        self.phase = Phase::Listening;
        self.asr_last_use = Instant::now();
        self.ensure_asr(); // carrega em paralelo enquanto o usuário fala
        self.emit(VoiceEvent::Listening);
    }

    fn end_listening(&mut self) {
        if !self.utt.heard {
            self.go_idle();
            self.emit(VoiceEvent::NoSpeech);
            return;
        }
        let samples = std::mem::take(&mut self.utt.samples);
        self.job_id += 1;
        let id = self.job_id;
        self.phase = Phase::Transcribing(id);
        self.emit(VoiceEvent::Transcribing);
        match self.asr.clone() {
            Some(asr) => self.spawn_transcription(asr, id, samples),
            None => {
                // ASR ainda carregando: guarda a fala (nada se perde) e transcreve quando ficar pronto.
                self.waiting = Some(samples);
                self.ensure_asr();
            }
        }
    }

    fn spawn_transcription(&mut self, asr: Arc<Transcriber>, id: u64, samples: Vec<f32>) {
        let tx = self.msg_tx.clone();
        let spawned = std::thread::Builder::new()
            .name("spark-voice-asr".into())
            .spawn(move || {
                let text = asr.transcribe(&samples, SAMPLE_RATE as i32);
                let _ = tx.send(Msg::Transcribed(id, text));
            });
        if let Err(e) = spawned {
            self.go_idle();
            self.emit(VoiceEvent::Error(format!(
                "Falha ao iniciar a transcrição: {e}"
            )));
        }
    }

    /// Começa a carregar o ASR em segundo plano, se ainda não estiver carregado/carregando.
    fn ensure_asr(&mut self) {
        if self.asr.is_some() || self.asr_loading {
            return;
        }
        self.asr_loading = true;
        self.asr_load_started = Instant::now();
        let (dir, tx) = (self.cfg.models_dir.clone(), self.msg_tx.clone());
        let spawned = std::thread::Builder::new()
            .name("spark-voice-asr-load".into())
            .spawn(move || {
                let _ = tx.send(Msg::AsrLoaded(
                    Transcriber::load(&dir).map_err(|e| e.to_string()),
                ));
            });
        if spawned.is_err() {
            self.asr_loading = false;
            self.emit(VoiceEvent::Error(
                "Falha ao iniciar a carga do modelo de transcrição.".into(),
            ));
        }
    }

    fn on_asr_loaded(&mut self, res: Result<Transcriber, String>) {
        self.asr_loading = false;
        match res {
            Ok(t) => {
                log::info!(
                    "ASR carregado em {} ms",
                    self.asr_load_started.elapsed().as_millis()
                );
                let asr = Arc::new(t);
                self.asr = Some(asr.clone());
                self.asr_last_use = Instant::now();
                if let (Some(samples), Phase::Transcribing(id)) = (self.waiting.take(), &self.phase)
                {
                    let id = *id;
                    self.spawn_transcription(asr, id, samples);
                }
            }
            Err(e) => {
                self.waiting = None;
                if matches!(self.phase, Phase::Transcribing(_)) {
                    self.go_idle();
                }
                self.emit(VoiceEvent::Error(format!(
                    "Não foi possível carregar o modelo de transcrição: {e}"
                )));
            }
        }
    }

    /// Descarrega o ASR após `asr_idle_unload_s` sem uso (0 = nunca).
    fn maybe_unload_asr(&mut self) {
        let secs = self.cfg.asr_idle_unload_s as u64;
        if secs == 0 || self.asr.is_none() || self.phase != Phase::Idle || self.asr_loading {
            return;
        }
        if self.asr_last_use.elapsed() >= Duration::from_secs(secs) {
            log::info!("descarregando o ASR por inatividade");
            self.asr = None; // libera o modelo (as threads de transcrição já terminaram: fase Idle)
        }
    }

    fn on_audio(&mut self, chunk: Vec<f32>) {
        self.last_audio = Instant::now();
        let rate = self.input.as_ref().map_or(SAMPLE_RATE as u32, |i| i.rate) as usize;
        self.update_level(&chunk, rate);
        let s16: Vec<f32> = match &self.resampler {
            Some(r) => r.resample(&chunk, false),
            None => chunk,
        };
        if s16.is_empty() {
            return;
        }
        match self.phase {
            Phase::Idle => self.on_idle_audio(s16),
            Phase::Listening => self.on_listening_audio(s16),
            Phase::Transcribing(_) => {}
        }
    }

    fn update_level(&mut self, chunk: &[f32], rate: usize) {
        if self.level_every == 0 {
            self.level_every = rate / 20; // ~20 por segundo
        }
        let emit_ok = match self.phase {
            Phase::Listening => true,
            Phase::Idle => self.idle_level && !self.pb.wake_suppressed(),
            Phase::Transcribing(_) => false,
        };
        self.level_sumsq += chunk.iter().map(|s| (*s as f64) * (*s as f64)).sum::<f64>();
        self.level_n += chunk.len();
        if self.level_n >= self.level_every {
            let rms = (self.level_sumsq / self.level_n as f64).sqrt();
            self.level_sumsq = 0.0;
            self.level_n = 0;
            if emit_ok {
                // -60 dBFS => 0, -10 dBFS => 1
                let db = 20.0 * rms.max(1e-6).log10();
                let level = ((db + 60.0) / 50.0).clamp(0.0, 1.0) as f32;
                self.emit(VoiceEvent::Level(level));
            }
        }
    }

    fn on_idle_audio(&mut self, s16: Vec<f32>) {
        if !self.wake_enabled || self.pb.wake_suppressed() {
            self.kws_dirty = true;
            self.preroll.clear();
            return;
        }
        if self.kws_dirty {
            self.kws.reset(&self.kws_stream);
            self.kws_dirty = false;
        }
        self.preroll.extend(s16.iter());
        while self.preroll.len() > PREROLL_SAMPLES {
            self.preroll.pop_front();
        }
        self.kws_stream.accept_waveform(SAMPLE_RATE as i32, &s16);
        let mut hit = false;
        while self.kws.is_ready(&self.kws_stream) {
            self.kws.decode(&self.kws_stream);
            if let Some(r) = self
                .kws
                .get_result(&self.kws_stream)
                .filter(|r| !r.keyword.is_empty())
            {
                log::debug!("palavra de ativação detectada: {}", r.keyword);
                self.kws.reset(&self.kws_stream);
                hit = true;
                break;
            }
        }
        if hit {
            self.emit(VoiceEvent::WakeWord);
            self.begin_listening(true);
        }
    }

    /// Alimenta o VAD em fatias pequenas. Consultar `detected()` só depois de um bloco grande (ex.: 2 s
    /// de uma vez, como numa fila atrasada ou na injeção de teste) às vezes ainda devolve "falando" na
    /// cauda da fala e a frase nunca fecha (medido: ~15% das falas sintetizadas); por fatias de 512
    /// amostras o fim da fala é sempre detectado. Também deixa a contagem de silêncio exata.
    fn on_listening_audio(&mut self, s16: Vec<f32>) {
        let end_silence = self.cfg.end_silence_ms as usize * SAMPLE_RATE / 1000;
        let max_total = self.cfg.max_utterance_s as usize * SAMPLE_RATE;
        let no_speech_total = self.cfg.no_speech_timeout_s as usize * SAMPLE_RATE;
        for slice in s16.chunks(VAD_SLICE) {
            self.utt.total += slice.len();
            self.utt.samples.extend_from_slice(slice);
            self.vad.accept_waveform(slice);
            let speaking = self.vad.detected();
            while !self.vad.is_empty() {
                self.vad.pop();
            }
            if speaking {
                self.utt.heard = true;
                self.utt.silence = 0;
            } else if self.utt.heard {
                self.utt.silence += slice.len();
            }
            if (self.utt.heard && self.utt.silence >= end_silence) || self.utt.total >= max_total {
                self.end_listening();
                return;
            }
            if !self.utt.heard && self.utt.total >= no_speech_total {
                self.go_idle();
                self.emit(VoiceEvent::NoSpeech);
                return;
            }
        }
    }

    /// Abre/reabre o microfone quando preciso (primeira vez, erro do dispositivo ou fluxo parado).
    fn maintain_input(&mut self) {
        let broken = self
            .input
            .as_ref()
            .is_some_and(|i| i.broken.load(Ordering::SeqCst))
            || (self.input.is_some() && self.last_audio.elapsed() > STALL_AFTER);
        if broken {
            self.input = None;
            self.resampler = None;
            if !self.mic_error_reported {
                self.mic_error_reported = true;
                self.emit(VoiceEvent::Error(
                    "O microfone foi desconectado ou parou de responder. Tentando reconectar…"
                        .into(),
                ));
            }
        }
        if self.input.is_some() || self.last_open_try.elapsed() < REOPEN_EVERY {
            return;
        }
        self.last_open_try = Instant::now();
        let (tx, queued) = (self.msg_tx.clone(), self.queued.clone());
        let opened = audio::open_input(self.cfg.input_device.as_deref(), move |chunk| {
            if queued.load(Ordering::SeqCst) < MAX_QUEUED_CHUNKS {
                queued.fetch_add(1, Ordering::SeqCst);
                let _ = tx.send(Msg::Audio(chunk));
            }
        });
        match opened {
            Ok(input) => {
                log::info!("microfone: {} ({} Hz)", input.name, input.rate);
                self.resampler = if input.rate as usize == SAMPLE_RATE {
                    None
                } else {
                    LinearResampler::create(input.rate as i32, SAMPLE_RATE as i32)
                };
                self.level_every = 0;
                self.last_audio = Instant::now();
                self.kws_dirty = true;
                self.input = Some(input);
                if self.mic_error_reported {
                    self.mic_error_reported = false;
                    self.emit(VoiceEvent::Ready);
                }
            }
            Err(e) => {
                log::warn!("microfone: {e}");
                if !self.mic_error_reported {
                    self.mic_error_reported = true;
                    self.emit(VoiceEvent::Error(format!(
                        "Não consegui abrir o microfone: {e}. Vou tentar de novo a cada poucos segundos."
                    )));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    fn setup() -> (
        Arc<Playback>,
        Sender<Job>,
        Receiver<Job>,
        Receiver<VoiceEvent>,
    ) {
        let (etx, erx) = channel();
        let (jtx, jrx) = channel();
        (Playback::new(etx), jtx, jrx, erx)
    }

    #[test]
    fn enqueue_makes_busy_and_finish_clears_it() {
        let (pb, jtx, jrx, _e) = setup();
        assert!(!pb.busy());
        pb.enqueue(&jtx, vec!["a".into(), "b".into()]);
        assert!(pb.busy());
        let j = jrx.recv().unwrap();
        assert_eq!(j.epoch, 0);
        pb.finish_job(0);
        assert!(pb.busy()); // ainda falta uma
        pb.finish_job(0);
        assert!(!pb.busy());
        pb.finish_job(0); // não desce de zero
        assert_eq!(pb.pending(), 0);
    }

    #[test]
    fn stop_bumps_epoch_and_ignores_stale_completions() {
        let (pb, jtx, _jrx, _e) = setup();
        pb.enqueue(&jtx, vec!["a".into()]);
        assert!(pb.push_audio(0, &[0.1; 100], || false));
        assert!(pb.busy());
        pb.stop();
        assert_eq!(pb.epoch(), 1);
        assert!(!pb.busy(), "busy deve ser false assim que stop() retorna");
        // frase nova na época nova; conclusão atrasada da antiga não pode zerar a nova
        pb.enqueue(&jtx, vec!["b".into()]);
        pb.finish_job(0);
        assert_eq!(pb.pending(), 1);
        // áudio de época antiga é recusado e não fica no ring
        assert!(!pb.push_audio(0, &[0.1; 100], || false));
        assert_eq!(pb.live(), 0);
    }

    #[test]
    fn fill_plays_ring_then_silence_and_events_follow() {
        let (pb, jtx, _jrx, erx) = setup();
        pb.enqueue(&jtx, vec!["a".into()]);
        assert!(pb.push_audio(0, &[0.5; 64], || false));
        pb.finish_job(0);
        assert_eq!(
            erx.recv_timeout(Duration::from_secs(1)).unwrap(),
            VoiceEvent::SpeakingStarted
        );
        let mut out = [1.0f32; 100];
        pb.fill(&mut out);
        assert_eq!(&out[..64], &[0.5; 64]);
        assert!(out[64..].iter().all(|s| *s == 0.0));
        assert_eq!(
            erx.recv_timeout(Duration::from_secs(1)).unwrap(),
            VoiceEvent::SpeakingFinished
        );
        assert!(pb.wake_suppressed(), "retomada só ~300 ms depois");
        std::thread::sleep(Duration::from_millis(350));
        assert!(!pb.wake_suppressed());
    }

    #[test]
    fn push_audio_gives_up_when_ring_is_full_and_output_is_dead() {
        let (pb, jtx, _jrx, _e) = setup();
        pb.enqueue(&jtx, vec!["a".into()]);
        let big = vec![0.1f32; OUT_RING_SAMPLES + 10_000];
        // a saída "morreu": ninguém consome o ring, que enche; só então desiste
        let ok = pb.push_audio(0, &big, || pb.ring.len() >= pb.ring.capacity());
        assert!(!ok);
        assert_eq!(pb.ring.len(), OUT_RING_SAMPLES.min(pb.ring.capacity()));
        pb.stop();
        assert!(!pb.busy());
    }

    #[test]
    fn finished_waits_for_pending_sentences() {
        let (pb, jtx, _jrx, erx) = setup();
        pb.enqueue(&jtx, vec!["a".into(), "b".into()]);
        pb.push_audio(0, &[0.5; 8], || false);
        pb.finish_job(0);
        assert_eq!(
            erx.recv_timeout(Duration::from_secs(1)).unwrap(),
            VoiceEvent::SpeakingStarted
        );
        pb.fill(&mut [0.0; 32]); // esvazia, mas ainda há uma frase pendente
        assert!(
            erx.recv_timeout(Duration::from_millis(100)).is_err(),
            "não pode terminar com frase pendente"
        );
        pb.stop();
        assert_eq!(
            erx.recv_timeout(Duration::from_secs(1)).unwrap(),
            VoiceEvent::SpeakingFinished
        );
    }

    /// Produtor, consumidor (callback) e `stop()` concorrentes. Cada amostra carrega a época em que
    /// foi produzida (`época + 1`; 0.0 = silêncio). Depois que `stop()` retorna (e a época nova é
    /// publicada em `floor`), nenhum callback INICIADO depois disso pode tocar amostra de época antiga.
    #[test]
    fn stress_no_stale_sample_played_after_stop_returns() {
        use std::sync::atomic::AtomicBool;
        let (pb, _jtx, _jrx, _e) = setup();
        let done = Arc::new(AtomicBool::new(false));
        let floor = Arc::new(AtomicU64::new(0));

        let producer = {
            let (pb, done) = (pb.clone(), done.clone());
            std::thread::spawn(move || {
                while !done.load(Ordering::SeqCst) {
                    let e = pb.epoch();
                    pb.push_audio(e, &vec![(e + 1) as f32; 3000], || false);
                    std::thread::yield_now();
                }
            })
        };
        let consumer = {
            let (pb, done, floor) = (pb.clone(), done.clone(), floor.clone());
            std::thread::spawn(move || {
                let mut buf = [0.0f32; 480];
                let (mut played, mut violations) = (0usize, 0usize);
                while !done.load(Ordering::SeqCst) {
                    let fl = floor.load(Ordering::SeqCst); // lido ANTES de o callback começar
                    pb.fill(&mut buf);
                    for v in buf.iter().filter(|v| **v != 0.0) {
                        played += 1;
                        if ((*v as u64) - 1) < fl {
                            violations += 1;
                        }
                    }
                }
                (played, violations)
            })
        };
        let stopper = {
            let (pb, done, floor) = (pb.clone(), done.clone(), floor.clone());
            std::thread::spawn(move || {
                let mut stops = 0;
                while !done.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_micros(700));
                    pb.stop();
                    floor.store(pb.epoch(), Ordering::SeqCst); // só depois de stop() retornar
                    stops += 1;
                }
                stops
            })
        };
        std::thread::sleep(Duration::from_millis(1500));
        done.store(true, Ordering::SeqCst);
        producer.join().unwrap();
        let (played, violations) = consumer.join().unwrap();
        let stops = stopper.join().unwrap();
        assert!(
            stops > 100 && played > 10_000,
            "teste sem carga: stops={stops} played={played}"
        );
        assert_eq!(
            violations, 0,
            "amostras de época antiga tocadas após stop() retornar"
        );
    }
}
