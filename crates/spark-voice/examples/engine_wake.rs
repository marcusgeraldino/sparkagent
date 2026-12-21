//! Cenário real do motor: monitor dormindo -> Voice::start -> fala enfileirada -> o monitor acorda no meio da
//! espera. Mostra o log (stderr) e os eventos. Uso: cargo run -p spark-voice --release --example engine_wake
mod common;
use spark_voice::{Voice, VoiceConfig, VoiceEvent, audio_devices, display};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

struct Stderr(Instant);
impl log::Log for Stderr {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }
    fn log(&self, r: &log::Record) {
        if r.target().starts_with("spark_voice") {
            eprintln!(
                "[{:>6} ms][{}] {}",
                self.0.elapsed().as_millis(),
                r.level(),
                r.args()
            );
        }
    }
    fn flush(&self) {}
}

fn main() {
    let t0 = Instant::now();
    let _ = log::set_logger(Box::leak(Box::new(Stderr(t0))));
    log::set_max_level(log::LevelFilter::Info);
    if !audio_devices().outputs.is_empty() {
        display::turn_monitors_off();
        while !audio_devices().outputs.is_empty() && t0.elapsed() < Duration::from_secs(30) {
            std::thread::sleep(Duration::from_millis(250));
        }
    }
    println!("saídas antes de iniciar: {}", audio_devices().outputs.len());
    let (tx, rx) = channel();
    let voice = Voice::start(VoiceConfig::new(common::models_dir()), tx).expect("start");
    while rx
        .recv_timeout(Duration::from_secs(120))
        .expect("sem Ready")
        != VoiceEvent::Ready
    {}
    println!("Ready; falando e acordando o monitor em 1,5 s");
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_millis(1500));
        display::keep_display_awake(true);
        display::nudge_input();
        println!("monitor acordado");
        std::thread::sleep(Duration::from_secs(25));
        display::keep_display_awake(false);
    });
    let t1 = Instant::now();
    voice.speak("Teste de som do Spark. Segunda frase do teste.");
    voice.speak_end();
    while t1.elapsed() < Duration::from_secs(14) {
        if let Ok(e) = rx.recv_timeout(Duration::from_millis(200)) {
            match e {
                VoiceEvent::Level(_) => {}
                e => println!("[{:>6} ms] evento {e:?}", t1.elapsed().as_millis()),
            }
        }
    }
}
