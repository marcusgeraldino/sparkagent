//! Ida e volta: o próprio TTS fala uma frase e o ASR a transcreve.
//! Precisa dos modelos (SPARK_MODELS_DIR, ou target/models-dev): `cargo test -p spark-voice -- --ignored`.
use spark_voice::{Synthesizer, Transcriber};
use std::path::PathBuf;

fn dir() -> PathBuf {
    std::env::var_os("SPARK_MODELS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/models-dev")
        })
}

fn norm(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric() || c.is_whitespace())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
#[ignore = "precisa dos modelos baixados"]
fn tts_then_asr_roundtrip() {
    let tts = Synthesizer::load(&dir()).expect("tts");
    let asr = Transcriber::load(&dir()).expect("asr");
    let audio = tts
        .synthesize("Spark, abre a calculadora por favor", || true)
        .expect("síntese");
    assert!(
        audio.len() > tts.sample_rate() as usize / 2,
        "áudio curto demais"
    );
    let text = norm(&asr.transcribe(&audio, tts.sample_rate()));
    println!("transcrito: {text}");
    assert!(text.contains("calculadora"), "obtido: {text}");
    assert!(
        text.contains("abre") || text.contains("abra"),
        "obtido: {text}"
    );
}

/// Todas as vozes instaladas: carregam no mesmo processo (o espeak-ng é global) e são entendidas pelo ASR.
#[test]
#[ignore = "precisa dos modelos baixados"]
fn every_installed_voice_is_intelligible() {
    let asr = Transcriber::load(&dir()).expect("asr");
    let mut voices: Vec<String> = std::fs::read_dir(dir())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n == "tts-pt" || (n.starts_with("tts-pt-") && !n.contains('.')))
        .collect();
    voices.sort();
    assert!(!voices.is_empty());
    for id in voices {
        let tts = Synthesizer::load_voice(&dir(), &id).expect("tts");
        let audio = tts
            .synthesize("Amanhã de manhã vou abrir a calculadora", || true)
            .expect("síntese");
        let text = norm(&asr.transcribe(&audio, tts.sample_rate()));
        println!("{id} ({} Hz): {text}", tts.sample_rate());
        assert!(text.contains("calculadora"), "{id}: {text}");
    }
}
