//! Instalação atômica com rollback e recuperação.
//!
//! - Um lock por modelo (`<id>.lock`) impede duas instalações do mesmo id ao mesmo tempo.
//! - O download é montado em `<id>.partial-*/content`, validado e só então trocado por `<id>/`.
//! - Durante a troca, a instalação anterior é renomeada para `<id>.old`. Se o segundo rename
//!   falha, ela volta para `<id>/`. Se o processo morre no meio, [`recover`] faz isso na próxima
//!   execução.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::catalog::{Kind, ModelSpec, file_name_from_url, missing_files, model_dir};
use crate::error::ModelError;
use crate::extract::extract_tar_bz2;

/// Nome do arquivo baixado dentro da pasta parcial (antes de extrair ou mover).
pub(crate) const DOWNLOAD_NAME: &str = "download";
/// Pasta onde o conteúdo final é montado antes do rename.
const CONTENT_NAME: &str = "content";

/// Assinatura de `fs::rename`, injetável para testar falhas em cada passo da troca.
pub(crate) type RenameFn<'a> = dyn Fn(&Path, &Path) -> io::Result<()> + 'a;

/// Cria uma pasta `<id>.partial-<...>` nova dentro de `models_dir`.
pub(crate) fn new_partial_root(models_dir: &Path, id: &str) -> io::Result<PathBuf> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let root = models_dir.join(format!("{id}.partial-{}-{nanos:x}-{seq}", process::id()));
    fs::create_dir(&root)?;
    Ok(root)
}

/// Remove todas as sobras `<id>.partial-*`. Só deve ser chamado com o lock do modelo em mãos,
/// pois assim nenhum outro processo está usando essas pastas.
pub(crate) fn remove_partials(models_dir: &Path, id: &str) -> io::Result<()> {
    let prefix = format!("{id}.partial-");
    let entries = match fs::read_dir(models_dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with(&prefix) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
    Ok(())
}

/// Apaga a pasta parcial quando sai de escopo (falha de rede, cancelamento etc.).
pub(crate) struct PartialGuard(pub(crate) PathBuf);

impl Drop for PartialGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Pasta que guarda a instalação anterior durante a troca: `<models_dir>/<id>.old`.
pub(crate) fn backup_dir(models_dir: &Path, id: &str) -> PathBuf {
    models_dir.join(format!("{id}.old"))
}

/// Lock exclusivo de um modelo, arquivo `<models_dir>/<id>.lock`. Some ao sair de escopo.
#[derive(Debug)]
pub(crate) struct ModelLock {
    path: PathBuf,
}

impl Drop for ModelLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Obtém o lock do modelo. Um lock mais antigo que `stale_after` (de um processo que morreu) é
/// quebrado uma vez. Um lock recente significa instalação em andamento: erro `Locked`.
pub(crate) fn acquire_lock(
    models_dir: &Path,
    id: &str,
    stale_after: Duration,
) -> Result<ModelLock, ModelError> {
    let path = models_dir.join(format!("{id}.lock"));
    for attempt in 0..2 {
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                let _ = writeln!(file, "pid={}", process::id());
                return Ok(ModelLock { path });
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                let stale = attempt == 0 && lock_age(&path) >= stale_after;
                if !stale {
                    break;
                }
                let _ = fs::remove_file(&path);
            }
            Err(e) => return Err(e.into()),
        }
    }
    Err(ModelError::Locked {
        id: id.to_string(),
        lock: path,
    })
}

fn lock_age(path: &Path) -> Duration {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .unwrap_or_default()
}

/// Recupera uma troca interrompida por um crash. Deve rodar com o lock do modelo em mãos.
///
/// - `<id>.old` existe e `<id>/` não: a troca parou no meio; restaura a instalação anterior.
/// - `<id>.old` existe e `<id>/` existe: a troca terminou e o backup é só lixo; remove.
pub(crate) fn recover(models_dir: &Path, id: &str) -> io::Result<()> {
    let final_dir = model_dir(models_dir, id);
    let backup = backup_dir(models_dir, id);
    if !backup.exists() {
        return Ok(());
    }
    if final_dir.exists() {
        fs::remove_dir_all(&backup)
    } else {
        fs::rename(&backup, &final_dir)
    }
}

/// Troca `<models_dir>/<id>/` por `content`, com rollback.
///
/// 1. A instalação anterior (se existir) vai para `<id>.old`.
/// 2. `content` vai para `<id>/`.
/// 3. Se o passo 2 falha, a anterior é restaurada e o erro é devolvido.
/// 4. Se deu certo, o backup é removido.
pub(crate) fn swap_in(
    models_dir: &Path,
    id: &str,
    content: &Path,
    rename: &RenameFn<'_>,
) -> Result<PathBuf, ModelError> {
    let final_dir = model_dir(models_dir, id);
    let backup = backup_dir(models_dir, id);
    if backup.exists() {
        fs::remove_dir_all(&backup)?;
    }

    let had_previous = final_dir.exists();
    if had_previous {
        rename(&final_dir, &backup)?;
    }

    if let Err(err) = rename(content, &final_dir) {
        if had_previous {
            // Se a restauração também falhar, o backup fica e `recover` tenta na próxima execução.
            let _ = rename(&backup, &final_dir);
        }
        return Err(err.into());
    }

    if had_previous {
        let _ = fs::remove_dir_all(&backup);
    }
    Ok(final_dir)
}

/// Com o arquivo já baixado em `archive`, monta `<models_dir>/<id>/`.
///
/// Extrai (ou move, para `Kind::File`) para `root/content`, valida os `required_files` e só então
/// troca a pasta final com [`swap_in`]. Em caso de erro, `root` é apagada e `<id>/` fica como estava.
pub(crate) fn materialize(
    models_dir: &Path,
    spec: &ModelSpec,
    archive: &Path,
    root: &Path,
) -> Result<PathBuf, ModelError> {
    let result = materialize_inner(models_dir, spec, archive, root);
    if result.is_err() {
        let _ = fs::remove_dir_all(root);
    }
    result
}

fn plain_rename(from: &Path, to: &Path) -> io::Result<()> {
    fs::rename(from, to)
}

fn materialize_inner(
    models_dir: &Path,
    spec: &ModelSpec,
    archive: &Path,
    root: &Path,
) -> Result<PathBuf, ModelError> {
    let content = root.join(CONTENT_NAME);
    fs::create_dir(&content)?;

    match spec.kind {
        Kind::TarBz2 => extract_tar_bz2(archive, &content, spec)?,
        Kind::File => {
            let name = file_name_from_url(spec.url);
            fs::rename(archive, content.join(name))?;
        }
    }

    let missing = missing_files(&content, spec);
    if !missing.is_empty() {
        return Err(ModelError::MissingFiles {
            id: spec.id.to_string(),
            files: missing,
        });
    }

    let final_dir = swap_in(models_dir, spec.id, &content, &plain_rename)?;
    // A pasta parcial só tem restos agora. Falhar aqui não invalida o modelo já instalado.
    let _ = fs::remove_dir_all(root);
    Ok(final_dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::is_ready;
    use crate::test_util::{Entry, make_tar_bz2};
    use std::cell::Cell;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    const SPEC: ModelSpec = ModelSpec {
        id: "test-tar",
        url: "https://example.invalid/test-tar.tar.bz2",
        kind: Kind::TarBz2,
        size_hint_mb: 0,
        required_files: &["a.onnx", "sub/tokens.txt", "espeak-ng-data/"],
        sha256: None,
        max_download_bytes: u64::MAX,
        max_extracted_bytes: u64::MAX,
        max_entries: u32::MAX,
    };

    const FILE_SPEC: ModelSpec = ModelSpec {
        id: "test-file",
        url: "https://example.invalid/releases/silero.onnx?x=1",
        kind: Kind::File,
        size_hint_mb: 0,
        required_files: &["silero.onnx"],
        sha256: None,
        max_download_bytes: u64::MAX,
        max_extracted_bytes: u64::MAX,
        max_entries: u32::MAX,
    };

    const LONG_STALE: Duration = Duration::from_secs(3600);

    fn good_archive(dir: &Path) -> PathBuf {
        let archive = dir.join("good.tar.bz2");
        make_tar_bz2(
            &archive,
            &[
                Entry::dir(b"top/"),
                Entry::file(b"top/a.onnx", b"A"),
                Entry::dir(b"top/sub/"),
                Entry::file(b"top/sub/tokens.txt", b"t"),
                Entry::dir(b"top/espeak-ng-data/"),
                Entry::file(b"top/espeak-ng-data/x", b"x"),
            ],
        );
        archive
    }

    fn setup() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let models = tmp.path().join("models");
        fs::create_dir(&models).unwrap();
        (tmp, models)
    }

    fn write_dir_with(dir: &Path, file: &str, body: &[u8]) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join(file), body).unwrap();
    }

    #[test]
    fn materialize_installs_and_leaves_no_partial_folder() {
        let (tmp, models) = setup();
        let archive = good_archive(tmp.path());
        let root = new_partial_root(&models, SPEC.id).unwrap();

        let dir = materialize(&models, &SPEC, &archive, &root).unwrap();

        assert_eq!(dir, model_dir(&models, SPEC.id));
        assert!(is_ready(&models, &SPEC));
        assert!(!root.exists());
        let leftovers: Vec<_> = fs::read_dir(&models)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(leftovers, vec![SPEC.id.to_string()]);
    }

    #[test]
    fn failed_install_never_leaves_model_folder_half_built() {
        let (tmp, models) = setup();
        let archive = tmp.path().join("broken.tar.bz2");
        // Falta `sub/tokens.txt` e `espeak-ng-data/`.
        make_tar_bz2(
            &archive,
            &[Entry::dir(b"top/"), Entry::file(b"top/a.onnx", b"A")],
        );
        let root = new_partial_root(&models, SPEC.id).unwrap();

        let err = materialize(&models, &SPEC, &archive, &root).unwrap_err();

        match err {
            ModelError::MissingFiles { files, .. } => {
                assert_eq!(files, vec!["sub/tokens.txt", "espeak-ng-data/"]);
            }
            other => panic!("erro inesperado: {other:?}"),
        }
        assert!(!model_dir(&models, SPEC.id).exists());
        assert!(!root.exists());
        assert!(fs::read_dir(&models).unwrap().next().is_none());
    }

    #[test]
    fn failed_extraction_keeps_previous_good_install() {
        let (tmp, models) = setup();
        let good = good_archive(tmp.path());
        let root = new_partial_root(&models, SPEC.id).unwrap();
        materialize(&models, &SPEC, &good, &root).unwrap();

        let bad = tmp.path().join("bad.tar.bz2");
        fs::write(&bad, b"nao e um bz2").unwrap();
        let root = new_partial_root(&models, SPEC.id).unwrap();
        assert!(materialize(&models, &SPEC, &bad, &root).is_err());

        assert!(is_ready(&models, &SPEC));
        assert!(!root.exists());
        assert!(!backup_dir(&models, SPEC.id).exists());
    }

    #[test]
    fn replaces_incomplete_existing_folder_and_drops_backup() {
        let (tmp, models) = setup();
        write_dir_with(&model_dir(&models, SPEC.id), "lixo.txt", b"old");
        let archive = good_archive(tmp.path());
        let root = new_partial_root(&models, SPEC.id).unwrap();

        materialize(&models, &SPEC, &archive, &root).unwrap();

        assert!(is_ready(&models, &SPEC));
        assert!(!model_dir(&models, SPEC.id).join("lixo.txt").exists());
        assert!(!backup_dir(&models, SPEC.id).exists());
    }

    #[test]
    fn file_kind_moves_download_under_url_name() {
        let (tmp, models) = setup();
        let archive = tmp.path().join("download");
        fs::write(&archive, b"ONNX").unwrap();
        let root = new_partial_root(&models, FILE_SPEC.id).unwrap();

        let dir = materialize(&models, &FILE_SPEC, &archive, &root).unwrap();

        assert_eq!(fs::read(dir.join("silero.onnx")).unwrap(), b"ONNX");
        assert!(is_ready(&models, &FILE_SPEC));
    }

    #[test]
    fn swap_restores_previous_when_second_rename_fails() {
        let (tmp, models) = setup();
        write_dir_with(&model_dir(&models, "m"), "antigo.txt", b"antigo");
        write_dir_with(&tmp.path().join("content"), "novo.txt", b"novo");
        let calls = Cell::new(0);
        let rename = |from: &Path, to: &Path| {
            let n = calls.get();
            calls.set(n + 1);
            if n == 1 {
                Err(io::Error::other("falha simulada no segundo rename"))
            } else {
                fs::rename(from, to)
            }
        };

        let err = swap_in(&models, "m", &tmp.path().join("content"), &rename).unwrap_err();

        assert!(matches!(err, ModelError::Io(_)), "{err:?}");
        assert_eq!(
            fs::read(model_dir(&models, "m").join("antigo.txt")).unwrap(),
            b"antigo"
        );
        assert!(!model_dir(&models, "m").join("novo.txt").exists());
        assert!(!backup_dir(&models, "m").exists());
        assert!(tmp.path().join("content").join("novo.txt").exists());
    }

    #[test]
    fn swap_leaves_everything_alone_when_first_rename_fails() {
        let (tmp, models) = setup();
        write_dir_with(&model_dir(&models, "m"), "antigo.txt", b"antigo");
        write_dir_with(&tmp.path().join("content"), "novo.txt", b"novo");
        let rename = |_: &Path, _: &Path| Err(io::Error::other("falha simulada"));

        assert!(swap_in(&models, "m", &tmp.path().join("content"), &rename).is_err());

        assert!(model_dir(&models, "m").join("antigo.txt").exists());
        assert!(tmp.path().join("content").join("novo.txt").exists());
        assert!(!backup_dir(&models, "m").exists());
    }

    #[test]
    fn swap_success_replaces_and_removes_backup() {
        let (tmp, models) = setup();
        write_dir_with(&model_dir(&models, "m"), "antigo.txt", b"antigo");
        write_dir_with(&tmp.path().join("content"), "novo.txt", b"novo");

        swap_in(&models, "m", &tmp.path().join("content"), &plain_rename).unwrap();

        assert!(model_dir(&models, "m").join("novo.txt").exists());
        assert!(!model_dir(&models, "m").join("antigo.txt").exists());
        assert!(!backup_dir(&models, "m").exists());
    }

    #[test]
    fn interrupted_swap_is_recovered_on_next_run() {
        let (tmp, models) = setup();
        write_dir_with(&model_dir(&models, "m"), "antigo.txt", b"antigo");
        write_dir_with(&tmp.path().join("content"), "novo.txt", b"novo");
        // Simula um crash entre os dois renames: o segundo "panica" como um processo morto.
        let crash_on_second = |from: &Path, to: &Path| {
            static CALLS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if CALLS.fetch_add(1, Ordering::SeqCst) == 1 {
                panic!("crash simulado");
            }
            fs::rename(from, to)
        };
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            let _ = swap_in(&models, "m", &tmp.path().join("content"), &crash_on_second);
        }));
        assert!(outcome.is_err());
        // Estado pós-crash: destino ausente, backup presente.
        assert!(!model_dir(&models, "m").exists());
        assert!(backup_dir(&models, "m").exists());

        recover(&models, "m").unwrap();

        assert_eq!(
            fs::read(model_dir(&models, "m").join("antigo.txt")).unwrap(),
            b"antigo"
        );
        assert!(!backup_dir(&models, "m").exists());
    }

    #[test]
    fn recover_restores_backup_when_final_is_missing() {
        let (_tmp, models) = setup();
        write_dir_with(&backup_dir(&models, "m"), "antigo.txt", b"antigo");

        recover(&models, "m").unwrap();

        assert!(model_dir(&models, "m").join("antigo.txt").exists());
        assert!(!backup_dir(&models, "m").exists());
    }

    #[test]
    fn recover_drops_backup_when_final_is_present() {
        let (_tmp, models) = setup();
        write_dir_with(&backup_dir(&models, "m"), "antigo.txt", b"antigo");
        write_dir_with(&model_dir(&models, "m"), "novo.txt", b"novo");

        recover(&models, "m").unwrap();

        assert!(model_dir(&models, "m").join("novo.txt").exists());
        assert!(!model_dir(&models, "m").join("antigo.txt").exists());
        assert!(!backup_dir(&models, "m").exists());
    }

    #[test]
    fn recover_is_noop_without_backup() {
        let (_tmp, models) = setup();
        recover(&models, "m").unwrap();
        assert!(fs::read_dir(&models).unwrap().next().is_none());
    }

    #[test]
    fn lock_blocks_second_acquire_until_released() {
        let (_tmp, models) = setup();
        let first = acquire_lock(&models, "m", LONG_STALE).unwrap();

        let err = acquire_lock(&models, "m", LONG_STALE).unwrap_err();
        assert!(
            matches!(err, ModelError::Locked { ref id, .. } if id == "m"),
            "{err:?}"
        );

        // Outro modelo não é bloqueado por este lock.
        assert!(acquire_lock(&models, "outro", LONG_STALE).is_ok());

        drop(first);
        assert!(acquire_lock(&models, "m", LONG_STALE).is_ok());
    }

    #[test]
    fn stale_lock_from_dead_process_is_broken() {
        let (_tmp, models) = setup();
        let _leaked = acquire_lock(&models, "m", LONG_STALE).unwrap();
        std::mem::forget(_leaked); // simula um processo que morreu sem soltar o lock

        // Com `stale_after` zero, qualquer lock existente conta como abandonado.
        assert!(acquire_lock(&models, "m", Duration::ZERO).is_ok());
    }

    #[test]
    fn remove_partials_only_touches_that_model() {
        let (_tmp, models) = setup();
        let mine = new_partial_root(&models, SPEC.id).unwrap();
        let other = new_partial_root(&models, "outro").unwrap();

        remove_partials(&models, SPEC.id).unwrap();

        assert!(!mine.exists());
        assert!(other.exists());
    }

    #[test]
    fn guard_removes_partial_folder_on_drop() {
        let (_tmp, models) = setup();
        let root = new_partial_root(&models, SPEC.id).unwrap();
        fs::write(root.join(DOWNLOAD_NAME), b"parcial").unwrap();
        drop(PartialGuard(root.clone()));
        assert!(!root.exists());
    }
}
