//! Garantia de `cancel()`: depois de `Cancelled`, nada da sessão cancelada chega.
//! Precisa dos modelos: `cargo test -p spark-voice --release -- --ignored`.
use spark_voice::{Synthesizer, Voice, VoiceConfig, VoiceEvent};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

fn dir() -> PathBuf {
    std::env::var_os("SPARK_MODELS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/models-dev")
        })
}

fn wait_for(
    rx: &Receiver<VoiceEvent>,
    pred: impl Fn(&VoiceEvent) -> bool,
    secs: u64,
) -> VoiceEvent {
    let t = Instant::now();
    let mut seen = Vec::new();
    while t.elapsed() < Duration::from_secs(secs) {
        if let Ok(e) = rx.recv_timeout(Duration::from_millis(100)) {
            if pred(&e) {
                return e;
            }
            if !matches!(e, VoiceEvent::Level(_)) {
                seen.push(e);
            }
        }
    }
    panic!("evento esperado não chegou; vistos: {seen:?}");
}

fn speech_16k(tts: &Synthesizer) -> Vec<f32> {
    let a = tts
        .synthesize("abre a calculadora por favor", || true)
        .unwrap();
    sherpa_onnx::LinearResampler::create(tts.sample_rate(), 16000)
        .unwrap()
        .resample(&a, true)
}

fn no_stale_after_cancelled(rx: &Receiver<VoiceEvent>, secs: u64) {
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(secs) {
        if let Ok(e) = rx.recv_timeout(Duration::from_millis(100)) {
            assert!(
                !matches!(
                    e,
                    VoiceEvent::Transcribing
                        | VoiceEvent::Transcript(_)
                        | VoiceEvent::NoSpeech
                        | VoiceEvent::Listening
                ),
                "evento de sessão cancelada depois de Cancelled: {e:?}"
            );
        }
    }
}

#[test]
#[ignore = "precisa dos modelos baixados"]
fn cancel_is_always_confirmed_and_discards_the_session() {
    let tts = Synthesizer::load(&dir()).unwrap();
    let speech = speech_16k(&tts);
    let (tx, rx) = channel();
    let voice = Voice::start(VoiceConfig::new(dir()), tx).unwrap();
    wait_for(&rx, |e| *e == VoiceEvent::Ready, 60);
    voice.inject_16k(vec![0.0; 1600]); // ignora o microfone real

    // 1) sem nada ativo
    voice.cancel();
    wait_for(&rx, |e| *e == VoiceEvent::Cancelled, 5);

    // 2) durante a captura
    voice.listen();
    wait_for(&rx, |e| *e == VoiceEvent::Listening, 5);
    voice.cancel();
    wait_for(&rx, |e| *e == VoiceEvent::Cancelled, 5);
    no_stale_after_cancelled(&rx, 1);

    // 3) durante a transcrição (o ASR frio demora; o resultado tem de ser descartado)
    voice.listen();
    wait_for(&rx, |e| *e == VoiceEvent::Listening, 5);
    for c in speech.chunks(1600) {
        voice.inject_16k(c.to_vec());
    }
    voice.finish_listening();
    wait_for(&rx, |e| *e == VoiceEvent::Transcribing, 5);
    voice.cancel();
    wait_for(&rx, |e| *e == VoiceEvent::Cancelled, 5);
    no_stale_after_cancelled(&rx, 6); // tempo de sobra para o ASR terminar e ser descartado

    // 4) e o motor continua útil depois
    voice.listen();
    wait_for(&rx, |e| *e == VoiceEvent::Listening, 5);
    for c in speech.chunks(1600) {
        voice.inject_16k(c.to_vec());
    }
    voice.inject_16k(vec![0.0; 16000 * 2]);
    let e = wait_for(&rx, |e| matches!(e, VoiceEvent::Transcript(_)), 30);
    println!("{e:?}");
}
