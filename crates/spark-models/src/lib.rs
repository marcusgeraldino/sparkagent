//! spark-models — catálogo e download dos modelos de voz do Spark (Fase 1).
//!
//! Layout em disco (contrato com `spark-voice`): `<models_dir>/<id>/`, com os `required_files`
//! do modelo. O download vai para uma pasta `<id>.partial-*` irmã e só é renomeado depois de
//! validado, então `<id>/` nunca fica pela metade.
//!
//! Sem Tauri: quem chama decide onde fica `models_dir` (no Spark, `%APPDATA%\com.spark.assistant\models`).

mod catalog;
mod download;
mod error;
mod extract;
mod install;
#[cfg(test)]
mod test_util;

use std::path::{Path, PathBuf};
use std::time::Duration;

pub use catalog::{
    CATALOG, DEFAULT_VOICE, Kind, ModelSpec, VOICES, VoiceInfo, is_ready, model_dir, spec, voice,
};
pub use error::ModelError;

use install::PartialGuard;

/// Lock de um modelo mais antigo que isto é considerado abandonado (processo morto).
/// Um download legítimo mais longo que isso perderia o lock; ajuste se necessário.
const LOCK_STALE_AFTER: Duration = Duration::from_secs(2 * 60 * 60);

/// Apaga os locks deixados por um download interrompido (o Spark fechou no meio). Só na partida, com a
/// garantia de que nenhum outro processo está instalando modelos nesta pasta.
pub fn clear_abandoned_locks(models_dir: &Path) {
    for spec in CATALOG {
        let _ = std::fs::remove_file(models_dir.join(format!("{}.lock", spec.id)));
    }
}

/// Progresso de um download. Emitido no máximo ~10 vezes por segundo, mais uma vez ao final.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Progress {
    pub id: String,
    pub downloaded: u64,
    pub total: Option<u64>,
}

/// Resultado de [`ensure_report`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnsureReport {
    pub id: String,
    pub path: PathBuf,
    /// `false` quando o modelo já estava pronto e nada foi baixado.
    pub downloaded: bool,
    /// sha256 (hex) do arquivo baixado da URL, antes de extrair. `None` se não houve download.
    pub archive_sha256: Option<String>,
}

/// Garante que o modelo esteja instalado em `<models_dir>/<id>/` e devolve essa pasta.
pub async fn ensure(
    models_dir: &Path,
    spec: &ModelSpec,
    on_progress: impl FnMut(Progress) + Send,
) -> Result<PathBuf, ModelError> {
    ensure_report(models_dir, spec, on_progress)
        .await
        .map(|report| report.path)
}

/// Como [`ensure`], mas também informa se houve download e o sha256 do arquivo baixado.
pub async fn ensure_report(
    models_dir: &Path,
    spec: &ModelSpec,
    mut on_progress: impl FnMut(Progress) + Send,
) -> Result<EnsureReport, ModelError> {
    tokio::fs::create_dir_all(models_dir).await?;
    // Lock do modelo durante tudo (inclusive o download): outro processo não mexe neste id.
    let _lock = install::acquire_lock(models_dir, spec.id, LOCK_STALE_AFTER)?;
    // Termina uma troca interrompida antes de decidir se o modelo está pronto.
    install::recover(models_dir, spec.id)?;

    let final_dir = model_dir(models_dir, spec.id);
    if is_ready(models_dir, spec) {
        return Ok(EnsureReport {
            id: spec.id.to_string(),
            path: final_dir,
            downloaded: false,
            archive_sha256: None,
        });
    }

    install::remove_partials(models_dir, spec.id)?;

    let root = install::new_partial_root(models_dir, spec.id)?;
    let guard = PartialGuard(root.clone());
    let archive = root.join(install::DOWNLOAD_NAME);

    let client = download::build_client()?;
    let sha256 = download::download(&client, spec, &archive, &mut on_progress).await?;
    download::check_checksum(spec, &sha256)?;

    let models_dir_owned = models_dir.to_path_buf();
    let spec_owned = *spec;
    let path = tokio::task::spawn_blocking(move || {
        install::materialize(&models_dir_owned, &spec_owned, &archive, &root)
    })
    .await
    .map_err(|e| ModelError::Task(e.to_string()))??;
    drop(guard);

    Ok(EnsureReport {
        id: spec.id.to_string(),
        path,
        downloaded: true,
        archive_sha256: Some(sha256),
    })
}

/// Garante vários modelos em sequência. Para no primeiro erro; os já instalados continuam válidos.
/// Ids desconhecidos são recusados antes de qualquer download.
pub async fn ensure_all(
    models_dir: &Path,
    ids: &[&str],
    on_progress: impl FnMut(Progress) + Send,
) -> Result<(), ModelError> {
    ensure_all_report(models_dir, ids, on_progress)
        .await
        .map(|_| ())
}

/// Como [`ensure_all`], mas devolve um [`EnsureReport`] por modelo.
pub async fn ensure_all_report(
    models_dir: &Path,
    ids: &[&str],
    mut on_progress: impl FnMut(Progress) + Send,
) -> Result<Vec<EnsureReport>, ModelError> {
    let specs = ids
        .iter()
        .map(|id| {
            spec(id)
                .copied()
                .ok_or_else(|| ModelError::UnknownModel(id.to_string()))
        })
        .collect::<Result<Vec<ModelSpec>, ModelError>>()?;

    let mut reports = Vec::with_capacity(specs.len());
    for spec in &specs {
        reports.push(ensure_report(models_dir, spec, &mut on_progress).await?);
    }
    Ok(reports)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_ids_are_unique_and_findable() {
        for (i, s) in CATALOG.iter().enumerate() {
            assert!(
                CATALOG[..i].iter().all(|o| o.id != s.id),
                "id repetido: {}",
                s.id
            );
            assert_eq!(spec(s.id), Some(s));
            assert!(s.url.starts_with("https://"), "{}", s.url);
        }
        assert!(spec("nao-existe").is_none());
    }

    #[test]
    fn every_catalog_entry_is_checkable() {
        for s in CATALOG {
            assert!(!s.required_files.is_empty(), "{} sem required_files", s.id);
            let sha = s.sha256.unwrap_or_else(|| panic!("{} sem sha256", s.id));
            assert_eq!(sha.len(), 64, "{}", s.id);
            assert!(
                sha.bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            );
        }
    }

    #[test]
    fn every_voice_is_in_the_catalog() {
        assert_eq!(VOICES[0].id, DEFAULT_VOICE);
        for (i, v) in VOICES.iter().enumerate() {
            assert!(spec(v.id).is_some(), "{} fora do catálogo", v.id);
            assert!(VOICES[..i].iter().all(|o| o.id != v.id), "{}", v.id);
            assert_eq!(voice(v.id), Some(v));
        }
        // Nem todo modelo é uma voz.
        assert!(voice("vad").is_none());
    }

    #[test]
    fn abandoned_locks_are_cleared_without_touching_models() {
        let dir = tempfile::tempdir().unwrap();
        let lock = install::acquire_lock(dir.path(), "tts-pt-jeff", LOCK_STALE_AFTER).unwrap();
        std::mem::forget(lock); // o processo morreu no meio
        std::fs::create_dir(dir.path().join("tts-pt-jeff")).unwrap();
        clear_abandoned_locks(dir.path());
        assert!(install::acquire_lock(dir.path(), "tts-pt-jeff", LOCK_STALE_AFTER).is_ok());
        assert!(dir.path().join("tts-pt-jeff").is_dir());
    }

    #[test]
    fn model_without_required_files_is_never_ready() {
        let dir = tempfile::tempdir().unwrap();
        let s = ModelSpec {
            id: "vazio",
            url: "https://example.invalid/x.onnx",
            kind: Kind::File,
            size_hint_mb: 0,
            required_files: &[],
            sha256: None,
            max_download_bytes: u64::MAX,
            max_extracted_bytes: u64::MAX,
            max_entries: u32::MAX,
        };
        std::fs::create_dir_all(model_dir(dir.path(), s.id)).unwrap();
        assert!(!is_ready(dir.path(), &s));
    }

    #[test]
    fn folder_requirements_end_with_slash() {
        let dir = tempfile::tempdir().unwrap();
        let s = ModelSpec {
            id: "pastas",
            url: "https://example.invalid/x.onnx",
            kind: Kind::File,
            size_hint_mb: 0,
            required_files: &["m.onnx", "espeak-ng-data/"],
            sha256: None,
            max_download_bytes: u64::MAX,
            max_extracted_bytes: u64::MAX,
            max_entries: u32::MAX,
        };
        let base = model_dir(dir.path(), s.id);
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(base.join("m.onnx"), b"x").unwrap();
        assert!(!is_ready(dir.path(), &s));
        std::fs::create_dir(base.join("espeak-ng-data")).unwrap();
        assert!(is_ready(dir.path(), &s));
    }

    #[tokio::test]
    async fn unknown_id_fails_before_any_download() {
        let dir = tempfile::tempdir().unwrap();
        let err = ensure_all(dir.path(), &["vad", "nao-existe"], |_| {})
            .await
            .unwrap_err();
        assert!(matches!(err, ModelError::UnknownModel(ref id) if id == "nao-existe"));
        assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
    }
}
