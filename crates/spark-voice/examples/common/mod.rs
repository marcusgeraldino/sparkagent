//! Utilitários compartilhados pelos exemplos.
use std::path::PathBuf;

/// `SPARK_MODELS_DIR` > `%APPDATA%\com.spark.assistant\models` (se completo) > `target/models-dev`.
pub fn models_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("SPARK_MODELS_DIR") {
        return d.into();
    }
    let dev = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/models-dev");
    if let Some(app) = std::env::var_os("APPDATA") {
        let p = PathBuf::from(app)
            .join("com.spark.assistant")
            .join("models");
        if spark_voice::models::preflight(&p, spark_voice::models::DEFAULT_TTS).is_ok() {
            return p;
        }
    }
    dev
}
