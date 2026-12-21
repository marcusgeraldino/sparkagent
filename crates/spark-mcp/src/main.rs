//! spark-mcp: servidor MCP via stdio. stdout é o protocolo; logs só em stderr.

mod confirm;
mod logic;
mod server;
mod sys;

use rmcp::{ServiceExt, transport::stdio};

#[tokio::main]
async fn main() {
    eprintln!("spark-mcp {} iniciando", env!("CARGO_PKG_VERSION"));
    let servico = match server::Spark::new().serve(stdio()).await {
        Ok(s) => s,
        Err(e) => {
            eprintln!("spark-mcp: falha ao iniciar: {e}");
            std::process::exit(1);
        }
    };
    if let Err(e) = servico.waiting().await {
        eprintln!("spark-mcp: erro: {e}");
        std::process::exit(1);
    }
}
