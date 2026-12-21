//! Carregamento dos modelos (sherpa-onnx) a partir de `<models_dir>/<id>/`.
//!
//! | id       | conteúdo                                                        |
//! |----------|-----------------------------------------------------------------|
//! | `kws-en` | sherpa-onnx-kws-zipformer-gigaspeech-3.3M (encoder/decoder/joiner int8, tokens.txt) |
//! | `vad`    | `silero_vad.onnx`                                               |
//! | `asr-pt` | NeMo parakeet-tdt-0.6b-v3 int8 (encoder/decoder/joiner `.int8.onnx`, tokens.txt) |
//! | `tts-pt` | vits-piper-pt_BR-faber-medium (`*.onnx`, tokens.txt, espeak-ng-data/) |

use std::path::{Path, PathBuf};

use sherpa_onnx::{
    GenerationConfig, KeywordSpotter, KeywordSpotterConfig, OfflineRecognizer,
    OfflineRecognizerConfig, OfflineTts, OfflineTtsConfig, SileroVadModelConfig, VadModelConfig,
    VoiceActivityDetector,
};

use crate::VoiceError;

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

/// Confere (barato, sem carregar) que as pastas/arquivos dos quatro modelos existem.
pub fn preflight(models_dir: &Path) -> Result<(), VoiceError> {
    let kws = require_dir(models_dir, "kws-en")?;
    for p in ["encoder", "decoder", "joiner"] {
        find_onnx(&kws, p)?;
    }
    require_file(&kws, "tokens.txt")?;
    require_file(&require_dir(models_dir, "vad")?, "silero_vad.onnx")?;
    let asr = require_dir(models_dir, "asr-pt")?;
    for p in ["encoder", "decoder", "joiner"] {
        find_onnx(&asr, p)?;
    }
    require_file(&asr, "tokens.txt")?;
    let tts = require_dir(models_dir, "tts-pt")?;
    find_onnx(&tts, "")?;
    require_file(&tts, "tokens.txt")?;
    Ok(())
}

// ---------------------------------------------------------------- KWS

/// Tokens BPE (do `bpe.model` do modelo KWS, gerados com sentencepiece) para variantes de "SPARK".
/// "SPARK" -> `▁SP AR K`; a pronúncia brasileira "Ispárk" costuma ser reconhecida como "ESPARK"/"ISPARK".
const SPARK_VARIANTS: &[&str] = &["▁SP AR K", "▁E S P AR K", "▁IS P AR K"];

/// Gera o conteúdo do arquivo de keywords do sherpa-onnx (`tokens :boost #threshold @nome`).
///
/// Para "SPARK" usa tokens BPE pré-computados (idênticos ao `text2token --tokens-type bpe`);
/// para outras palavras faz um casamento guloso mais-longo-primeiro contra `tokens.txt`
/// (aproximação do BPE: funciona, mas confira com `text2token` se mudar a palavra).
pub fn keywords_content(keyword: &str, tokens_txt: &str, boost: f32, threshold: f32) -> String {
    let kw = keyword.trim().to_uppercase();
    let variants: Vec<String> = if kw == "SPARK" {
        SPARK_VARIANTS.iter().map(|s| s.to_string()).collect()
    } else {
        vec![greedy_bpe(&kw, tokens_txt)]
    };
    variants
        .iter()
        .enumerate()
        .map(|(i, toks)| {
            // Variantes de pronúncia usam limiar um pouco mais alto (menos disparo à toa).
            let thr = if i == 0 { threshold } else { threshold * 1.2 };
            format!("{toks} :{boost} #{thr} @{kw}\n")
        })
        .collect()
}

fn greedy_bpe(word: &str, tokens_txt: &str) -> String {
    let vocab: std::collections::HashSet<&str> = tokens_txt
        .lines()
        .filter_map(|l| l.rsplit_once(' ').map(|(t, _)| t))
        .collect();
    let mut out = Vec::new();
    for (wi, w) in word.split_whitespace().enumerate() {
        let _ = wi;
        let chars: Vec<char> = w.chars().collect();
        let mut i = 0;
        let mut first = true;
        while i < chars.len() {
            let mut matched = None;
            for end in (i + 1..=chars.len()).rev() {
                let piece: String = chars[i..end].iter().collect();
                let cand = if first {
                    format!("▁{piece}")
                } else {
                    piece.clone()
                };
                if vocab.contains(cand.as_str()) {
                    matched = Some((cand, end));
                    break;
                }
            }
            match matched {
                Some((tok, end)) => {
                    out.push(tok);
                    i = end;
                }
                None => {
                    // sem token: pula o caractere
                    i += 1;
                }
            }
            first = false;
        }
    }
    out.join(" ")
}

pub fn load_kws(
    models_dir: &Path,
    keyword: &str,
    threshold: f32,
    boost: f32,
) -> Result<KeywordSpotter, VoiceError> {
    let dir = require_dir(models_dir, "kws-en")?;
    let tokens_txt = std::fs::read_to_string(require_file(&dir, "tokens.txt")?)
        .map_err(|e| VoiceError::ModelMissing(e.to_string()))?;
    load_kws_with(
        models_dir,
        &keywords_content(keyword, &tokens_txt, boost, threshold),
        threshold,
        boost,
    )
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
    c.model_config.transducer.encoder = Some(path_str(&find_onnx(&dir, "encoder")?));
    c.model_config.transducer.decoder = Some(path_str(&find_onnx(&dir, "decoder")?));
    c.model_config.transducer.joiner = Some(path_str(&find_onnx(&dir, "joiner")?));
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
}

impl Synthesizer {
    pub fn load(models_dir: &Path) -> Result<Self, VoiceError> {
        let dir = require_dir(models_dir, "tts-pt")?;
        let mut c = OfflineTtsConfig::default();
        c.model.vits.model = Some(path_str(&find_onnx(&dir, "")?));
        c.model.vits.tokens = Some(path_str(&require_file(&dir, "tokens.txt")?));
        let espeak = dir.join("espeak-ng-data");
        if espeak.is_dir() {
            c.model.vits.data_dir = Some(path_str(&espeak));
        }
        c.model.num_threads = 2;
        c.model.provider = Some("cpu".into());
        c.max_num_sentences = 1;
        let tts = OfflineTts::create(&c).ok_or_else(|| VoiceError::ModelLoad("tts-pt".into()))?;
        Ok(Self { tts })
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
        let cfg = GenerationConfig {
            speed: 1.0,
            silence_scale: 0.2,
            ..Default::default()
        };
        let audio = self.tts.generate_with_config(
            text,
            &cfg,
            Some(move |_: &[f32], _: f32| keep_going()),
        )?;
        if !keep_going_after(&audio) {
            return None;
        }
        Some(audio.samples().to_vec())
    }
}

fn keep_going_after(a: &sherpa_onnx::GeneratedAudio) -> bool {
    !a.samples().is_empty()
}
