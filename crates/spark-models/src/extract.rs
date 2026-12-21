use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, BufReader};
use std::path::{Component, Path, PathBuf};

use tar::EntryType;

use crate::catalog::ModelSpec;
use crate::error::ModelError;

/// Extrai um `.tar.bz2` em `dest` removendo a pasta de topo de cada entrada.
///
/// Só são aceitos diretórios e arquivos regulares. Caminhos absolutos, com `..` ou com prefixo
/// de unidade são recusados antes de qualquer escrita daquela entrada, e links simbólicos ou
/// hardlinks também. `dest` deve ser uma pasta nova e vazia.
///
/// Os limites de `spec` (`max_entries`, `max_extracted_bytes`) são conferidos durante a leitura,
/// então um pacote que se expande além do previsto é cortado antes de encher o disco.
pub(crate) fn extract_tar_bz2(
    archive: &Path,
    dest: &Path,
    spec: &ModelSpec,
) -> Result<(), ModelError> {
    let reader = BufReader::new(File::open(archive)?);
    let mut tar = tar::Archive::new(bzip2::read::BzDecoder::new(reader));
    let mut entries_seen: u32 = 0;
    let mut bytes_written: u64 = 0;

    for entry in tar.entries()? {
        let mut entry = entry?;
        entries_seen = entries_seen.saturating_add(1);
        if entries_seen > spec.max_entries {
            return Err(ModelError::TooManyEntries {
                id: spec.id.to_string(),
                limit: spec.max_entries,
            });
        }
        let raw = entry.path()?.into_owned();
        let kind = entry.header().entry_type();

        if kind == EntryType::XGlobalHeader {
            continue;
        }
        let Some(rel) = strip_top_level(&raw)? else {
            continue;
        };
        let target = dest.join(&rel);

        match kind {
            EntryType::Directory => fs::create_dir_all(&target)?,
            EntryType::Regular | EntryType::Continuous => {
                let remaining = spec.max_extracted_bytes - bytes_written;
                if entry.size() > remaining {
                    return Err(extract_too_large(spec));
                }
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent)?;
                }
                let mut out = File::create(&target)?;
                // `take(remaining + 1)` detecta um cabeçalho que mente sobre o tamanho.
                let mut limited = io::Read::take(&mut entry, remaining.saturating_add(1));
                let copied = io::copy(&mut limited, &mut out)?;
                bytes_written += copied;
                if copied > remaining {
                    return Err(extract_too_large(spec));
                }
            }
            _ => {
                return Err(ModelError::UnsupportedEntry {
                    path: raw.display().to_string(),
                });
            }
        }
    }
    Ok(())
}

fn extract_too_large(spec: &ModelSpec) -> ModelError {
    ModelError::ExtractTooLarge {
        id: spec.id.to_string(),
        limit: spec.max_extracted_bytes,
    }
}

/// Valida o caminho de uma entrada e remove o primeiro componente.
///
/// Devolve `None` para a própria pasta de topo (ou `.`), que não gera nada no destino.
pub(crate) fn strip_top_level(path: &Path) -> Result<Option<PathBuf>, ModelError> {
    let mut parts: Vec<&OsStr> = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => parts.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(ModelError::UnsafePath {
                    path: path.display().to_string(),
                });
            }
        }
    }
    if parts.len() <= 1 {
        return Ok(None);
    }
    Ok(Some(parts[1..].iter().collect()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::{Entry, make_tar_bz2, raw_header, spec_for_tests};

    fn open_spec() -> ModelSpec {
        spec_for_tests("pkg", "https://example.invalid/pkg.tar.bz2", 0)
    }

    /// Extrai `entries` com `spec` e devolve o resultado; o `dest` fica em `tmp`.
    fn extract_with(
        entries: &[Entry],
        spec: &ModelSpec,
    ) -> (tempfile::TempDir, Result<(), ModelError>) {
        let tmp = tempfile::tempdir().unwrap();
        let archive = tmp.path().join("pkg.tar.bz2");
        make_tar_bz2(&archive, entries);
        let dest = tmp.path().join("out");
        fs::create_dir(&dest).unwrap();
        let result = extract_tar_bz2(&archive, &dest, spec);
        (tmp, result)
    }

    #[test]
    fn strip_removes_only_the_top_folder() {
        let rel = strip_top_level(Path::new("top/sub/tokens.txt")).unwrap();
        assert_eq!(rel, Some(PathBuf::from("sub").join("tokens.txt")));
        assert_eq!(strip_top_level(Path::new("top/")).unwrap(), None);
        assert_eq!(strip_top_level(Path::new("./top")).unwrap(), None);
    }

    #[test]
    fn strip_rejects_traversal_and_absolute_paths() {
        assert!(matches!(
            strip_top_level(Path::new("top/../evil.txt")),
            Err(ModelError::UnsafePath { .. })
        ));
        assert!(matches!(
            strip_top_level(Path::new("../evil.txt")),
            Err(ModelError::UnsafePath { .. })
        ));
        assert!(matches!(
            strip_top_level(Path::new("/etc/passwd")),
            Err(ModelError::UnsafePath { .. })
        ));
    }

    #[test]
    fn extract_strips_first_component_into_dest() {
        let tmp = tempfile::tempdir().unwrap();
        let archive = tmp.path().join("pkg.tar.bz2");
        make_tar_bz2(
            &archive,
            &[
                Entry::dir(b"top/"),
                Entry::file(b"top/a.onnx", b"AAA"),
                Entry::dir(b"top/sub/"),
                Entry::file(b"top/sub/tokens.txt", b"tok"),
            ],
        );
        let dest = tmp.path().join("out");
        fs::create_dir(&dest).unwrap();

        extract_tar_bz2(&archive, &dest, &open_spec()).unwrap();

        assert_eq!(fs::read(dest.join("a.onnx")).unwrap(), b"AAA");
        assert_eq!(
            fs::read(dest.join("sub").join("tokens.txt")).unwrap(),
            b"tok"
        );
        assert!(!dest.join("top").exists());
    }

    #[test]
    fn extract_rejects_traversal_without_writing_outside() {
        let tmp = tempfile::tempdir().unwrap();
        let archive = tmp.path().join("pkg.tar.bz2");
        make_tar_bz2(&archive, &[Entry::file(b"top/../../evil.txt", b"pwned")]);
        let dest = tmp.path().join("out");
        fs::create_dir(&dest).unwrap();

        let err = extract_tar_bz2(&archive, &dest, &open_spec()).unwrap_err();

        assert!(matches!(err, ModelError::UnsafePath { .. }), "{err:?}");
        assert!(!tmp.path().join("evil.txt").exists());
        assert!(!dest.parent().unwrap().join("evil.txt").exists());
    }

    #[test]
    fn extract_rejects_symlinks_and_hardlinks() {
        let tmp = tempfile::tempdir().unwrap();
        for kind in [EntryType::Symlink, EntryType::Link] {
            let archive = tmp.path().join(format!("{kind:?}.tar.bz2"));
            let mut header = raw_header(b"top/link", kind, 0);
            header.set_link_name("/etc/passwd").unwrap();
            header.set_cksum();
            make_tar_bz2(&archive, &[Entry::raw(header, Vec::new())]);
            let dest = tmp.path().join(format!("out-{kind:?}"));
            fs::create_dir(&dest).unwrap();

            let err = extract_tar_bz2(&archive, &dest, &open_spec()).unwrap_err();

            assert!(
                matches!(err, ModelError::UnsupportedEntry { .. }),
                "{kind:?}: {err:?}"
            );
            assert!(!dest.join("link").exists());
        }
    }

    #[test]
    fn extract_rejects_more_entries_than_limit() {
        let spec = ModelSpec {
            max_entries: 4,
            ..open_spec()
        };
        let entries = [
            Entry::dir(b"top/"),
            Entry::file(b"top/a", b"1"),
            Entry::file(b"top/b", b"2"),
            Entry::file(b"top/c", b"3"),
            Entry::file(b"top/d", b"4"),
        ];
        let (_tmp, result) = extract_with(&entries, &spec);
        assert!(
            matches!(result, Err(ModelError::TooManyEntries { limit: 4, .. })),
            "{result:?}"
        );
    }

    #[test]
    fn extract_accepts_exactly_max_entries() {
        let spec = ModelSpec {
            max_entries: 4,
            ..open_spec()
        };
        let entries = [
            Entry::dir(b"top/"),
            Entry::file(b"top/a", b"1"),
            Entry::file(b"top/b", b"2"),
            Entry::file(b"top/c", b"3"),
        ];
        let (_tmp, result) = extract_with(&entries, &spec);
        assert!(result.is_ok(), "{result:?}");
    }

    #[test]
    fn extract_rejects_total_bytes_over_limit() {
        let spec = ModelSpec {
            max_extracted_bytes: 100,
            ..open_spec()
        };
        let entries = [
            Entry::file(b"top/a", &[1; 60]),
            Entry::file(b"top/b", &[2; 60]),
        ];
        let (tmp, result) = extract_with(&entries, &spec);
        assert!(
            matches!(result, Err(ModelError::ExtractTooLarge { limit: 100, .. })),
            "{result:?}"
        );
        // Parou antes de gravar além do limite: no máximo 100 bytes no total.
        let written: u64 = walk_sizes(&tmp.path().join("out"));
        assert!(written <= 100, "gravou {written} bytes");
    }

    #[test]
    fn extract_accepts_total_exactly_at_limit() {
        let spec = ModelSpec {
            max_extracted_bytes: 100,
            ..open_spec()
        };
        let entries = [
            Entry::file(b"top/a", &[1; 50]),
            Entry::file(b"top/b", &[2; 50]),
        ];
        let (_tmp, result) = extract_with(&entries, &spec);
        assert!(result.is_ok(), "{result:?}");
    }

    #[test]
    fn extract_rejects_single_file_bigger_than_limit_before_writing_it() {
        let spec = ModelSpec {
            max_extracted_bytes: 10,
            ..open_spec()
        };
        let entries = [Entry::file(b"top/big", &[9; 11])];
        let (tmp, result) = extract_with(&entries, &spec);
        assert!(matches!(result, Err(ModelError::ExtractTooLarge { .. })));
        assert!(!tmp.path().join("out").join("big").exists());
    }

    fn walk_sizes(dir: &Path) -> u64 {
        let mut total = 0;
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            total += if path.is_dir() {
                walk_sizes(&path)
            } else {
                fs::metadata(&path).unwrap().len()
            };
        }
        total
    }
}
