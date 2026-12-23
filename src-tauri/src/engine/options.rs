//! Consulta e troca de motor. A gravação usa a mesma fila das demais configurações.

use super::*;
use crate::{secrets, settings::valid_model, voice};
use spark_engine::launcher::{self, Launcher, Search};
use spark_engine::{Api, ModelInfo, openrouter};

pub(super) const NO_KEY: &str = "Adicione uma chave do OpenRouter para usar este motor.";

#[derive(Serialize)]
pub struct EngineOptions {
    current: Provider,
    providers: Vec<EngineProvider>,
}

#[derive(Serialize)]
struct EngineProvider {
    id: Provider,
    name: &'static str,
    kind: &'static str,
    available: bool,
    detail: Option<String>,
    model: String,
}

fn parse(id: &str) -> Result<Provider, String> {
    Provider::from_id(id).ok_or_else(|| "Motor desconhecido.".into())
}

fn api(key: Secret) -> Api {
    Api {
        base_url: openrouter::BASE_URL.into(),
        key,
    }
}

fn requested(cfg: &Config, provider: Provider) -> &str {
    if provider == Provider::Claude {
        &cfg.claude_path
    } else {
        provider.cli().map_or("", |cli| cli.name)
    }
}

/// A lista da interface não pode chamar o último recurso de resolve (`npm root -g`).
fn search(cli: &launcher::Cli) -> Search {
    let mut dirs = Search::default();
    if let Some(path) = std::env::var_os("PATH") {
        dirs.path_dirs.extend(std::env::split_paths(&path));
    }
    if let Some(dir) = std::env::var_os("APPDATA") {
        let npm = PathBuf::from(dir).join("npm");
        dirs.node_roots.push(npm.join("node_modules"));
        dirs.extra_dirs.push(npm);
    }
    if let Some(dir) = std::env::var_os("USERPROFILE") {
        dirs.extra_dirs.push(PathBuf::from(dir).join(".local/bin"));
    }
    if let Some(dir) = std::env::var_os("LOCALAPPDATA") {
        let dir = PathBuf::from(dir);
        dirs.extra_dirs
            .extend(cli.local_dirs.iter().map(|d| dir.join(d)));
    }
    dirs
}

fn availability(cfg: &Config, provider: Provider) -> Result<(), String> {
    if let Some(cli) = provider.cli() {
        launcher::resolve_with(cli, requested(cfg, provider), &search(cli))
            .map(|_| ())
            .map_err(|e| e.replace(" — ", ". "))
    } else {
        secrets::read()?.map(|_| ()).ok_or_else(|| NO_KEY.into())
    }
}

pub(super) fn connection(
    cfg: &Config,
    provider: Provider,
) -> Result<(Option<Launcher>, Option<Api>), String> {
    if let Some(cli) = provider.cli() {
        let path = requested(cfg, provider);
        let launcher = launcher::resolve(cli, path).map_err(|e| e.replace(" — ", ". "))?;
        Ok((Some(launcher), None))
    } else {
        Ok((None, secrets::read()?.map(api)))
    }
}

/// Libera a reserva mesmo se a tarefa de gravação terminar por panic.
struct ChangeGuard<'a>(Option<&'a Mutex<Core>>);

impl<'a> ChangeGuard<'a> {
    fn resume(mut self) -> MutexGuard<'a, Core> {
        self.0
            .take()
            .unwrap()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }
}

impl Drop for ChangeGuard<'_> {
    fn drop(&mut self) {
        if let Some(core) = self.0 {
            core.lock().unwrap_or_else(|e| e.into_inner()).changing = false;
        }
    }
}

impl Inner {
    fn options(&self, choice: &EngineSettings) -> EngineOptions {
        let providers = Provider::ALL
            .into_iter()
            .map(|id| {
                let detail = availability(&self.cfg, id).err();
                EngineProvider {
                    id,
                    name: id.name(),
                    kind: if id.cli().is_some() { "cli" } else { "api" },
                    available: detail.is_none(),
                    detail,
                    model: choice.model(id, &self.cfg.model),
                }
            })
            .collect();
        EngineOptions {
            current: choice.provider,
            providers,
        }
    }

    /// Reserva a troca antes de soltar o lock. Até o fim da gravação não entram outros
    /// pedidos de troca nem turnos que poderiam ser descartados de surpresa.
    fn change(self: &Arc<Self>, change: Change) -> Result<EngineOptions, String> {
        let (choice, restart, guard) = {
            let mut c = self.lock();
            let restart =
                matches!(change, Change::Select(..)) || c.choice.provider == Provider::OpenRouter;
            let choice = c.choice.clone();
            c.reserve_change(
                restart,
                voice::interaction_active(&self.app),
                self.confirm.has_pending(),
            )?;
            (choice, restart, ChangeGuard(Some(&self.core)))
        };
        let mut next = choice;
        let mut missing_key = false;
        let saved = match change {
            Change::Select(provider, model) => {
                next.provider = provider;
                next.models.insert(provider, model);
                availability(&self.cfg, provider)
                    .and_then(|_| voice::save_engine(&self.app, next.clone()))
            }
            Change::Key(key) => {
                missing_key = key.is_none();
                secrets::save(key.as_ref())
            }
        };
        {
            let mut c = guard.resume();
            if restart {
                let old = c.finish_change(
                    saved,
                    next.clone(),
                    &self.cfg,
                    missing_key.then(|| NO_KEY.to_owned()),
                )?;
                for worker in old.into_iter().flatten() {
                    self.retire(worker);
                }
                self.emit("spark://status", c.status.clone());
            } else {
                c.changing = false;
                saved?;
            }
        }
        if restart && !missing_key {
            self.kick_warm();
        }
        Ok(self.options(&next))
    }
}

enum Change {
    Select(Provider, String),
    Key(Option<Secret>),
}

async fn background<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|_| "Falha ao consultar o motor.".to_owned())?
}

#[tauri::command]
pub async fn engine_options(state: State<'_, Engine>) -> Result<EngineOptions, String> {
    let inner = state.0.clone();
    background(move || {
        let choice = inner.lock().choice.clone();
        Ok(inner.options(&choice))
    })
    .await
}

#[tauri::command]
pub async fn engine_models(
    state: State<'_, Engine>,
    provider: String,
) -> Result<Vec<ModelInfo>, String> {
    let provider = parse(&provider)?;
    let inner = state.0.clone();
    // Os modelos do Claude são uma lista local, mesmo sem o CLI instalado.
    let (launcher, api) = if provider == Provider::Claude {
        (None, None)
    } else {
        background(move || connection(&inner.cfg, provider)).await?
    };
    spark_engine::list_models(provider, launcher.as_ref(), api.as_ref()).await
}

#[tauri::command]
pub async fn set_engine(
    state: State<'_, Engine>,
    provider: String,
    model: String,
) -> Result<EngineOptions, String> {
    let provider = parse(&provider)?;
    if !valid_model(&model) {
        return Err(
            "Modelo inválido. Use até 200 caracteres, sem controles nem hífen inicial.".into(),
        );
    }
    let inner = state.0.clone();
    background(move || inner.change(Change::Select(provider, model.trim().to_owned()))).await
}

#[tauri::command]
pub async fn set_api_key(
    state: State<'_, Engine>,
    provider: String,
    key: Option<String>,
) -> Result<EngineOptions, String> {
    if parse(&provider)? != Provider::OpenRouter {
        return Err("Este motor não usa chave de API.".into());
    }
    let key = if let Some(key) = key {
        let key = key.trim();
        if key.is_empty() || key.chars().any(char::is_control) {
            return Err("Chave inválida.".into());
        }
        let api = api(Secret(key.into()));
        openrouter::check_key(&api).await.map_err(|message| {
            if message.contains(&api.key.0) {
                "O OpenRouter não aceitou a chave.".to_owned()
            } else {
                message
            }
        })?;
        Some(api.key)
    } else {
        None
    };
    let inner = state.0.clone();
    background(move || inner.change(Change::Key(key))).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panicking_save_releases_the_change() {
        let core = Mutex::new(Core::new(
            EngineSettings::default(),
            &Config::default(),
            None,
        ));
        let failed = std::panic::catch_unwind(|| {
            core.lock()
                .unwrap()
                .reserve_change(true, false, false)
                .unwrap();
            let _guard = ChangeGuard(Some(&core));
            panic!("gravação interrompida");
        });
        assert!(failed.is_err());
        let mut c = core.lock().unwrap();
        c.check_ask().unwrap();
        c.reserve_change(true, false, false).unwrap();
    }
}
