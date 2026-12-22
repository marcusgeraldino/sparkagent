//! Fala uma frase com cada voz instalada, trocando de voz com o motor ligado.
//! Uso: cargo run -p spark-voice --release --example voices -- ["texto"]
mod common;
use spark_voice::{Synthesizer, Voice, VoiceConfig, VoiceEvent};
use std::time::{Duration, Instant};

fn main() {
    let text = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "Olá! É assim que eu falo.".into());
    let dir = common::models_dir();
    let mut ids: Vec<String> = std::fs::read_dir(&dir)
        .expect("pasta de modelos")
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| n == "tts-pt" || (n.starts_with("tts-pt-") && !n.contains('.')))
        .collect();
    ids.sort();
    let (tx, rx) = std::sync::mpsc::channel();
    let voice = Voice::start(VoiceConfig::new(&dir), tx).expect("start");
    voice.set_wake_enabled(false);
    let wait = |wanted: VoiceEvent| {
        loop {
            match rx.recv_timeout(Duration::from_secs(60)).expect("evento") {
                VoiceEvent::Error { message, .. } => println!("(erro) {message}"),
                e if e == wanted => return Instant::now(),
                _ => {}
            }
        }
    };
    wait(VoiceEvent::Ready);
    for id in ids {
        let t = Instant::now();
        let synth = Synthesizer::load_voice(&dir, &id).expect("voz");
        let load = t.elapsed();
        voice.set_voice(synth);
        voice.speak(&text);
        voice.speak_end();
        let started = wait(VoiceEvent::SpeakingStarted);
        let ended = wait(VoiceEvent::SpeakingFinished);
        println!(
            "{id}: carga {} ms, fala {} ms",
            load.as_millis(),
            (ended - started).as_millis()
        );
    }
}
