//! Testa a palavra de ativação com gravações reais (wav mono). As gravações não entram no repositório.
//! Uso: cargo run -p spark-voice --release --example kws_files -- voz1.wav voz2.wav ...
//! Mostra a transcrição, os instantes em que o KWS dispara por limiar/boost e o resultado no motor completo.
//! Env: SPARK_MODELS_DIR, SPARK_ENGINE_ONLY (só o motor), SPARK_PROBE_VARIANTS (pronúncias em fonemas separadas por ';')
mod common;
use sherpa_onnx::Wave;
use spark_voice::{Transcriber, Voice, VoiceConfig, VoiceEvent, models};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

/// Instantes (s, no arquivo) em que a palavra dispara, alimentando em blocos de 100 ms como o microfone.
fn hits(kws: &sherpa_onnx::KeywordSpotter, audio: &[f32], rate: i32) -> Vec<f32> {
    let mut st = kws.create_stream();
    let block = rate as usize / 10;
    let pad = vec![0.0f32; block * 10];
    let mut out = Vec::new();
    let all: Vec<f32> = pad.iter().chain(audio).chain(&pad).copied().collect();
    for (i, c) in all.chunks(block).enumerate() {
        st.accept_waveform(rate, c);
        while kws.is_ready(&st) {
            kws.decode(&st);
            if kws.get_result(&st).is_some_and(|r| !r.keyword.is_empty()) {
                out.push((i + 1) as f32 * 0.1 - 1.0);
                st = kws.create_stream(); // como o motor: `reset` guardaria o estado do encoder
                break;
            }
        }
    }
    out
}

type Files = [(String, Vec<f32>, i32)];

/// Transcrição, matriz limiar/boost e custo de CPU, sem o motor.
fn isolated(dir: &std::path::Path, files: &Files) {
    println!("== transcrição");
    let asr = Transcriber::load(dir).expect("asr");
    for (n, a, r) in files {
        println!("{n}: {:?}", asr.transcribe(a, *r));
    }
    drop(asr);

    println!("== KWS isolado (instantes de disparo, em s)");
    let variants = std::env::var("SPARK_PROBE_VARIANTS").ok();
    for boost in [1.0f32, 1.5, 2.0, 3.0] {
        for thr in [0.05f32, 0.1, 0.15, 0.25, 0.35] {
            let kws = match &variants {
                Some(v) => {
                    let body: String = v
                        .split(';')
                        .map(|t| format!("{t} :{boost} #{thr} @SPARK\n"))
                        .collect();
                    models::load_kws_with(dir, &body, thr, boost)
                }
                None => models::load_kws(dir, "SPARK", thr, boost),
            }
            .expect("kws");
            let row: Vec<String> = files
                .iter()
                .map(|(n, a, r)| format!("{n}={:.1?}", hits(&kws, a, *r)))
                .collect();
            println!("boost {boost:.1} limiar {thr:.2}: {}", row.join("  "));
        }
    }

    let kws = models::load_kws(dir, "SPARK", 0.25, 1.0).expect("kws");
    let (t, secs) = (
        Instant::now(),
        files.iter().map(|f| f.1.len() as f32 / f.2 as f32 + 2.0),
    );
    files.iter().for_each(|(_, a, r)| drop(hits(&kws, a, *r)));
    let cost = t.elapsed().as_secs_f32() / secs.sum::<f32>();
    println!("== custo: {:.1}% de um núcleo em tempo real", cost * 100.0);
}

fn main() {
    let dir = common::models_dir();
    let files: Vec<(String, Vec<f32>, i32)> = std::env::args()
        .skip(1)
        .map(|p| {
            let w = Wave::read(&p).unwrap_or_else(|| panic!("wav ilegível: {p}"));
            let name = std::path::Path::new(&p).file_stem().unwrap();
            (
                name.to_string_lossy().into_owned(),
                w.samples().to_vec(),
                w.sample_rate(),
            )
        })
        .collect();
    assert!(!files.is_empty(), "informe ao menos um wav");

    let engine_only = std::env::var_os("SPARK_ENGINE_ONLY").is_some();
    if !engine_only {
        isolated(&dir, &files);
    }

    println!("== motor completo, configuração padrão do app");
    let (tx, rx) = channel();
    let voice = Voice::start(VoiceConfig::new(&dir), tx).expect("start");
    while rx.recv_timeout(Duration::from_secs(60)).expect("sem Ready") != VoiceEvent::Ready {}
    voice.inject_16k(vec![0.0; 1600]); // passa a ignorar o microfone real
    for (n, a, r) in &files {
        assert_eq!(*r, 16_000, "{n}: o motor recebe 16 kHz");
        voice.cancel();
        while rx.recv_timeout(Duration::from_secs(10)).expect("Cancelled") != VoiceEvent::Cancelled
        {
        }
        voice.inject_16k(vec![0.0; 16_000]);
        for c in a.chunks(1600) {
            voice.inject_16k(c.to_vec());
        }
        // silêncio de sobra: fecha a frase ou estoura o tempo sem fala
        for _ in 0..12 {
            voice.inject_16k(vec![0.0; 16_000]);
        }
        let (t, mut woke, mut after) = (Instant::now(), false, None);
        while t.elapsed() < Duration::from_secs(if woke { 12 } else { 2 }) && after.is_none() {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(VoiceEvent::WakeWord) => woke = true,
                Ok(VoiceEvent::Transcript(x)) => after = Some(format!("ouviu {x:?}")),
                Ok(VoiceEvent::NoSpeech) => after = Some("nada depois".into()),
                _ => {}
            }
        }
        println!(
            "{n}: {} {}",
            if woke { "ATIVOU" } else { "não ativou" },
            after.unwrap_or_default()
        );
    }
}
