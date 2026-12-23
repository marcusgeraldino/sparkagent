//! OpenCode e Antigravity pelo Agent Client Protocol (JSON-RPC por linha).
//!
//! O protocolo está em [`session`] (sem E/S), as diferenças de cada CLI em [`config`].

mod config;
mod errors;
mod guard;
mod remote;
mod session;

use crate::launcher::{Launcher, OpenCodeLine};
use crate::proc::Proc;
use crate::{Command, Event, Input, Io, ModelInfo, Provider, SpawnSpec, Worker, workdir};
use serde_json::{Value, json};
use session::{Action, Flavor, Session, Settings};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, ChildStdout};
use tokio::sync::mpsc;

/// Prazo da listagem de modelos.
const LIST_TIMEOUT: Duration = Duration::from_secs(20);

fn mcp_servers(spec: &SpawnSpec, server: &str) -> Value {
    let Some(mcp) = &spec.mcp else {
        return json!([]);
    };
    let mut env: Vec<(String, String)> = mcp
        .env
        .iter()
        .map(|(k, v)| (k.clone(), v.0.clone()))
        .collect();
    if spec.provider == Provider::OpenCode {
        env.extend(config::mcp_env_overrides());
    }
    let env: Vec<Value> = env
        .iter()
        .map(|(name, value)| json!({"name": name, "value": value}))
        .collect();
    json!([{"name": server, "command": mcp.command, "args": [], "env": env}])
}

pub fn spawn(spec: &SpawnSpec, id: u64) -> Result<Worker, String> {
    spawn_with(spec, id, None)
}

/// A versão guardada na resolução, depois de conferir que não há configuração remota. Lê o disco.
fn checked_line(launcher: &Launcher) -> Result<OpenCodeLine, String> {
    let line = launcher
        .opencode
        .ok_or("Não consegui identificar a versão do OpenCode. Tente de novo.")?;
    remote::check(line, &remote::Places::from_env())?;
    Ok(line)
}

/// `providers`: provedores extras do OpenCode (só os testes usam, para o servidor falso).
fn spawn_with(spec: &SpawnSpec, id: u64, providers: Option<Value>) -> Result<Worker, String> {
    let flavor = match spec.provider {
        Provider::Antigravity => Flavor::Antigravity,
        _ => Flavor::OpenCode,
    };
    let name = spec.provider.name();
    let launcher = spec
        .launcher
        .as_ref()
        .ok_or_else(|| format!("{name} não encontrado"))?;
    let line = match flavor {
        Flavor::OpenCode => Some(checked_line(launcher)?),
        Flavor::Antigravity => None,
    };
    let launch = config::launch(spec, id, line, providers)?;
    let cwd = workdir();
    let (mut proc, stdin, stdout) = Proc::spawn(name, launcher, &launch.args, &launch.env, &cwd)?;
    let stderr = proc.watch_stderr();
    let session = Session::new(Settings {
        flavor,
        cwd,
        mcp_servers: if launch.mcp_in_config {
            json!([])
        } else {
            mcp_servers(spec, &launch.server)
        },
        system_prompt: spec.system_prompt.clone(),
        model: spec.model.clone(),
        agent: launch.agent,
        gemini_dir: (flavor == Flavor::Antigravity).then(|| launch.dir.0.clone()),
        server: launch.server,
    });
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (tx, rx) = mpsc::unbounded_channel();
    let dir = launch.dir;
    tokio::spawn(async move {
        drive(session, name, stdin, stdout, stderr, cmd_rx, tx).await;
        dir.remove().await;
    });
    Ok(Worker {
        id,
        provider: spec.provider,
        io: Some(Io {
            input: Input::Driver(cmd_tx),
            rx,
        }),
        token: None,
        proc: Some(proc),
        cfg_file: None,
    })
}

/// Liga a sessão aos pipes até o processo sair, o núcleo soltar o worker ou o motor falhar.
async fn drive(
    mut session: Session,
    name: &str,
    mut stdin: ChildStdin,
    stdout: ChildStdout,
    mut stderr: mpsc::Receiver<String>,
    mut commands: mpsc::UnboundedReceiver<Command>,
    events: mpsc::UnboundedSender<Event>,
) {
    let mut lines = BufReader::new(stdout).split(b'\n');
    let mut stderr_open = true;
    let mut actions = vec![session.start()];
    loop {
        for action in actions {
            match action {
                Action::Emit(event) => {
                    let failed = matches!(event, Event::Failed(_));
                    if events.send(event).is_err() || failed {
                        return;
                    }
                }
                Action::Write(msg) => {
                    let line = format!("{msg}\n");
                    if stdin.write_all(line.as_bytes()).await.is_err()
                        || stdin.flush().await.is_err()
                    {
                        let _ = events.send(Event::Failed(format!("{name} encerrou")));
                        return;
                    }
                }
            }
        }
        let deadline = session.deadline();
        let timer = async {
            match deadline {
                Some(at) => tokio::time::sleep_until(at.into()).await,
                None => std::future::pending().await,
            }
        };
        actions = tokio::select! {
            line = lines.next_segment() => match line {
                Ok(Some(line)) => session.line(&String::from_utf8_lossy(&line)),
                _ => {
                    let _ = events.send(Event::Failed(format!("{name} encerrou")));
                    return;
                }
            },
            line = stderr.recv(), if stderr_open => match line {
                Some(line) => session.stderr(&line),
                None => {
                    stderr_open = false;
                    Vec::new()
                }
            },
            command = commands.recv() => match command {
                Some(command) => session.command(command),
                None => return,
            },
            () = timer => session.expired(),
        };
    }
}

fn provider_label(id: &str) -> String {
    match id {
        "opencode" => "OpenCode".into(),
        "openai" => "OpenAI".into(),
        "openrouter" => "OpenRouter".into(),
        "github-copilot" => "GitHub Copilot".into(),
        _ => title_case(id),
    }
}

fn title_case(s: &str) -> String {
    s.split(['-', '_'])
        .map(|w| {
            let mut c = w.chars();
            match c.next() {
                Some(first) => first.to_uppercase().chain(c).collect::<String>(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Saída de `agy models` (`id<TAB>nome`).
fn parse_agy_models(out: &str) -> Vec<ModelInfo> {
    out.lines()
        .filter_map(|l| l.trim().split_once('\t'))
        .map(|(id, name)| ModelInfo {
            id: id.trim().into(),
            name: name.trim().into(),
            detail: None,
        })
        .collect()
}

/// Saída de `opencode models` (`provedor/modelo` por linha), agrupada por provedor.
fn parse_opencode_models(out: &str) -> Vec<ModelInfo> {
    let mut models: Vec<(String, ModelInfo)> = out
        .lines()
        .map(str::trim)
        .filter(|l| !l.contains(char::is_whitespace))
        .filter_map(|l| {
            let (provider, model) = l.split_once('/')?;
            let info = ModelInfo {
                id: l.into(),
                name: title_case(&model.replace('/', " ")),
                detail: Some(provider_label(provider)),
            };
            Some((provider.to_owned(), info))
        })
        .collect();
    // Grupos na ordem em que aparecem; a ordem dentro de cada um é a do CLI.
    let mut order: Vec<String> = Vec::new();
    for (p, _) in &models {
        if !order.contains(p) {
            order.push(p.clone());
        }
    }
    models.sort_by_key(|(p, _)| order.iter().position(|o| o == p));
    models.into_iter().map(|(_, m)| m).collect()
}

pub async fn list_models(
    provider: Provider,
    launcher: &Launcher,
) -> Result<Vec<ModelInfo>, String> {
    let name = provider.name();
    let mut dir = None;
    let (args, env): (Vec<std::ffi::OsString>, _) = match provider {
        Provider::Antigravity => (vec!["models".into()], Vec::new()),
        // O mesmo isolamento da sessão: só aparece o que ela consegue usar.
        _ => {
            let checked = launcher.clone();
            let line = tokio::task::spawn_blocking(move || checked_line(&checked))
                .await
                .map_err(|e| format!("falha ao conferir o {name}: {e}"))??;
            let args: &[&str] = match line {
                OpenCodeLine::V1 => &["--pure", "models"],
                // Sem `--standalone` a 2.x usaria (ou iniciaria) o serviço em segundo plano.
                OpenCodeLine::V2 => &["models", "--standalone"],
            };
            let session = config::SessionDir::new("spark-opencode", 0)?;
            let env = config::opencode_env(&session.0, &config::listing_config(line))?;
            dir = Some(session);
            (args.iter().map(std::ffi::OsString::from).collect(), env)
        }
    };
    // `_proc` vivo até o fim: ao sair (inclusive por prazo) o job mata a árvore.
    let (_proc, stdin, mut stdout) = Proc::spawn(name, launcher, &args, &env, &workdir())?;
    drop(stdin);
    let mut out = Vec::new();
    let started = Instant::now();
    tokio::time::timeout(LIST_TIMEOUT, stdout.read_to_end(&mut out))
        .await
        .map_err(|_| format!("{name} demorou demais para listar os modelos"))?
        .map_err(|e| format!("falha ao listar os modelos do {name}: {e}"))?;
    drop(_proc);
    if let Some(dir) = dir {
        dir.remove().await;
    }
    log::debug!("modelos do {name} em {} ms", started.elapsed().as_millis());
    let out = String::from_utf8_lossy(&out);
    let models = match provider {
        Provider::Antigravity => parse_agy_models(&out),
        _ => parse_opencode_models(&out),
    };
    if models.is_empty() {
        return Err(format!("o {name} não listou modelos; confira o login"));
    }
    Ok(models)
}

#[cfg(test)]
#[path = "acp/real_tests.rs"]
mod real_tests;
