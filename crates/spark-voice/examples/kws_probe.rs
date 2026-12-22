//! Ferramenta de calibração do KWS: sintetiza frases com o TTS pt-BR (positivas e negativas) e
//! mostra quais disparam para cada combinação limiar/boost. Uso: cargo run -p spark-voice --release --example kws_probe
mod common;
use spark_voice::{Synthesizer, models};

fn run(kws: &sherpa_onnx::KeywordSpotter, audio: &[f32], rate: i32) -> bool {
    let st = kws.create_stream();
    let pad = vec![0.0f32; rate as usize / 2];
    st.accept_waveform(rate, &pad);
    st.accept_waveform(rate, audio);
    st.accept_waveform(rate, &pad);
    st.input_finished();
    let mut hit = false;
    while kws.is_ready(&st) {
        kws.decode(&st);
        if kws.get_result(&st).is_some_and(|r| !r.keyword.is_empty()) {
            hit = true;
            kws.reset(&st);
        }
    }
    hit
}

fn main() {
    let dir = common::models_dir();
    // SPARK_PROBE_TTS: pasta com `tts-pt/` alternativo (ex.: voz em inglês) para simular outra pronúncia.
    let tts_dir = std::env::var_os("SPARK_PROBE_TTS").map_or(dir.clone(), Into::into);
    let tts = Synthesizer::load(&tts_dir).expect("tts");
    // SPARK_PROBE_VARIANTS: pronúncias em fonemas separadas por ';' (padrão: as do crate)
    let variants = std::env::var("SPARK_PROBE_VARIANTS").ok();
    let pos = [
        "Spark",
        "Ispárk",
        "Spárk",
        "Esparque",
        "Ei Spark",
        "Spark, abre a calculadora",
        "Ispark, que horas são?",
        "Oi Spark, tudo bem?",
        "Ispárki",
        "Spark Spark",
    ];
    let neg = [
        "O parque está lindo hoje",
        "Esse carro é muito rápido",
        "Faça uma marca no papel",
        "Abre a calculadora por favor",
        "Qual é a previsão do tempo para amanhã?",
        "Espaço para estacionar",
        "A faísca saltou do fogo",
        "Isso é park e ride",
        "Quero uma pizza de calabresa com borda",
        "Sparkle",
        "Ele disse que vai espalhar a notícia",
        "Sparta",
        "Espere um pouco",
        "Aumenta o volume em dez por cento",
        "Ligue para o parque de diversões",
        "Mark Zuckerberg falou no evento",
        "Spa e clube",
        "Cuidado com a faca",
        "Escuta aqui, preciso de ajuda",
        "Isabel comprou um parque novo",
    ];
    let render = |ts: &[&str]| -> Vec<Vec<f32>> {
        ts.iter()
            .map(|t| tts.synthesize(t, || true).unwrap())
            .collect()
    };
    let (pa, na) = (render(&pos), render(&neg));
    let rate = tts.sample_rate();
    for boost in [1.0f32, 1.5, 2.0, 3.0] {
        for thr in [0.1f32, 0.15, 0.25, 0.35, 0.5] {
            let kws = match &variants {
                Some(v) => {
                    let body: String = v
                        .split(';')
                        .map(|t| format!("{t} :{boost} #{thr} @SPARK\n"))
                        .collect();
                    models::load_kws_with(&dir, &body, thr, boost).expect("kws")
                }
                None => models::load_kws(&dir, "SPARK", thr, boost).expect("kws"),
            };
            let p: Vec<bool> = pa.iter().map(|a| run(&kws, a, rate)).collect();
            let n: Vec<usize> = na
                .iter()
                .enumerate()
                .filter(|(_, a)| run(&kws, a, rate))
                .map(|(i, _)| i)
                .collect();
            println!(
                "boost {boost:.1} thr {thr:.2}: positivos {}/{} {:?}  falsos {}/{} {:?}",
                p.iter().filter(|x| **x).count(),
                p.len(),
                p.iter()
                    .map(|x| if *x { '1' } else { '0' })
                    .collect::<String>(),
                n.len(),
                na.len(),
                n.iter().map(|i| neg[*i]).collect::<Vec<_>>()
            );
        }
    }
}
