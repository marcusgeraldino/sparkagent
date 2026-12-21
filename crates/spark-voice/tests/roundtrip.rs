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
