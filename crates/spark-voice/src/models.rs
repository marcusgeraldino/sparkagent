//! Carregamento dos modelos (sherpa-onnx) a partir de `<models_dir>/<id>/`.
//!
//! | id       | conteúdo                                                        |
//! |----------|-----------------------------------------------------------------|
//! | `kws-en` | sherpa-onnx-kws-zipformer-zh-en-3M, fonemas ARPAbet (encoder/decoder/joiner, tokens.txt, en.phone) |
//! | `vad`    | `silero_vad.onnx`                                               |
//! | `asr-pt` | NeMo parakeet-tdt-0.6b-v3 int8 (encoder/decoder/joiner `.int8.onnx`, tokens.txt) |
//! | `tts-pt`, `tts-pt-*` | uma voz Piper pt_BR por pasta (`*.onnx`, tokens.txt, espeak-ng-data/) |

use std::path::{Path, PathBuf};

use sherpa_onnx::{
    GenerationConfig, KeywordSpotter, KeywordSpotterConfig, OfflineRecognizer,
    OfflineRecognizerConfig, OfflineTts, OfflineTtsConfig, SileroVadModelConfig, VadModelConfig,
    VoiceActivityDetector,
};

use crate::{VoiceError, phonemize};

fn path_str(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

fn require_dir(models_dir: &Path, id: &str) -> Result<PathBuf, VoiceError> {
    let dir = models_dir.join(id);
    if dir.is_dir() {
        Ok(dir)
    } else {
        Err(VoiceError::ModelMissing(format!(
            "modelo '{id}' não encontrado em {}",
            dir.display()
        )))
    }
}

/// Acha em `dir` o arquivo `.onnx` cujo nome começa com `prefix`, preferindo a versão int8.
fn find_onnx(dir: &Path, prefix: &str) -> Result<PathBuf, VoiceError> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| VoiceError::ModelMissing(format!("{}: {e}", dir.display())))?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            let n = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            n.starts_with(prefix) && n.ends_with(".onnx")
        })
        .collect();
    found.sort_by_key(|p| !p.to_string_lossy().contains(".int8."));
    found.into_iter().next().ok_or_else(|| {
        VoiceError::ModelMissing(format!(
            "arquivo '{prefix}*.onnx' ausente em {}",
            dir.display()
        ))
    })
}

fn require_file(dir: &Path, name: &str) -> Result<PathBuf, VoiceError> {
    let p = dir.join(name);
    if p.is_file() {
        Ok(p)
    } else {
        Err(VoiceError::ModelMissing(format!(
            "arquivo ausente: {}",
            p.display()
        )))
    }
}

/// Pasta da voz padrão.
pub const DEFAULT_TTS: &str = "tts-pt";

/// Confere (barato, sem carregar) que as pastas/arquivos dos quatro modelos existem. `tts`: pasta da voz.
pub fn preflight(models_dir: &Path, tts: &str) -> Result<(), VoiceError> {
    let kws = require_dir(models_dir, "kws-en")?;
    for p in [KWS_ENCODER, KWS_DECODER, KWS_JOINER] {
        find_onnx(&kws, p)?;
    }
    require_file(&kws, "tokens.txt")?;
    require_file(&kws, "en.phone")?;
    require_file(&require_dir(models_dir, "vad")?, "silero_vad.onnx")?;
    let asr = require_dir(models_dir, "asr-pt")?;
    for p in ["encoder", "decoder", "joiner"] {
        find_onnx(&asr, p)?;
    }
    require_file(&asr, "tokens.txt")?;
    let tts = require_dir(models_dir, tts)?;
    find_onnx(&tts, "")?;
    require_file(&tts, "tokens.txt")?;
    Ok(())
}

// ---------------------------------------------------------------- KWS

// O pacote traz blocos de 160 ms (chunk-8) e 320 ms (chunk-16). O de 160 ms responde antes e reconheceu
// mais gente nas gravações de teste. O nome completo evita misturar os dois (ou o modelo antigo).
const KWS_ENCODER: &str = "encoder-epoch-13-avg-2-chunk-8-";
const KWS_DECODER: &str = "decoder-epoch-13-avg-2-chunk-8-";
const KWS_JOINER: &str = "joiner-epoch-13-avg-2-chunk-8-";

/// Pronúncias de "SPARK" em fonemas ARPAbet. O brasileiro costuma engolir ou aspirar o R, e o modelo
/// ouve "spék"/"spók"; o "i" inicial de "ispárk" não atrapalha (grafias com ele nunca dispararam).
/// Calibrado com gravações reais de cinco pessoas (exemplo `kws_files`).
const SPARK_VARIANTS: &[&str] = &["S P AA1 R K", "S P AE1 K", "S P AA1 K"];

/// Gera o conteúdo do arquivo de keywords do sherpa-onnx (`tokens :boost #threshold @nome`).
///
/// "SPARK" usa as pronúncias acima; outras palavras são procuradas no léxico `en.phone` do modelo
/// (`PALAVRA F O N E M A S`). `None` se alguma palavra não estiver no léxico.
pub fn keywords_content(
    keyword: &str,
    lexicon: &str,
    boost: f32,
    threshold: f32,
) -> Option<String> {
    let kw = keyword.trim().to_uppercase();
    let variants: Vec<String> = if kw == "SPARK" {
        SPARK_VARIANTS.iter().map(|s| s.to_string()).collect()
    } else {
        let phones: Option<Vec<&str>> = kw
            .split_whitespace()
            .map(|w| {
                lexicon.lines().find_map(|l| {
                    let (word, phones) = l.split_once(char::is_whitespace)?;
                    (word == w).then_some(phones.trim())
                })
            })
            .collect();
        vec![phones.filter(|p| !p.is_empty())?.join(" ")]
    };
    // O nome (@) não pode ter espaço no formato do sherpa-onnx.
    let name = kw.replace(' ', "_");
    Some(
        variants
            .iter()
            .enumerate()
            .map(|(i, toks)| {
                // Variantes de pronúncia usam limiar um pouco mais alto (menos disparo à toa).
                let thr = if i == 0 { threshold } else { threshold * 1.2 };
                format!("{toks} :{boost} #{thr} @{name}\n")
            })
            .collect(),
    )
}

pub fn load_kws(
    models_dir: &Path,
    keyword: &str,
    threshold: f32,
    boost: f32,
) -> Result<KeywordSpotter, VoiceError> {
    let dir = require_dir(models_dir, "kws-en")?;
    let lexicon = std::fs::read_to_string(require_file(&dir, "en.phone")?)
        .map_err(|e| VoiceError::ModelMissing(e.to_string()))?;
    let keywords = keywords_content(keyword, &lexicon, boost, threshold).ok_or_else(|| {
        VoiceError::ModelLoad(format!("kws-en: pronúncia desconhecida para '{keyword}'"))
    })?;
    load_kws_with(models_dir, &keywords, threshold, boost)
}

/// Como [`load_kws`], mas com o conteúdo do arquivo de keywords já pronto (calibração/diagnóstico).
pub fn load_kws_with(
    models_dir: &Path,
    keywords: &str,
    threshold: f32,
    boost: f32,
) -> Result<KeywordSpotter, VoiceError> {
    let dir = require_dir(models_dir, "kws-en")?;
    let tokens = require_file(&dir, "tokens.txt")?;
    let mut c = KeywordSpotterConfig::default();
    c.model_config.transducer.encoder = Some(path_str(&find_onnx(&dir, KWS_ENCODER)?));
    c.model_config.transducer.decoder = Some(path_str(&find_onnx(&dir, KWS_DECODER)?));
    c.model_config.transducer.joiner = Some(path_str(&find_onnx(&dir, KWS_JOINER)?));
    c.model_config.tokens = Some(path_str(&tokens));
    c.model_config.num_threads = 1;
    c.model_config.provider = Some("cpu".into());
    c.keywords_threshold = threshold;
    c.keywords_score = boost;
    c.keywords_buf = Some(keywords.to_string());
    KeywordSpotter::create(&c).ok_or_else(|| VoiceError::ModelLoad("kws-en".into()))
}

// ---------------------------------------------------------------- VAD

pub fn load_vad(models_dir: &Path) -> Result<VoiceActivityDetector, VoiceError> {
    let dir = require_dir(models_dir, "vad")?;
    let model = require_file(&dir, "silero_vad.onnx")?;
    let cfg = VadModelConfig {
        silero_vad: SileroVadModelConfig {
            model: Some(path_str(&model)),
            threshold: 0.5,
            min_silence_duration: 0.1,
            min_speech_duration: 0.1,
            window_size: 512,
            max_speech_duration: 60.0,
        },
        sample_rate: 16_000,
        num_threads: 1,
        provider: Some("cpu".into()),
        ..Default::default()
    };
    VoiceActivityDetector::create(&cfg, 30.0).ok_or_else(|| VoiceError::ModelLoad("vad".into()))
}

// ---------------------------------------------------------------- ASR

/// Transcritor offline (parakeet-tdt-0.6b-v3, multilíngue incl. pt-BR).
pub struct Transcriber {
    rec: OfflineRecognizer,
}

impl Transcriber {
    pub fn load(models_dir: &Path) -> Result<Self, VoiceError> {
        let dir = require_dir(models_dir, "asr-pt")?;
        let mut c = OfflineRecognizerConfig::default();
        c.model_config.transducer.encoder = Some(path_str(&find_onnx(&dir, "encoder")?));
        c.model_config.transducer.decoder = Some(path_str(&find_onnx(&dir, "decoder")?));
        c.model_config.transducer.joiner = Some(path_str(&find_onnx(&dir, "joiner")?));
        c.model_config.tokens = Some(path_str(&require_file(&dir, "tokens.txt")?));
        c.model_config.model_type = Some("nemo_transducer".into());
        c.model_config.num_threads =
            std::thread::available_parallelism().map_or(4, |n| n.get().min(4)) as i32;
        c.model_config.provider = Some("cpu".into());
        c.decoding_method = Some("greedy_search".into());
        let rec =
            OfflineRecognizer::create(&c).ok_or_else(|| VoiceError::ModelLoad("asr-pt".into()))?;
        Ok(Self { rec })
    }

    /// Transcreve áudio mono f32 na taxa informada (o sherpa reamostra para 16 kHz).
    pub fn transcribe(&self, samples: &[f32], sample_rate: i32) -> String {
        let stream = self.rec.create_stream();
        stream.accept_waveform(sample_rate, samples);
        self.rec.decode(&stream);
        stream
            .get_result()
            .map(|r| r.text.trim().to_string())
            .unwrap_or_default()
    }
}

// ---------------------------------------------------------------- TTS

/// Sintetizador (Piper VITS pt-BR).
pub struct Synthesizer {
    tts: OfflineTts,
    /// Voz do espeak-ng que gera os fonemas (ex.: "pt-br"), lida do modelo.
    voice: String,
}

impl Synthesizer {
    /// Carrega a voz padrão.
    pub fn load(models_dir: &Path) -> Result<Self, VoiceError> {
        Self::load_voice(models_dir, DEFAULT_TTS)
    }

    /// Carrega a voz da pasta `<models_dir>/<id>/`. Leva até alguns segundos.
    pub fn load_voice(models_dir: &Path, id: &str) -> Result<Self, VoiceError> {
        let dir = require_dir(models_dir, id)?;
        let mut c = OfflineTtsConfig::default();
        c.model.vits.model = Some(path_str(&find_onnx(&dir, "")?));
        c.model.vits.tokens = Some(path_str(&require_file(&dir, "tokens.txt")?));
        phonemize::init(&dir.join("espeak-ng-data"))?;
        c.model.num_threads = 2;
        c.model.provider = Some("cpu".into());
        c.max_num_sentences = 1;
        let tts = OfflineTts::create(&c).ok_or_else(|| VoiceError::ModelLoad(id.into()))?;
        let voice = Some(tts.lang()).filter(|v| !v.is_empty());
        Ok(Self {
            tts,
            voice: voice.unwrap_or_else(|| "pt-br".into()),
        })
    }

    pub fn sample_rate(&self) -> i32 {
        self.tts.sample_rate()
    }

    /// Sintetiza uma frase. `keep_going` é consultado durante a geração; devolver `false` aborta.
    /// Retorna `None` se abortada ou se falhou.
    pub fn synthesize(
        &self,
        text: &str,
        keep_going: impl Fn() -> bool + 'static,
    ) -> Option<Vec<f32>> {
        let phonemes = phonemize::phonemize(text, &self.voice);
        if phonemes.is_empty() {
            return None;
        }
        let cfg = GenerationConfig {
            phoneme_codepoints: Some(phonemes),
            speed: 1.0,
            silence_scale: 0.2,
            ..Default::default()
        };
        let audio =
            self.tts
                .generate_with_config("", &cfg, Some(move |_: &[f32], _: f32| keep_going()))?;
        if !keep_going_after(&audio) {
            return None;
        }
        Some(audio.samples().to_vec())
    }
}

fn keep_going_after(a: &sherpa_onnx::GeneratedAudio) -> bool {
    !a.samples().is_empty()
}

#[cfg(test)]
mod tests {
    use super::keywords_content;

    const LEXICON: &str = "HEY HH EY1\nSPARKY S P AA1 R K IY0\n";

    #[test]
    fn spark_uses_the_calibrated_pronunciations() {
        let c = keywords_content(" spark ", "", 1.0, 0.25).unwrap();
        assert_eq!(c.lines().count(), 3);
        assert_eq!(c.lines().next(), Some("S P AA1 R K :1 #0.25 @SPARK"));
        assert!(c.lines().all(|l| l.ends_with("@SPARK")));
    }

    #[test]
    fn other_words_come_from_the_lexicon() {
        let c = keywords_content("Hey Sparky", LEXICON, 1.0, 0.25).unwrap();
        assert_eq!(c, "HH EY1 S P AA1 R K IY0 :1 #0.25 @HEY_SPARKY\n");
        assert_eq!(keywords_content("hey fulano", LEXICON, 1.0, 0.25), None);
        assert_eq!(keywords_content("  ", LEXICON, 1.0, 0.25), None);
    }
}
