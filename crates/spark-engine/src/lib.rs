//! Motores de IA do Spark sob um contrato só. Sem Tauri: testável sozinho (`cargo test -p spark-engine`).
//!
//! Um [`Worker`] é uma conversa aberta com um motor. Quem o usa manda mensagens por [`Io::send`], pede a
//! interrupção por [`Io::interrupt`] e lê [`Event`]s de [`Io::rx`]. Regras que TODO motor cumpre:
//!
//! 1. `Event::Init` sai uma vez, quando a sessão está pronta para a primeira mensagem (o Claude é a exceção:
//!    ver [`Worker::warm_up`]).
//! 2. Cada `send` termina em exatamente um `Event::Result`, inclusive depois de `interrupt` (aí o conteúdo é
//!    ignorado). Depois de um `Result` a mesma sessão aceita outro `send`, com o contexto anterior.
//! 3. `Event::Failed` = o motor não serve mais; nada sai depois dele. O canal fechado significa o mesmo.
//! 4. Ferramentas do `spark-mcp` saem com o nome canônico `mcp__spark__<ferramenta>`. Pesquisa na web sai como
//!    `WebSearch` e leitura de página como `WebFetch`. QUALQUER outra ferramenta que o motor use sai como
//!    `WebFetch`: o núcleo trata o conteúdo dela como não confiável.
//! 5. Para cada uso de ferramenta: um `ToolStart(nome)` e um `ToolCalls([(nome, entrada completa)])`, uma vez
//!    cada, ANTES de a ferramenta executar sempre que o protocolo permitir. A `entrada` é a crua do modelo: o
//!    núcleo a compara com a que o `spark-mcp` recebeu. Na dúvida, não emitir (o núcleo pergunta ao usuário).
//! 6. O motor só pode usar as ferramentas do `spark-mcp` e pesquisa/leitura da web. Shell, arquivos, subagentes
//!    e servidores MCP do usuário ficam desligados ou negados.
//! 7. Tokens, chaves e conteúdo de conversa nunca vão para o log nem para a linha de comando.

pub mod acp;
pub mod claude;
pub mod codex;
pub mod job;
pub mod launcher;
pub mod openrouter;
pub mod proc;

use launcher::{Cli, Launcher};
use proc::Proc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::process::ChildStdin;
use tokio::sync::mpsc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Claude,
    Codex,
    OpenCode,
    Antigravity,
    OpenRouter,
}

impl Provider {
    pub const ALL: [Provider; 5] = [
        Provider::Claude,
        Provider::Codex,
        Provider::OpenCode,
        Provider::Antigravity,
        Provider::OpenRouter,
    ];

    /// Id estável, igual ao do JSON.
    pub fn id(self) -> &'static str {
        match self {
            Provider::Claude => "claude",
            Provider::Codex => "codex",
            Provider::OpenCode => "opencode",
            Provider::Antigravity => "antigravity",
            Provider::OpenRouter => "openrouter",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.id() == id)
    }

    /// Nome para a interface.
    pub fn name(self) -> &'static str {
        match self {
            Provider::Claude => "Claude Code",
            Provider::Codex => "Codex",
            Provider::OpenCode => "OpenCode",
            Provider::Antigravity => "Antigravity",
            Provider::OpenRouter => "OpenRouter",
        }
    }

    /// O CLI por trás do motor; `None` = API.
    pub fn cli(self) -> Option<&'static Cli> {
        match self {
            Provider::Claude => Some(&launcher::CLAUDE),
            Provider::Codex => Some(&launcher::CODEX),
            Provider::OpenCode => Some(&launcher::OPENCODE),
            Provider::Antigravity => Some(&launcher::ANTIGRAVITY),
            Provider::OpenRouter => None,
        }
    }

    /// Modelo usado sem escolha do usuário; vazio = o padrão do próprio motor.
    pub fn default_model(self) -> &'static str {
        match self {
            Provider::Claude => "haiku",
            Provider::OpenRouter => "openrouter/auto",
            _ => "",
        }
    }

    /// Vale manter um segundo worker aquecido? Só onde o custo em memória é aceitável.
    pub fn keeps_spare(self) -> bool {
        matches!(self, Provider::Claude | Provider::OpenRouter)
    }
}

/// Texto que não aparece em `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(pub String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(…)")
    }
}

/// Como subir o `spark-mcp` deste worker (stdio).
#[derive(Debug, Clone)]
pub struct McpServer {
    pub command: PathBuf,
    /// Ambiente do canal de confirmação (leva o token do worker).
    pub env: Vec<(String, Secret)>,
}

#[derive(Debug, Clone)]
pub struct Api {
    /// Sem barra no fim. Os testes apontam para um servidor local.
    pub base_url: String,
    pub key: Secret,
}

#[derive(Debug, Clone)]
pub struct SpawnSpec {
    pub provider: Provider,
    /// Obrigatório para os CLIs; `None` para API.
    pub launcher: Option<Launcher>,
    /// Vazio = o padrão do motor.
    pub model: String,
    pub system_prompt: String,
    pub mcp: Option<McpServer>,
    /// Obrigatório para API; `None` para CLI.
    pub api: Option<Api>,
}

/// Resultado final de um turno.
#[derive(Debug, Clone, PartialEq)]
pub struct TurnResult {
    pub ok: bool,
    /// Texto final (`ok`) ou mensagem de erro legível em português (`!ok`; a sessão segue utilizável).
    pub text: String,
    pub duration_ms: Option<u64>,
}

/// O que um motor conta ao núcleo.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Init,
    Delta(String),
    ToolStart(String),
    /// Usos de ferramenta com a entrada completa.
    ToolCalls(Vec<(String, Value)>),
    Result(TurnResult),
    /// O motor não serve mais (motivo legível em português).
    Failed(String),
    Other,
}

/// Pedido ao driver de um motor que não é o Claude.
#[derive(Debug)]
pub enum Command {
    Send(String),
    Interrupt,
}

pub enum Input {
    /// Claude: JSON por linha direto no stdin.
    Claude(ChildStdin),
    /// Demais: uma tarefa (driver) traduz os pedidos para o protocolo do motor.
    Driver(mpsc::UnboundedSender<Command>),
}

pub struct Io {
    pub input: Input,
    pub rx: mpsc::UnboundedReceiver<Event>,
}

impl Io {
    /// Envia uma mensagem de usuário.
    pub async fn send(&mut self, text: &str) -> std::io::Result<()> {
        match &mut self.input {
            Input::Claude(stdin) => write_line(stdin, claude::user_line(text)).await,
            Input::Driver(tx) => tx.send(Command::Send(text.into())).map_err(|_| closed()),
        }
    }

    /// Pede o fim do turno atual mantendo a sessão. `request_id` só é usado pelo Claude.
    pub async fn interrupt(&mut self, request_id: &str) -> std::io::Result<()> {
        match &mut self.input {
            Input::Claude(stdin) => write_line(stdin, claude::interrupt_line(request_id)).await,
            Input::Driver(tx) => tx.send(Command::Interrupt).map_err(|_| closed()),
        }
    }
}

fn closed() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::BrokenPipe, "o motor encerrou")
}

async fn write_line(stdin: &mut ChildStdin, mut line: String) -> std::io::Result<()> {
    line.push('\n');
    stdin.write_all(line.as_bytes()).await?;
    stdin.flush().await
}

/// Arquivo temporário apagado ao soltar.
#[derive(Debug)]
pub struct TempFile(pub PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Sem `init` antes da 1ª mensagem (medido), o Claude conta como pronto se seguir vivo depois disto.
const CLAUDE_GRACE: Duration = Duration::from_millis(1200);
/// Prazo para os outros motores abrirem a sessão.
const INIT_TIMEOUT: Duration = Duration::from_secs(30);

pub struct Worker {
    pub id: u64,
    pub provider: Provider,
    pub io: Option<Io>,
    /// Token de confirmação deste worker (preenchido por quem o criou).
    pub token: Option<String>,
    /// Processo do motor. Na API é o `spark-mcp` (`None` sem ferramentas).
    pub proc: Option<Proc>,
    /// Apagado junto com o worker.
    pub cfg_file: Option<TempFile>,
}

impl Worker {
    /// O motor ainda serve?
    pub fn is_alive(&mut self) -> bool {
        let driver_ok = match self.io.as_ref().map(|io| &io.input) {
            Some(Input::Driver(tx)) => !tx.is_closed(),
            _ => true, // emprestado a um turno, ou Claude
        };
        driver_ok && self.proc.as_mut().is_none_or(Proc::is_alive)
    }

    /// Processo de que o `spark-mcp` deste worker tem de ser descendente. Na API quem o sobe é o próprio Spark.
    pub fn root_pid(&self) -> Option<u32> {
        match self.provider {
            Provider::OpenRouter => Some(std::process::id()),
            _ => self.proc.as_ref().and_then(Proc::pid),
        }
    }

    /// Mata o processo e a árvore dele. O driver termina ao ver o processo ou o canal fechar.
    pub fn kill(&mut self) {
        log::debug!("encerrando o worker {}", self.id);
        if let Some(p) = &mut self.proc {
            p.kill();
        }
        self.io = None;
    }

    pub fn stderr_summary(&self) -> String {
        self.proc
            .as_ref()
            .map(Proc::stderr_summary)
            .unwrap_or_default()
    }

    /// Espera o `Init`. O Claude não o manda antes da 1ª mensagem: basta seguir vivo por um instante.
    pub async fn warm_up(&mut self) -> Result<(), String> {
        let claude = self.provider == Provider::Claude;
        let Some(io) = self.io.as_mut() else {
            return Err("worker sem io".into());
        };
        let wait_init = async {
            loop {
                match io.rx.recv().await {
                    Some(Event::Init) => return Ok(()),
                    Some(Event::Failed(m)) => return Err(Some(m)),
                    Some(_) => {}
                    None => return Err(None),
                }
            }
        };
        let limit = if claude { CLAUDE_GRACE } else { INIT_TIMEOUT };
        match tokio::time::timeout(limit, wait_init).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(Some(m))) => Err(m),
            Ok(Err(None)) => Err(self.exit_reason().await),
            Err(_) if claude && self.is_alive() => Ok(()),
            Err(_) if claude => Err(self.exit_reason().await),
            Err(_) => Err(format!(
                "{} demorou demais para iniciar",
                self.provider.name()
            )),
        }
    }

    pub async fn exit_reason(&mut self) -> String {
        let name = self.provider.name();
        match &mut self.proc {
            Some(p) => p.exit_reason(name).await,
            None => format!("{name} encerrou"),
        }
    }
}

/// Sobe um worker. Precisa de um runtime tokio.
pub fn spawn(spec: &SpawnSpec, id: u64) -> Result<Worker, String> {
    if job::is_shutdown() {
        return Err("o Spark está encerrando".into());
    }
    match spec.provider {
        Provider::Claude => claude::spawn(spec, id),
        Provider::Codex => codex::spawn(spec, id),
        Provider::OpenCode | Provider::Antigravity => acp::spawn(spec, id),
        Provider::OpenRouter => openrouter::spawn(spec, id),
    }
}

/// Um modelo oferecido por um motor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ModelInfo {
    /// O que vai em [`SpawnSpec::model`].
    pub id: String,
    pub name: String,
    /// Detalhe curto (preço, contexto, "grátis"…).
    pub detail: Option<String>,
}

/// Modelos do motor, na ordem em que a interface deve mostrar. `api` só importa para API.
pub async fn list_models(
    provider: Provider,
    launcher: Option<&Launcher>,
    api: Option<&Api>,
) -> Result<Vec<ModelInfo>, String> {
    match provider {
        Provider::Claude => Ok(claude::models()),
        Provider::Codex => codex::list_models(launcher.ok_or("Codex não encontrado")?).await,
        Provider::OpenCode | Provider::Antigravity => {
            acp::list_models(provider, launcher.ok_or("CLI não encontrado")?).await
        }
        Provider::OpenRouter => openrouter::list_models(api).await,
    }
}

/// Pasta de trabalho vazia dos motores: nenhum projeto nem arquivo do usuário vira contexto.
pub fn workdir() -> PathBuf {
    let dir = std::env::temp_dir().join("spark-motor");
    if let Err(e) = std::fs::create_dir_all(&dir) {
        log::warn!("não foi possível criar {}: {e}", dir.display());
        return std::env::temp_dir();
    }
    dir
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_roundtrip_and_match_json() {
        for p in Provider::ALL {
            assert_eq!(Provider::from_id(p.id()), Some(p));
            assert_eq!(serde_json::to_value(p).unwrap(), p.id());
        }
        assert_eq!(Provider::from_id("x"), None);
    }

    #[test]
    fn secrets_do_not_leak_in_debug() {
        let api = Api {
            base_url: "u".into(),
            key: Secret("sk-123".into()),
        };
        assert!(!format!("{api:?}").contains("sk-123"));
    }

    #[test]
    fn temp_file_is_removed_on_drop() {
        let p = std::env::temp_dir().join(format!("spark-engine-teste-{}", std::process::id()));
        std::fs::write(&p, "{}").unwrap();
        drop(TempFile(p.clone()));
        assert!(!p.exists());
    }
}
