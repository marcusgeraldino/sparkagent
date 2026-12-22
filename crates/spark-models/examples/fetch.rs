//! Baixa os modelos do catálogo para a pasta do Spark (ou para a pasta passada como argumento)
//! e lista o conteúdo de cada um.
//!
//! cargo run -p spark-models --example fetch [-- <models_dir> [id...]]
//! Sem ids: os modelos da primeira execução (só a voz padrão).

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use spark_models::{CATALOG, DEFAULT_VOICE, ensure_all_report, is_ready, model_dir};

fn default_models_dir() -> Result<PathBuf, Box<dyn std::error::Error>> {
    let appdata = std::env::var_os("APPDATA").ok_or("variável APPDATA não definida")?;
    Ok(PathBuf::from(appdata)
        .join("com.spark.assistant")
        .join("models"))
}

fn list_files(root: &Path, dir: &Path, out: &mut Vec<String>) -> io::Result<()> {
    let mut entries: Vec<_> = fs::read_dir(dir)?.collect::<Result<_, _>>()?;
    entries.sort_by_key(|e| e.path());
    for entry in entries {
        let path = entry.path();
        let rel = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .display()
            .to_string();
        if entry.file_type()?.is_dir() {
            out.push(format!("{rel}/"));
            list_files(root, &path, out)?;
        } else {
            let size = entry.metadata()?.len();
            out.push(format!("{rel} ({size} bytes)"));
        }
    }
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let models_dir = match std::env::args_os().nth(1) {
        Some(arg) => PathBuf::from(arg),
        None => default_models_dir()?,
    };
    println!("models_dir = {}", models_dir.display());

    let asked: Vec<String> = std::env::args().skip(2).collect();
    let ids: Vec<&str> = if asked.is_empty() {
        CATALOG
            .iter()
            .map(|s| s.id)
            .filter(|id| *id == DEFAULT_VOICE || spark_models::voice(id).is_none())
            .collect()
    } else {
        asked.iter().map(String::as_str).collect()
    };
    let reports = ensure_all_report(&models_dir, &ids, |p| {
        let total = p
            .total
            .map_or_else(|| "?".to_string(), |t| format!("{:.1}", t as f64 / 1e6));
        eprint!(
            "\r[{}] {:.1} / {} MB   ",
            p.id,
            p.downloaded as f64 / 1e6,
            total
        );
        let _ = io::stderr().flush();
    })
    .await?;
    eprintln!();

    for report in &reports {
        println!("\n== {} ==", report.id);
        println!("pasta: {}", report.path.display());
        println!("baixado nesta execução: {}", report.downloaded);
        if let Some(sha) = &report.archive_sha256 {
            println!("sha256 do arquivo baixado: {sha}");
        }
        let spec = spark_models::spec(&report.id).expect("id do catálogo");
        println!("is_ready: {}", is_ready(&models_dir, spec));
        let mut files = Vec::new();
        list_files(
            &model_dir(&models_dir, &report.id),
            &report.path,
            &mut files,
        )?;
        for line in files {
            println!("  {line}");
        }
    }
    Ok(())
}
