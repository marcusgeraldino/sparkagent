//! Transcreve um wav. Uso: cargo run -p spark-voice --release --example transcribe -- arquivo.wav
//! Sem argumento: gera "Spark, abre a calculadora por favor" com o próprio TTS, grava em
//! `target/spark-voice-test.wav` e transcreve (ida e volta).
mod common;
use sherpa_onnx::Wave;
use spark_voice::{Synthesizer, Transcriber};
use std::time::Instant;

fn main() {
    let dir = common::models_dir();
    let path = match std::env::args().nth(1) {
        Some(p) => p,
        None => {
            let t = Instant::now();
            let tts = Synthesizer::load(&dir).expect("tts");
            println!("TTS carregado em {:.2}s", t.elapsed().as_secs_f32());
            let t = Instant::now();
            let s = tts
                .synthesize("Spark, abre a calculadora por favor", || true)
                .expect("síntese");
            println!(
                "síntese: {:.2}s de áudio em {:.0} ms",
                s.len() as f32 / tts.sample_rate() as f32,
                t.elapsed().as_secs_f32() * 1000.0
            );
            let p = concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../target/spark-voice-test.wav"
            )
            .to_string();
            assert!(sherpa_onnx::write(&p, &s, tts.sample_rate()));
            p
        }
    };
    let wave = Wave::read(&path).expect("wav ilegível");
    let dur = wave.num_samples() as f32 / wave.sample_rate() as f32;
    let t = Instant::now();
    let asr = Transcriber::load(&dir).expect("asr");
    println!("ASR carregado em {:.2}s", t.elapsed().as_secs_f32());
    let t = Instant::now();
    let text = asr.transcribe(wave.samples(), wave.sample_rate());
    println!(
        "áudio de {dur:.2}s transcrito em {:.0} ms",
        t.elapsed().as_secs_f32() * 1000.0
    );
    println!("TEXTO: {text}");
}
