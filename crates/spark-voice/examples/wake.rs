//! Escuta o microfone e imprime cada evento com o tempo.
//! Uso: cargo run -p spark-voice --release --example wake -- [segundos=10] [--idle-level] [--manual]
//! Env: SPARK_MODELS_DIR, SPARK_KWS_THRESHOLD, SPARK_INPUT (trecho do nome do microfone)
mod common;
use spark_voice::{Voice, VoiceConfig, VoiceEvent};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let secs: u64 = args.iter().find_map(|a| a.parse().ok()).unwrap_or(10);
    let mut cfg = VoiceConfig::new(common::models_dir());
    if let Some(t) = std::env::var("SPARK_KWS_THRESHOLD")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        cfg.kws_threshold = t;
    }
    cfg.input_device = std::env::var("SPARK_INPUT").ok();
    let (ins, outs) = spark_voice::list_devices();
    println!("entradas: {ins:?}\nsaídas:   {outs:?}");
    let (tx, rx) = channel();
    let t0 = Instant::now();
    let voice = Voice::start(cfg, tx).expect("start");
    if args.iter().any(|a| a == "--idle-level") {
        voice.set_idle_level(true);
    }
    if args.iter().any(|a| a == "--manual") {
        voice.listen();
    }
    let (mut wakes, mut levels, mut max_level) = (0, 0, 0f32);
    let mut last_print = Duration::ZERO;
    while t0.elapsed() < Duration::from_secs(secs) {
        let Ok(ev) = rx.recv_timeout(Duration::from_millis(100)) else {
            continue;
        };
        let t = t0.elapsed();
        match &ev {
            VoiceEvent::Level(l) => {
                levels += 1;
                max_level = max_level.max(*l);
                if t - last_print > Duration::from_millis(500) {
                    last_print = t;
                    println!(
                        "[{:7.3}s] Level({l:.2})  (eventos de nível até agora: {levels})",
                        t.as_secs_f32()
                    );
                }
            }
            VoiceEvent::WakeWord => {
                wakes += 1;
                println!("[{:7.3}s] {ev:?}", t.as_secs_f32());
            }
            _ => println!("[{:7.3}s] {ev:?}", t.as_secs_f32()),
        }
    }
    println!("fim: {wakes} ativações, {levels} eventos Level (máx {max_level:.2}) em {secs}s");
}
