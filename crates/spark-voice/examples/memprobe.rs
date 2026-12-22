//! Mede a RAM (working set / bytes privados) do processo após cada modelo carregar/descarregar.
mod common;
use spark_voice::{Synthesizer, Transcriber, models};

fn mem(label: &str) {
    let pid = std::process::id();
    let out = std::process::Command::new("powershell")
        .args(["-NoProfile", "-Command", &format!("$p=Get-Process -Id {pid}; '{{0:N0}} MB WS, {{1:N0}} MB privado' -f ($p.WorkingSet64/1MB), ($p.PrivateMemorySize64/1MB)")])
        .output()
        .unwrap();
    println!(
        "{label:<28} {}",
        String::from_utf8_lossy(&out.stdout).trim()
    );
}

fn main() {
    let dir = common::models_dir();
    mem("base");
    let kws = models::load_kws(&dir, "SPARK", 0.25, 1.0).unwrap();
    mem("+ KWS");
    let vad = models::load_vad(&dir).unwrap();
    mem("+ VAD");
    let tts = Synthesizer::load(&dir).unwrap();
    mem("+ TTS");
    let t = std::time::Instant::now();
    let asr = Transcriber::load(&dir).unwrap();
    println!("(ASR carregado em {:.2}s)", t.elapsed().as_secs_f32());
    mem("+ ASR");
    drop(asr);
    std::thread::sleep(std::time::Duration::from_secs(1));
    mem("ASR descarregado");
    drop((kws, vad, tts));
}
