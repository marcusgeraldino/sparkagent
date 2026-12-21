use std::path::Path;
use std::time::{Duration, Instant};

use reqwest::redirect::Policy;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncWriteExt, BufWriter};

use crate::Progress;
use crate::catalog::ModelSpec;
use crate::error::ModelError;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Tempo máximo sem receber nenhum byte antes de desistir.
const READ_TIMEOUT: Duration = Duration::from_secs(60);
/// Intervalo mínimo entre eventos de progresso (~10 por segundo).
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);
const MAX_REDIRECTS: usize = 10;

pub(crate) fn build_client() -> Result<reqwest::Client, ModelError> {
    reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(READ_TIMEOUT)
        .redirect(Policy::limited(MAX_REDIRECTS))
        .user_agent(concat!("spark-models/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(ModelError::Client)
}

/// Baixa `spec.url` para `dest` em streaming e devolve o sha256 (hex) do conteúdo.
pub(crate) async fn download(
    client: &reqwest::Client,
    spec: &ModelSpec,
    dest: &Path,
    on_progress: &mut impl FnMut(Progress),
) -> Result<String, ModelError> {
    let url = spec.url;
    let mut response = client
        .get(url)
        .send()
        .await
        .map_err(|source| ModelError::Network {
            url: url.to_string(),
            source,
        })?;

    let status = response.status();
    if !status.is_success() {
        return Err(ModelError::HttpStatus {
            url: url.to_string(),
            status: status.as_u16(),
        });
    }

    let total = response.content_length();
    if total.is_some_and(|len| len > spec.max_download_bytes) {
        return Err(ModelError::DownloadTooLarge {
            id: spec.id.to_string(),
            limit: spec.max_download_bytes,
        });
    }
    let emit = |downloaded: u64, on_progress: &mut dyn FnMut(Progress)| {
        on_progress(Progress {
            id: spec.id.to_string(),
            downloaded,
            total,
        });
    };

    let file = tokio::fs::File::create(dest).await?;
    let mut file = BufWriter::with_capacity(256 * 1024, file);
    let mut hasher = Sha256::new();
    let mut downloaded: u64 = 0;
    let mut last_emit = Instant::now();
    emit(0, on_progress);

    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|source| ModelError::Network {
            url: url.to_string(),
            source,
        })?
    {
        file.write_all(&chunk).await?;
        hasher.update(&chunk);
        downloaded += chunk.len() as u64;
        // Sem Content-Length, o limite é a única barreira contra encher o disco.
        if downloaded > spec.max_download_bytes {
            return Err(ModelError::DownloadTooLarge {
                id: spec.id.to_string(),
                limit: spec.max_download_bytes,
            });
        }
        if last_emit.elapsed() >= PROGRESS_INTERVAL {
            emit(downloaded, on_progress);
            last_emit = Instant::now();
        }
    }
    file.flush().await?;
    drop(file);

    if let Some(expected) = total
        && downloaded != expected
    {
        return Err(ModelError::Incomplete {
            url: url.to_string(),
            received: downloaded,
            expected,
        });
    }
    emit(downloaded, on_progress);

    Ok(hex(&hasher.finalize()))
}

/// Compara o sha256 baixado com o do catálogo, quando ele existe.
pub(crate) fn check_checksum(spec: &ModelSpec, actual: &str) -> Result<(), ModelError> {
    match spec.sha256 {
        Some(expected) if !expected.eq_ignore_ascii_case(actual) => Err(ModelError::Checksum {
            id: spec.id.to_string(),
            expected: expected.to_string(),
            actual: actual.to_string(),
        }),
        _ => Ok(()),
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::Kind;
    use crate::test_util::spec_for_tests;
    use tokio::io::AsyncReadExt;
    use tokio::net::TcpListener;

    const SPEC: ModelSpec = ModelSpec {
        id: "t",
        url: "https://example.invalid/t",
        kind: Kind::File,
        size_hint_mb: 0,
        required_files: &["t"],
        sha256: Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"),
        max_download_bytes: 1_000,
        max_extracted_bytes: 1_000,
        max_entries: 1,
    };

    /// Servidor HTTP local de uma resposta só (sem rede externa). `head` é enviado como está e
    /// depois o corpo em pedaços de 100 bytes, para simular respostas com ou sem Content-Length.
    async fn serve_once(head: &'static str, body: Vec<u8>) -> &'static str {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut req = [0u8; 4096];
                let _ = sock.read(&mut req).await;
                let _ = sock.write_all(head.as_bytes()).await;
                for piece in body.chunks(100) {
                    if sock.write_all(piece).await.is_err() {
                        break;
                    }
                }
                let _ = sock.shutdown().await;
            }
        });
        Box::leak(format!("http://{addr}/pacote.bin").into_boxed_str())
    }

    async fn run_download(
        url: &'static str,
        max: u64,
        dir: &std::path::Path,
    ) -> Result<String, ModelError> {
        let spec = spec_for_tests("net", url, max);
        let dest = dir.join("out");
        let client = build_client().unwrap();
        download(&client, &spec, &dest, &mut |_| {}).await
    }

    #[tokio::test]
    async fn download_rejects_declared_length_above_limit_before_reading() {
        let url = serve_once(
            "HTTP/1.1 200 OK\r\nContent-Length: 5000\r\nConnection: close\r\n\r\n",
            vec![7; 5000],
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let err = run_download(url, 1_000, dir.path()).await.unwrap_err();
        assert!(
            matches!(err, ModelError::DownloadTooLarge { limit: 1_000, .. }),
            "{err:?}"
        );
        // Recusado antes de criar o arquivo de destino.
        assert!(!dir.path().join("out").exists());
    }

    #[tokio::test]
    async fn download_aborts_without_content_length_when_stream_exceeds_limit() {
        let url = serve_once(
            "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n",
            vec![7; 10_000],
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let err = run_download(url, 1_000, dir.path()).await.unwrap_err();
        assert!(
            matches!(err, ModelError::DownloadTooLarge { limit: 1_000, .. }),
            "{err:?}"
        );
        // Parou logo após passar do limite; não continuou gravando o corpo inteiro.
        let written = std::fs::metadata(dir.path().join("out")).unwrap().len();
        assert!(written <= 1_100, "gravou {written} bytes");
    }

    #[tokio::test]
    async fn download_within_limit_returns_sha256_of_body() {
        let url = serve_once(
            "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n",
            b"abc".to_vec(),
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let sha = run_download(url, 1_000, dir.path()).await.unwrap();
        assert_eq!(
            sha,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[tokio::test]
    async fn download_accepts_body_exactly_at_limit() {
        let url = serve_once(
            "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n",
            vec![1; 1_000],
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        assert!(run_download(url, 1_000, dir.path()).await.is_ok());
    }

    #[test]
    fn checksum_accepts_match_and_rejects_mismatch() {
        // sha256("abc")
        assert!(
            check_checksum(
                &SPEC,
                "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD"
            )
            .is_ok()
        );
        let err = check_checksum(&SPEC, "00").unwrap_err();
        assert!(
            matches!(err, ModelError::Checksum { ref id, .. } if id == "t"),
            "{err:?}"
        );
    }

    #[test]
    fn checksum_skipped_when_catalog_has_no_hash() {
        let mut spec = SPEC;
        spec.sha256 = None;
        assert!(check_checksum(&spec, "qualquer").is_ok());
    }

    #[test]
    fn hex_is_lowercase_and_padded() {
        assert_eq!(hex(&[0x00, 0xab, 0x0f]), "00ab0f");
    }
}
