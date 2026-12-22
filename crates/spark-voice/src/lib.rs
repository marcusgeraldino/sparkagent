//! spark-voice (Fase 1): ativação por voz (palavra "SPARK"), transcrição e fala — 100% local.
//!
//! Sem Tauri. Threads próprias; nenhum método da API bloqueia quem chama.
//!
//! * KWS (sherpa-onnx, zipformer 3.3M) escuta o microfone continuamente (barato);
//! * Silero VAD delimita a frase depois da ativação;
//! * NeMo parakeet-tdt-0.6b-v3 (int8) transcreve (pt-BR);
//! * Piper VITS (pt_BR, voz à escolha) fala, frase a frase, em fila.
//!
//! Nenhum áudio é gravado em disco e transcrições só são logadas em nível `debug`.

mod audio;
mod devices;
pub mod display;
mod engine;
pub mod models;
mod phonemize;
mod ring;
pub mod text;

use std::path::PathBuf;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};

pub use devices::{
    AudioDevice, AudioDevices, audio_devices, change_generation, default_id, device_exists,
    device_label, list_devices,
};
pub use models::{Synthesizer, Transcriber};

/// Configuração. `models_dir` contém as pastas `kws-en/`, `vad/`, `asr-pt/` e a da voz (`tts_model`).
#[derive(Debug, Clone)]
pub struct VoiceConfig {
    pub models_dir: PathBuf,
    /// Pasta da voz sintética dentro de `models_dir`. Padrão: `tts-pt`.
    pub tts_model: String,
    /// Palavra de ativação (ex.: "SPARK").
    pub keyword: String,
    /// Limiar do KWS (0..1). Menor = mais sensível (e mais falsos disparos). Padrão calibrado: 0.25.
    pub kws_threshold: f32,
    /// Id do microfone (veja [`audio_devices`]; aceita também um trecho do nome); `None` = padrão do
    /// sistema, que o motor acompanha se mudar.
    pub input_device: Option<String>,
    /// Id da saída (veja [`audio_devices`]; aceita também um trecho do nome); `None` = padrão do sistema,
    /// que o motor acompanha se mudar.
    pub output_device: Option<String>,
    /// Silêncio após a fala que encerra a captura.
    pub end_silence_ms: u32,
    /// Duração máxima de uma frase.
    pub max_utterance_s: u32,
    /// Sem fala nesse tempo após começar a ouvir => `NoSpeech`.
    pub no_speech_timeout_s: u32,
    /// O modelo de transcrição (~0,7 GB de RAM) é carregado sob demanda e descarregado após este tempo
    /// sem uso, em segundos. 0 = nunca descarregar (fica residente depois da primeira carga).
    pub asr_idle_unload_s: u32,
}

impl VoiceConfig {
    pub fn new(models_dir: impl Into<PathBuf>) -> Self {
        Self {
            models_dir: models_dir.into(),
            ..Self::default()
        }
    }
}

impl Default for VoiceConfig {
    fn default() -> Self {
        Self {
            models_dir: PathBuf::new(),
            tts_model: models::DEFAULT_TTS.into(),
            keyword: "SPARK".into(),
            kws_threshold: engine::DEFAULT_KWS_THRESHOLD,
            input_device: None,
            output_device: None,
            end_silence_ms: 700,
            max_utterance_s: 15,
            no_speech_timeout_s: 5,
            asr_idle_unload_s: 300,
        }
    }
}

/// Dispositivo de áudio aberto pelo motor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInUse {
    pub id: String,
    /// Rótulo único (o mesmo de [`AudioDevice::label`]).
    pub label: String,
    /// O dispositivo escolhido não existe: está usando o padrão do sistema.
    pub fell_back: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum VoiceEvent {
    /// KWS, VAD e TTS carregados (o ASR carrega sob demanda). Emitido de novo quando o microfone volta depois de uma falha.
    Ready,
    /// Palavra de ativação detectada.
    WakeWord,
    /// Capturando a fala do usuário.
    Listening,
    /// Nível do microfone, 0..1 (no máximo ~20/s; só durante `Listening`, ou sempre com `set_idle_level(true)`).
    Level(f32),
    Transcribing,
    Transcript(String),
    NoSpeech,
    /// Confirma `cancel()`: emitido SEMPRE depois que o cancelamento foi processado (mesmo sem nada ativo).
    /// Garantia: nenhum `Listening`/`Level`/`Transcribing`/`Transcript`/`NoSpeech` da sessão cancelada
    /// chega depois dele; uma transcrição já em andamento é descartada ao terminar.
    Cancelled,
    SpeakingStarted,
    SpeakingFinished,
    /// A saída em uso mudou (abertura inicial, troca pela API ou mudança do padrão do Windows).
    OutputDevice(DeviceInUse),
    /// O microfone em uso mudou (idem).
    InputDevice(DeviceInUse),
    Error {
        /// Legível em português.
        message: String,
        /// O dispositivo de áudio que falhou; `None` quando o erro não é de dispositivo.
        source: Option<ErrorSource>,
    },
}

/// Lado do áudio de um [`VoiceEvent::Error`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorSource {
    /// Microfone.
    Input,
    /// Saída (alto-falante, fone, som do monitor).
    Output,
}

impl ErrorSource {
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorSource::Input => "input",
            ErrorSource::Output => "output",
        }
    }
}

#[derive(Debug)]
pub enum VoiceError {
    /// Pasta/arquivo de modelo ausente (baixe com o gerenciador de modelos).
    ModelMissing(String),
    /// Modelo presente mas não carregou.
    ModelLoad(String),
    /// Falha ao criar threads.
    Thread(String),
}

impl std::fmt::Display for VoiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            VoiceError::ModelMissing(m) => write!(f, "Modelo de voz ausente: {m}"),
            VoiceError::ModelLoad(m) => {
                write!(f, "Não foi possível carregar o modelo de voz '{m}'")
            }
            VoiceError::Thread(m) => write!(f, "Falha ao iniciar o motor de voz: {m}"),
        }
    }
}

impl std::error::Error for VoiceError {}

/// Motor de voz. Soltar o `Voice` encerra as threads e fecha os dispositivos.
pub struct Voice {
    tx: Sender<engine::Msg>,
    speech: Mutex<text::SpeechBuffer>,
    playback: Arc<engine::Playback>,
    jobs: Sender<engine::Job>,
}

impl Voice {
    /// Verifica os arquivos de modelo (síncrono, barato) e inicia as threads. Os modelos carregam em
    /// segundo plano; `VoiceEvent::Ready` indica o fim. Retorna imediatamente.
    pub fn start(cfg: VoiceConfig, events: Sender<VoiceEvent>) -> Result<Voice, VoiceError> {
        models::preflight(&cfg.models_dir, &cfg.tts_model)?;
        let (tx, rx) = channel();
        let (jobs, jobs_rx) = channel();
        let playback = engine::Playback::new(events.clone());
        engine::spawn(
            cfg,
            events.clone(),
            tx.clone(),
            rx,
            jobs_rx,
            playback.clone(),
        )?;
        Ok(Voice {
            tx,
            speech: Mutex::new(text::SpeechBuffer::new()),
            playback,
            jobs,
        })
    }

    /// Captura manual (botão ou atalho pressionado); pula a palavra de ativação.
    /// Se estiver falando, interrompe a fala antes.
    pub fn listen(&self) {
        self.stop_speaking();
        let _ = self.tx.send(engine::Msg::Listen);
    }

    /// Atalho solto: encerra a captura e transcreve já.
    pub fn finish_listening(&self) {
        let _ = self.tx.send(engine::Msg::Finish);
    }

    /// Descarta captura/transcrição em andamento e emite `VoiceEvent::Cancelled` (sempre, em ordem com os
    /// demais eventos; veja a garantia em [`VoiceEvent::Cancelled`]).
    pub fn cancel(&self) {
        let _ = self.tx.send(engine::Msg::Cancel);
    }

    /// Fala em streaming: acumula `text_chunk`, divide em frases e sintetiza/toca em fila.
    pub fn speak(&self, text_chunk: &str) {
        let mut buf = self.speech.lock().unwrap_or_else(|e| e.into_inner());
        let sentences = buf.push(text_chunk);
        self.playback.enqueue(&self.jobs, sentences);
    }

    /// Fim da resposta: fala o que sobrou no buffer.
    pub fn speak_end(&self) {
        let mut buf = self.speech.lock().unwrap_or_else(|e| e.into_inner());
        let sentences = buf.finish();
        self.playback.enqueue(&self.jobs, sentences);
    }

    /// `true` enquanto há áudio tocando ou frases na fila de síntese. Texto ainda não dividido em frases
    /// (sem `speak_end`) não conta.
    pub fn is_speaking(&self) -> bool {
        self.playback.busy()
    }

    /// Interrompe imediatamente e limpa a fila (inclusive o texto ainda não dividido).
    pub fn stop_speaking(&self) {
        let mut buf = self.speech.lock().unwrap_or_else(|e| e.into_inner());
        buf.clear();
        self.playback.stop();
    }

    /// Começa a carregar o modelo de transcrição (sem ouvir) e reinicia o relógio de descarga.
    /// Chame ao abrir o overlay: quando o usuário falar, o modelo já estará quente.
    pub fn preload(&self) {
        let _ = self.tx.send(engine::Msg::Preload);
    }

    /// Troca a voz sem reiniciar. As frases que já estavam na fila saem na voz anterior. Quem chama
    /// carrega a voz antes ([`Synthesizer::load_voice`]), fora da thread de síntese, e trata a falha.
    pub fn set_voice(&self, voice: Synthesizer) {
        let _ = self.jobs.send(engine::Job::Voice(Box::new(voice)));
    }

    /// Troca a saída sem reiniciar (`None` = padrão do Windows, que passa a ser acompanhado). A troca
    /// vale em até ~100 ms; `VoiceEvent::OutputDevice` confirma. Não valida o id: use
    /// [`device_exists`]; id inexistente cai no padrão (`fell_back`).
    pub fn set_output_device(&self, device: Option<String>) {
        self.playback.set_output_device(device);
    }

    /// Troca o microfone sem reiniciar (`None` = padrão do Windows). `VoiceEvent::InputDevice` confirma.
    pub fn set_input_device(&self, device: Option<String>) {
        let _ = self.tx.send(engine::Msg::SetInput(device));
    }

    /// Liga/desliga a ativação por voz (o microfone continua aberto para o modo manual).
    pub fn set_wake_enabled(&self, on: bool) {
        let _ = self.tx.send(engine::Msg::SetWake(on));
    }

    /// Injeta áudio mono 16 kHz como se viesse do microfone (que passa a ser ignorado). Só para testes.
    #[doc(hidden)]
    pub fn inject_16k(&self, samples: Vec<f32>) {
        let _ = self.tx.send(engine::Msg::Inject(samples));
    }

    /// Emite `Level` também fora de `Listening` (útil para diagnóstico; padrão: desligado).
    pub fn set_idle_level(&self, on: bool) {
        let _ = self.tx.send(engine::Msg::SetIdleLevel(on));
    }
}

/// Diagnóstico de áudio (exemplos e testes manuais). Não faz parte da API estável.
#[doc(hidden)]
pub mod diag {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
    use std::time::Duration;

    #[derive(Debug, Clone)]
    pub struct ToneReport {
        pub name: String,
        pub id: String,
        pub rate: u32,
        /// Quadros (amostras mono) que o callback de saída consumiu.
        pub frames: u64,
        pub callbacks: u64,
        pub broken: bool,
    }

    /// Abre o microfone `device` (id; `None` = padrão) por `ms` e conta as amostras recebidas.
    pub fn capture_probe(device: Option<&str>, ms: u64) -> Result<ToneReport, String> {
        let frames = Arc::new(AtomicU64::new(0));
        let callbacks = Arc::new(AtomicU64::new(0));
        let (f, c) = (frames.clone(), callbacks.clone());
        let inp = crate::audio::open_input(device, move |chunk| {
            f.fetch_add(chunk.len() as u64, Ordering::Relaxed);
            c.fetch_add(1, Ordering::Relaxed);
        })?;
        std::thread::sleep(Duration::from_millis(ms));
        Ok(ToneReport {
            name: inp.name.clone(),
            id: inp.id.clone(),
            rate: inp.rate,
            frames: frames.load(Ordering::Relaxed),
            callbacks: callbacks.load(Ordering::Relaxed),
            broken: inp.broken.load(Ordering::SeqCst),
        })
    }

    /// Abre a saída `device` (id; `None` = padrão), toca um tom de 440 Hz baixo por `ms` e relata
    /// quanto o callback consumiu.
    pub fn play_tone(device: Option<&str>, ms: u64) -> Result<ToneReport, String> {
        let frames = Arc::new(AtomicU64::new(0));
        let callbacks = Arc::new(AtomicU64::new(0));
        let rate = Arc::new(AtomicU32::new(48_000));
        let (f, c, r) = (frames.clone(), callbacks.clone(), rate.clone());
        let mut phase = 0.0f32;
        let out = crate::audio::open_output(device, move |buf| {
            let step = 440.0 * std::f32::consts::TAU / r.load(Ordering::Relaxed) as f32;
            for s in buf.iter_mut() {
                *s = phase.sin() * 0.05;
                phase = (phase + step) % std::f32::consts::TAU;
            }
            f.fetch_add(buf.len() as u64, Ordering::Relaxed);
            c.fetch_add(1, Ordering::Relaxed);
        })?;
        rate.store(out.rate, Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(ms));
        let broken = out.broken.load(Ordering::SeqCst);
        Ok(ToneReport {
            name: out.name.clone(),
            id: out.id.clone(),
            rate: out.rate,
            frames: frames.load(Ordering::Relaxed),
            callbacks: callbacks.load(Ordering::Relaxed),
            broken,
        })
    }
}

impl Drop for Voice {
    fn drop(&mut self) {
        self.playback.stop();
        let _ = self.tx.send(engine::Msg::Shutdown);
    }
}
