//! Fluxo real do atualizador contra um servidor local: o plugin detecta a versão nova, baixa e valida a
//! assinatura minisign (e recusa um pacote adulterado). Para antes de instalar.
//!
//! Precisa de um cenário preparado: rode `npm run test:updater` (gera um par de chaves de TESTE temporário,
//! assina um "instalador" falso de versão 99.0.0 e executa este teste). Sem as variáveis abaixo, o teste
//! é ignorado.

use std::path::PathBuf;
use tauri::test::{mock_builder, mock_context, noop_assets};
use tauri_plugin_updater::UpdaterExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// Serve os arquivos de `dir` por HTTP (só GET, só para teste).
async fn serve(dir: PathBuf) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let dir = dir.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let path = req.split_whitespace().nth(1).unwrap_or("/");
                let name = path.trim_start_matches('/').split('?').next().unwrap_or("");
                let file = dir.join(name);
                let (head, body) = match std::fs::read(&file) {
                    // Os manifestos apontam para esta própria porta ({{PORT}}).
                    Ok(b) if !name.contains("..") && name.ends_with(".json") => (
                        "200 OK",
                        String::from_utf8_lossy(&b)
                            .replace("{{PORT}}", &port.to_string())
                            .into_bytes(),
                    ),
                    Ok(b) if !name.contains("..") => ("200 OK", b),
                    _ => ("404 Not Found", Vec::new()),
                };
                let resp = format!(
                    "HTTP/1.1 {head}\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.write_all(&body).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    port
}

fn app_with(pubkey: &str, endpoint: &str) -> tauri::App<tauri::test::MockRuntime> {
    let mut ctx = mock_context(noop_assets());
    ctx.package_info_mut().version = "0.1.1".parse().unwrap();
    ctx.config_mut().plugins.0.insert(
        "updater".into(),
        serde_json::json!({
            "pubkey": pubkey,
            "endpoints": [endpoint],
            "dangerousInsecureTransportProtocol": true,
            "windows": { "installMode": "passive" }
        }),
    );
    mock_builder()
        .plugin(tauri_plugin_updater::Builder::new().build())
        .build(ctx)
        .unwrap()
}

#[tokio::test]
#[ignore = "precisa do cenário de scripts/test-updater.mjs (SPARK_E2E_DIR)"]
async fn detects_downloads_and_verifies_signed_update() {
    let dir = PathBuf::from(std::env::var("SPARK_E2E_DIR").expect("SPARK_E2E_DIR"));
    let pubkey = std::fs::read_to_string(dir.join("test.key.pub")).unwrap();
    let installer = std::fs::read(dir.join("Spark_99.0.0_x64-setup.exe")).unwrap();
    let port = serve(dir.clone()).await;

    // Já na versão mais recente: nada a baixar (latest.json de 0.1.1).
    let app = app_with(
        pubkey.trim(),
        &format!("http://127.0.0.1:{port}/latest-same.json"),
    );
    let none = app.handle().updater().unwrap().check().await.unwrap();
    assert!(none.is_none(), "versão igual não é atualização");

    // Versão maior: detecta, baixa e valida.
    let app = app_with(
        pubkey.trim(),
        &format!("http://127.0.0.1:{port}/latest.json"),
    );
    let update = app
        .handle()
        .updater()
        .unwrap()
        .check()
        .await
        .unwrap()
        .expect("deveria haver atualização 99.0.0");
    assert_eq!(update.version, "99.0.0");
    assert_eq!(update.current_version, "0.1.1");
    let mut progress = 0usize;
    let bytes = update
        .download(|chunk, _| progress += chunk, || {})
        .await
        .expect("download + assinatura válidos");
    assert_eq!(bytes, installer);
    assert_eq!(progress, installer.len());

    // Pacote adulterado (assinatura de outro conteúdo): precisa ser recusado.
    let app = app_with(
        pubkey.trim(),
        &format!("http://127.0.0.1:{port}/latest-tampered.json"),
    );
    let bad = app
        .handle()
        .updater()
        .unwrap()
        .check()
        .await
        .unwrap()
        .expect("o manifesto adulterado ainda anuncia a versão");
    let err = bad.download(|_, _| {}, || {}).await;
    assert!(err.is_err(), "assinatura inválida não pode passar");

    // Chave pública diferente da usada na assinatura: também recusa.
    let other = std::fs::read_to_string(dir.join("other.key.pub")).unwrap();
    let app = app_with(
        other.trim(),
        &format!("http://127.0.0.1:{port}/latest.json"),
    );
    let up = app
        .handle()
        .updater()
        .unwrap()
        .check()
        .await
        .unwrap()
        .unwrap();
    assert!(up.download(|_, _| {}, || {}).await.is_err());
}
