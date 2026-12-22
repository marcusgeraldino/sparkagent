//! Fala um texto (pt-BR) e mede o tempo até o primeiro som.
//! Uso: cargo run -p spark-voice --release --example say -- "texto"
//! Env: SPARK_MODELS_DIR, SPARK_OUTPUT (trecho do nome da saída)
mod common;
use spark_voice::{Voice, VoiceConfig, VoiceEvent};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

fn main() {
    let text = std::env::args().skip(1).collect::<Vec<_>>().join(" ");
    let text = if text.is_empty() {
        "Olá! Eu sou o Spark. Estou pronto para ajudar.".to_string()
    } else {
        text
    };
    let mut cfg = VoiceConfig::new(common::models_dir());
    cfg.output_device = std::env::var("SPARK_OUTPUT").ok();
    let (tx, rx) = channel();
    let t0 = Instant::now();
    let voice = Voice::start(cfg, tx).expect("start");
    // espera os modelos (carga é à parte da latência de síntese)
    loop {
        match rx
            .recv_timeout(Duration::from_secs(120))
            .expect("sem Ready")
        {
            VoiceEvent::Ready => break,
            VoiceEvent::Error { message, .. } => println!("(erro) {message}"),
            _ => {}
        }
    }
    println!("modelos carregados em {:.2}s", t0.elapsed().as_secs_f32());
    let t1 = Instant::now();
    // simula streaming de tokens (pedaços pequenos)
    for chunk in text.split_inclusive(' ') {
        voice.speak(chunk);
    }
    voice.speak_end();
    let mut first = None;
    loop {
        match rx.recv_timeout(Duration::from_secs(60)).expect("timeout") {
            VoiceEvent::SpeakingStarted => {
                first = Some(t1.elapsed());
                println!("1º som após {:.0} ms", t1.elapsed().as_secs_f32() * 1000.0);
            }
            VoiceEvent::SpeakingFinished => {
                println!("fim da fala após {:.2}s", t1.elapsed().as_secs_f32());
                break;
            }
            VoiceEvent::Error { message, .. } => println!("(erro) {message}"),
            _ => {}
        }
    }
    assert!(first.is_some());
}
