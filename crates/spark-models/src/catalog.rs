use std::path::{Path, PathBuf};

/// Como o download vira arquivos em disco.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Arquivo `.tar.bz2`: a pasta de topo é removida e o conteúdo vai direto em `<models>/<id>/`.
    TarBz2,
    /// Arquivo solto: vai para `<models>/<id>/<nome do arquivo da URL>`.
    File,
}

/// Um modelo do catálogo.
///
/// `required_files` são caminhos relativos a `<models>/<id>/`. Um caminho terminado em `/`
/// precisa ser uma pasta; os demais precisam ser arquivos. Um modelo sem `required_files`
/// nunca é considerado pronto.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelSpec {
    pub id: &'static str,
    pub url: &'static str,
    pub kind: Kind,
    pub size_hint_mb: u32,
    pub required_files: &'static [&'static str],
    /// sha256 (hex, minúsculo) do arquivo baixado da URL, antes de extrair.
    pub sha256: Option<&'static str>,
    /// Teto de bytes baixados da URL. Passou disso, o download é abortado.
    pub max_download_bytes: u64,
    /// Teto de bytes gravados ao extrair um `.tar.bz2`. Não se aplica a `Kind::File`.
    pub max_extracted_bytes: u64,
    /// Teto de entradas (arquivos e pastas, incluindo a pasta de topo) de um `.tar.bz2`.
    pub max_entries: u32,
}

/// Modelos usados pelo Spark (sherpa-onnx).
pub const CATALOG: &[ModelSpec] = &[
    ModelSpec {
        id: "kws-en",
        url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/kws-models/sherpa-onnx-kws-zipformer-zh-en-3M-2025-12-20.tar.bz2",
        kind: Kind::TarBz2,
        size_hint_mb: 31,
        required_files: &[
            "encoder-epoch-13-avg-2-chunk-8-left-64.int8.onnx",
            "decoder-epoch-13-avg-2-chunk-8-left-64.onnx",
            "joiner-epoch-13-avg-2-chunk-8-left-64.int8.onnx",
            "tokens.txt",
            "en.phone",
        ],
        sha256: Some("68447f4fbc67e70eee3a93961f36e81e98f47aef73ce7e7ca00885c6cd3616a6"),
        max_download_bytes: 39_500_000,
        max_extracted_bytes: 49_000_000,
        max_entries: 32,
    },
    ModelSpec {
        id: "vad",
        url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/silero_vad.onnx",
        kind: Kind::File,
        size_hint_mb: 1,
        required_files: &["silero_vad.onnx"],
        sha256: Some("9e2449e1087496d8d4caba907f23e0bd3f78d91fa552479bb9c23ac09cbb1fd6"),
        max_download_bytes: 780_000,
        max_extracted_bytes: 780_000,
        max_entries: 1,
    },
    ModelSpec {
        id: "asr-pt",
        url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8.tar.bz2",
        kind: Kind::TarBz2,
        size_hint_mb: 488,
        required_files: &[
            "encoder.int8.onnx",
            "decoder.int8.onnx",
            "joiner.int8.onnx",
            "tokens.txt",
        ],
        sha256: Some("a2bc508667e1016024d4a335627c1f3d866a0b9e70a2279fed299b18e756e3d1"),
        max_download_bytes: 586_000_000,
        max_extracted_bytes: 807_000_000,
        max_entries: 15,
    },
    ModelSpec {
        id: "tts-pt",
        url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models/vits-piper-pt_BR-faber-medium.tar.bz2",
        kind: Kind::TarBz2,
        size_hint_mb: 67,
        required_files: &["pt_BR-faber-medium.onnx", "tokens.txt", "espeak-ng-data/"],
        sha256: Some("7add3f923ad6bc25ca8a192805fd1a64d1b3893e4611c4a9719545a825039a83"),
        max_download_bytes: 80_700_000,
        max_extracted_bytes: 97_500_000,
        max_entries: 480,
    },
    ModelSpec {
        id: "tts-pt-cadu",
        url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models/vits-piper-pt_BR-cadu-medium.tar.bz2",
        kind: Kind::TarBz2,
        size_hint_mb: 67,
        required_files: &["pt_BR-cadu-medium.onnx", "tokens.txt", "espeak-ng-data/"],
        sha256: Some("aba78157d4b89acc17ddef15a70f4b2474f4c189d4de6035002ac7fec9d5d303"),
        max_download_bytes: 80_700_000,
        max_extracted_bytes: 97_500_000,
        max_entries: 480,
    },
    ModelSpec {
        id: "tts-pt-jeff",
        url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models/vits-piper-pt_BR-jeff-medium.tar.bz2",
        kind: Kind::TarBz2,
        size_hint_mb: 67,
        required_files: &["pt_BR-jeff-medium.onnx", "tokens.txt", "espeak-ng-data/"],
        sha256: Some("da4c870fc7b20600c74261b3e1dd1c816da2ce063e18c46e1f2cd86dea88f3f0"),
        max_download_bytes: 80_700_000,
        max_extracted_bytes: 97_500_000,
        max_entries: 480,
    },
    ModelSpec {
        id: "tts-pt-dii",
        url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models/vits-piper-pt_BR-dii-high.tar.bz2",
        kind: Kind::TarBz2,
        size_hint_mb: 67,
        required_files: &["pt_BR-dii-high.onnx", "tokens.txt", "espeak-ng-data/"],
        sha256: Some("76bdf009bb29e69b12336de833d0d219ffa558f4281330eb141e4a0569c108a2"),
        max_download_bytes: 80_700_000,
        max_extracted_bytes: 97_500_000,
        max_entries: 480,
    },
    ModelSpec {
        id: "tts-pt-miro",
        url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models/vits-piper-pt_BR-miro-high.tar.bz2",
        kind: Kind::TarBz2,
        size_hint_mb: 67,
        required_files: &["pt_BR-miro-high.onnx", "tokens.txt", "espeak-ng-data/"],
        sha256: Some("7f30d1c3421362a60381807543aeafd7e1cd0acbcb92c349a29908526c6f4e6f"),
        max_download_bytes: 80_700_000,
        max_extracted_bytes: 97_500_000,
        max_entries: 480,
    },
];

/// Uma voz que o usuário pode escolher. `id` é o do modelo no [`CATALOG`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VoiceInfo {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
}

/// Voz de quem não escolheu nenhuma: a única baixada na primeira execução.
pub const DEFAULT_VOICE: &str = "tts-pt";

/// Vozes oferecidas, na ordem da interface. Só a escolhida é baixada (licenças em `docs/LICENSES-MODELS.md`).
pub const VOICES: &[VoiceInfo] = &[
    VoiceInfo {
        id: DEFAULT_VOICE,
        name: "Faber",
        description: "Masculina. A voz padrão do Spark.",
    },
    VoiceInfo {
        id: "tts-pt-cadu",
        name: "Cadu",
        description: "Masculina.",
    },
    VoiceInfo {
        id: "tts-pt-jeff",
        name: "Jeff",
        description: "Masculina.",
    },
    VoiceInfo {
        id: "tts-pt-dii",
        name: "Dii",
        description: "Feminina. Licença só para uso não comercial.",
    },
    VoiceInfo {
        id: "tts-pt-miro",
        name: "Miro",
        description: "Masculina. Licença só para uso não comercial.",
    },
];

/// Procura uma voz pelo id do modelo.
pub fn voice(id: &str) -> Option<&'static VoiceInfo> {
    VOICES.iter().find(|v| v.id == id)
}

/// Procura um modelo pelo id.
pub fn spec(id: &str) -> Option<&'static ModelSpec> {
    CATALOG.iter().find(|s| s.id == id)
}

/// Pasta final de um modelo: `<models_dir>/<id>`.
pub fn model_dir(models_dir: &Path, id: &str) -> PathBuf {
    models_dir.join(id)
}

/// `true` quando todos os `required_files` existem em `<models_dir>/<id>/`.
pub fn is_ready(models_dir: &Path, spec: &ModelSpec) -> bool {
    let dir = model_dir(models_dir, spec.id);
    !spec.required_files.is_empty() && missing_files(&dir, spec).is_empty()
}

/// Lista os `required_files` que não existem dentro de `dir`.
pub(crate) fn missing_files(dir: &Path, spec: &ModelSpec) -> Vec<String> {
    spec.required_files
        .iter()
        .filter(|rel| !required_present(dir, rel))
        .map(|rel| rel.to_string())
        .collect()
}

fn required_present(dir: &Path, rel: &str) -> bool {
    match rel.strip_suffix('/') {
        Some(folder) => dir.join(folder).is_dir(),
        None => dir.join(rel).is_file(),
    }
}

/// Nome do arquivo de uma URL (sem query string).
pub(crate) fn file_name_from_url(url: &str) -> &str {
    let path = url.split('?').next().unwrap_or(url);
    path.rsplit('/').next().unwrap_or(path)
}
