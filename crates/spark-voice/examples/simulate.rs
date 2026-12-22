//! Simulação do fluxo completo sem microfone: injeta áudio sintetizado (ativação + comando).
//! Uso: SPARK_PROBE_TTS=<pasta com tts-pt/ em inglês> cargo run -p spark-voice --release --example simulate
//! A palavra de ativação usa a voz alternativa (inglês) se SPARK_PROBE_TTS existir; o comando usa pt-BR.
mod common;
use spark_voice::{Synthesizer, Voice, VoiceConfig, VoiceEvent};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

fn resample(s: &[f32], from: i32) -> Vec<f32> {
    let r = sherpa_onnx::LinearResampler::create(from, 16000).unwrap();
    r.resample(s, true)
}

fn main() {
    let dir = common::models_dir();
    let pt = Synthesizer::load(&dir).unwrap();
    let wake_tts = std::env::var_os("SPARK_PROBE_TTS")
        .map(|d| Synthesizer::load(std::path::Path::new(&d)).unwrap());
    let wake_audio = match &wake_tts {
        Some(t) => resample(&t.synthesize("Spark", || true).unwrap(), t.sample_rate()),
        None => resample(&pt.synthesize("Spark", || true).unwrap(), pt.sample_rate()),
    };
    let cmd = resample(
        &pt.synthesize("abre a calculadora por favor", || true)
            .unwrap(),
        pt.sample_rate(),
    );
    let silence = |s: f32| vec![0.0f32; (16000.0 * s) as usize];

    let (tx, rx) = channel();
    let mut cfg = VoiceConfig::new(&dir);
    cfg.asr_idle_unload_s = std::env::var("SIM_UNLOAD")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(300);
    let voice = Voice::start(cfg, tx).unwrap();
    while !matches!(rx.recv().unwrap(), VoiceEvent::Ready) {}
    voice.inject_16k(silence(0.1)); // passa a ignorar o microfone real

    let t0 = Instant::now();
    let feed = |v: Vec<f32>| {
        for c in v.chunks(1600) {
            voice.inject_16k(c.to_vec());
        }
    };
    let unload: u32 = std::env::var("SIM_UNLOAD")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(300);
    let _ = unload;
    let run = |label: &str| {
        println!("--- {label}: ativação + comando");
        let t = Instant::now();
        feed(silence(1.0));
        feed(wake_audio.clone());
        feed(silence(0.4));
        feed(cmd.clone());
        feed(silence(1.5));
        let mut wake_at = None;
        loop {
            match rx.recv_timeout(Duration::from_secs(30)) {
                Ok(VoiceEvent::WakeWord) => wake_at = Some(t.elapsed()),
                Ok(VoiceEvent::Transcript(x)) => {
                    println!(
                        "WakeWord -> Transcript: {:.0} ms ({x:?})",
                        (t.elapsed() - wake_at.unwrap_or_default()).as_secs_f32() * 1000.0
                    );
                    break;
                }
                Ok(VoiceEvent::Error { message, .. }) => println!("erro: {message}"),
                Ok(_) => {}
                Err(_) => {
                    println!("timeout");
                    break;
                }
            }
        }
    };
    run("ASR frio");
    run("ASR quente");
    println!("--- aguardando descarga ({unload}s + folga); depois novo ciclo (frio de novo)");
    if unload > 0 && unload < 60 {
        std::thread::sleep(Duration::from_secs(unload as u64 + 2));
        run("ASR frio após descarga");
    }
    println!("--- preload(): carrega sem ouvir");
    voice.preload();
    std::thread::sleep(Duration::from_secs(3));
    run("ASR pré-carregado");
    let _ = t0;
    drain(&rx, t0, Duration::from_millis(100));
}

fn drain(rx: &std::sync::mpsc::Receiver<VoiceEvent>, t0: Instant, wait: Duration) {
    let start = Instant::now();
    let mut levels = 0;
    while start.elapsed() < wait {
        if let Ok(e) = rx.recv_timeout(Duration::from_millis(200)) {
            if matches!(e, VoiceEvent::Level(_)) {
                levels += 1;
            } else {
                println!("[{:6.2}s] {e:?}", t0.elapsed().as_secs_f32());
            }
        }
    }
    println!("(+{levels} eventos Level)");
}
