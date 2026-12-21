//! Geração de pacotes `.tar.bz2` para os testes (sem rede).

use std::fs::File;
use std::io::Write;
use std::path::Path;

use tar::EntryType;

use crate::catalog::{Kind, ModelSpec};

/// Spec de teste com limites folgados; use struct update para apertar um limite específico.
pub(crate) fn spec_for_tests(id: &'static str, url: &'static str, max_download: u64) -> ModelSpec {
    ModelSpec {
        id,
        url,
        kind: Kind::TarBz2,
        size_hint_mb: 0,
        required_files: &[],
        sha256: None,
        max_download_bytes: max_download,
        max_extracted_bytes: u64::MAX,
        max_entries: u32::MAX,
    }
}

pub(crate) struct Entry {
    header: tar::Header,
    data: Vec<u8>,
}

impl Entry {
    pub(crate) fn dir(name: &[u8]) -> Self {
        Self::raw(raw_header(name, EntryType::Directory, 0), Vec::new())
    }

    pub(crate) fn file(name: &[u8], data: &[u8]) -> Self {
        Self::raw(
            raw_header(name, EntryType::Regular, data.len() as u64),
            data.to_vec(),
        )
    }

    pub(crate) fn raw(header: tar::Header, data: Vec<u8>) -> Self {
        Self { header, data }
    }
}

/// Cabeçalho no formato antigo com o nome gravado byte a byte, para testar nomes "perigosos"
/// (como `..`) que as APIs de alto nível do crate `tar` poderiam recusar antes do teste.
pub(crate) fn raw_header(name: &[u8], kind: EntryType, size: u64) -> tar::Header {
    let mut header = tar::Header::new_old();
    header.as_old_mut().name[..name.len()].copy_from_slice(name);
    header.set_entry_type(kind);
    header.set_mode(0o644);
    header.set_size(size);
    header.set_cksum();
    header
}

pub(crate) fn make_tar_bz2(path: &Path, entries: &[Entry]) {
    let mut builder = tar::Builder::new(Vec::new());
    for entry in entries {
        builder
            .append(&entry.header, entry.data.as_slice())
            .expect("append");
    }
    let tar_bytes = builder.into_inner().expect("tar");

    let mut encoder = bzip2::write::BzEncoder::new(
        File::create(path).expect("create archive"),
        bzip2::Compression::default(),
    );
    encoder.write_all(&tar_bytes).expect("write bz2");
    encoder.finish().expect("finish bz2");
}
