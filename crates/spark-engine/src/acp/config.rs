//! O que muda entre os dois CLIs: argumentos, ambiente e a configuração de sessão que isola a do usuário.

use super::guard;
use crate::launcher::OpenCodeLine;
use crate::{Provider, SpawnSpec};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Ferramentas do Antigravity que passam pelo hook; o resto é barrado antes de executar. `read_file` passa
/// porque o modo `strict` pergunta ao driver, que só aprova o schema das ferramentas do spark.
pub(super) const AGY_HOOK_ALLOWED: [&str; 4] = [
    "call_mcp_tool",
    "read_file",
    "read_url_content",
    "search_web",
];

/// As ferramentas do `spark-mcp`, exatamente. Outra com o mesmo prefixo não é do spark.
pub(super) const SPARK_TOOLS: [&str; 8] = [
    "abrir_app",
    "buscar_conversas",
    "definir_volume",
    "encerrar_conversa",
    "esquecer",
    "lembrar",
    "obter_volume",
    "ver_tela",
];

/// Pasta privada de uma sessão, `<pid>-<id>-<aleatório>`, apagada ao soltar.
#[derive(Debug)]
pub(super) struct SessionDir(pub PathBuf);

impl SessionDir {
    pub fn new(kind: &str, id: u64) -> Result<Self, String> {
        let root = std::env::temp_dir().join(kind);
        let fail = |e| format!("não foi possível preparar a pasta da sessão: {e}");
        std::fs::create_dir_all(&root).map_err(fail)?;
        if is_link(&root) {
            return Err("a pasta temporária do Spark é um atalho; apague-a".into());
        }
        remove_stale_dirs(&root);
        let dir = root.join(format!("{}-{id}-{:016x}", std::process::id(), random()));
        std::fs::create_dir(&dir).map_err(fail)?;
        Ok(SessionDir(dir))
    }

    /// Espera o processo soltar os arquivos (o histórico da conversa fica aqui dentro).
    pub async fn remove(self) {
        for _ in 0..20 {
            match std::fs::remove_dir_all(&self.0) {
                Ok(()) => return,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
                Err(_) => tokio::time::sleep(Duration::from_millis(300)).await,
            }
        }
        log::warn!("não foi possível apagar uma pasta de sessão");
    }
}

impl Drop for SessionDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Link ou junção (no Windows, qualquer ponto de nova análise).
fn is_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| {
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            m.file_attributes() & 0x400 != 0
        }
        #[cfg(not(windows))]
        {
            m.file_type().is_symlink()
        }
    })
}

/// O PID da pasta, se o nome é dos que o Spark cria.
fn owner(name: &str) -> Option<u32> {
    let mut parts = name.split('-');
    let (pid, id, rand) = (parts.next()?, parts.next()?, parts.next()?);
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if parts.next().is_some()
        || !digits(pid)
        || !digits(id)
        || rand.len() != 16
        || !rand.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return None;
    }
    pid.parse().ok()
}

/// Na dúvida (sem acesso ao processo), está vivo.
#[cfg(windows)]
fn is_running(pid: u32) -> bool {
    use windows::Win32::Foundation::{CloseHandle, ERROR_INVALID_PARAMETER};
    use windows::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    const STILL_ACTIVE: u32 = 259;
    // SAFETY: o handle aberto aqui é fechado aqui.
    unsafe {
        match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            Ok(h) => {
                let mut code = 0;
                let alive = GetExitCodeProcess(h, &mut code).is_err() || code == STILL_ACTIVE;
                let _ = CloseHandle(h);
                alive
            }
            Err(e) => e.code() != ERROR_INVALID_PARAMETER.to_hresult(),
        }
    }
}

#[cfg(not(windows))]
fn is_running(pid: u32) -> bool {
    Path::new("/proc").join(pid.to_string()).exists()
}

/// Restos de sessões que o app não conseguiu apagar (queda). Só pastas com o nome que o Spark cria, de um
/// processo que não existe mais, e sem seguir atalhos.
pub(super) fn remove_stale_dirs(root: &Path) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for e in entries.flatten() {
        let dead = owner(&e.file_name().to_string_lossy())
            .is_some_and(|pid| pid != std::process::id() && !is_running(pid));
        let path = e.path();
        if dead && !is_link(&path) && path.is_dir() {
            let _ = std::fs::remove_dir_all(path);
        }
    }
}

pub(super) struct Launch {
    pub args: Vec<OsString>,
    pub env: Vec<(OsString, OsString)>,
    /// Só OpenCode: agente próprio, com nome imprevisível para a configuração do usuário não o predefinir.
    pub agent: String,
    /// Nome do servidor MCP do spark nesta sessão.
    pub server: String,
    /// OpenCode 2.x: o MCP do spark já vai na configuração, e não no `session/new`.
    pub mcp_in_config: bool,
    /// Pasta privada: no Antigravity é a `.gemini`; no OpenCode, a casa e a configuração.
    pub dir: SessionDir,
}

fn random() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    std::collections::hash_map::RandomState::new()
        .build_hasher()
        .finish()
}

/// `line`: a versão do OpenCode (`None` no Antigravity).
pub(super) fn launch(
    spec: &SpawnSpec,
    id: u64,
    line: Option<OpenCodeLine>,
    providers: Option<Value>,
) -> Result<Launch, String> {
    // Imprevisível: nenhum servidor MCP de fora consegue se passar pelo spark.
    let server = format!("spark{:08x}", random() as u32);
    if spec.provider == Provider::Antigravity {
        antigravity(id, server)
    } else {
        let agent = format!("spark_voz_{:08x}", random() as u32);
        let line = line.ok_or("versão do OpenCode desconhecida")?;
        let (mut cfg, args): (_, &[&str]) = match line {
            // `--pure` não carrega plugins externos.
            OpenCodeLine::V1 => (
                opencode_config(spec, &agent, &server),
                &["--pure", "acp", "--print-logs", "--log-level", "ERROR"],
            ),
            // O `acp` da 2.x sempre sobe um servidor só dele (`serve --stdio`), filho do processo: não usa nem
            // inicia o serviço em segundo plano do usuário.
            OpenCodeLine::V2 => (
                opencode2_config(spec, &agent, &server),
                &["acp", "--print-logs", "--log-level", "error"],
            ),
        };
        if let Some(providers) = providers {
            cfg["provider"] = providers;
        }
        let dir = SessionDir::new("spark-opencode", id)?;
        let env = opencode_env(&dir.0, &cfg)?;
        Ok(Launch {
            args: args.iter().map(OsString::from).collect(),
            env,
            agent,
            server,
            mcp_in_config: line == OpenCodeLine::V2,
            dir,
        })
    }
}

/// Permissões do OpenCode. A ordem importa (vale a última regra que casa): `*` precisa vir primeiro, o que o
/// `serde_json` garante por ordenar as chaves (`*` < `spark…` < `web…`).
fn permission(server: &str) -> Value {
    let mut rules = serde_json::Map::new();
    rules.insert("*".into(), "deny".into());
    for tool in SPARK_TOOLS {
        rules.insert(format!("{server}_{tool}"), "allow".into());
    }
    rules.insert("webfetch".into(), "allow".into());
    // A chave `webfetch` só aceita ação; padrões de URL cabem numa chave curinga, que casa o mesmo nome e vem
    // depois (vale a última regra).
    rules.insert("webfetch*".into(), guard::webfetch_rules());
    rules.insert("websearch".into(), "allow".into());
    rules.into()
}

pub(super) fn opencode_config(spec: &SpawnSpec, agent: &str, server: &str) -> Value {
    let mut own =
        json!({"mode": "primary", "prompt": spec.system_prompt, "permission": permission(server)});
    let mut cfg = json!({
        "share": "disabled",
        "autoupdate": false,
        "snapshot": false,
        "default_agent": agent,
        "permission": permission(server),
    });
    if !spec.model.is_empty() {
        cfg["model"] = json!(spec.model);
        own["model"] = json!(spec.model);
    }
    // O título da conversa gastaria uma chamada a mais da cota.
    cfg["agent"] = json!({ agent: own, "title": {"disable": true} });
    cfg
}

/// Permissões no formato da 2.x: lista ordenada, vale a última regra que casa.
fn permissions2(server: &str) -> Value {
    let rule = |action: &str, resource: &str, effect: &Value| json!({"action": action, "resource": resource, "effect": effect});
    let (allow, deny) = (json!("allow"), json!("deny"));
    let mut rules = vec![rule("*", "*", &deny)];
    for tool in SPARK_TOOLS {
        rules.push(rule(&format!("{server}_{tool}"), "*", &allow));
    }
    // O `*` das regras da web é o primeiro (chaves ordenadas), e os destinos locais vêm depois.
    if let Some(web) = guard::webfetch_rules().as_object() {
        rules.extend(
            web.iter()
                .map(|(url, effect)| rule("webfetch", url, effect)),
        );
    }
    rules.push(rule("websearch", "*", &allow));
    rules.into()
}

/// Políticas da 2.x. Nenhum plugin externo é carregado (no lugar do `--pure`; os embutidos não passam por aqui,
/// então nada precisa ser religado por id) e nenhum MCP além do spark sobe. Uma configuração remota passaria na
/// frente destas regras: ver [`super::remote`].
fn policies(server: Option<&str>) -> Value {
    let rule = |action: &str, resource: &str, effect: &str| json!({"action": action, "resource": resource, "effect": effect});
    let mut rules = vec![
        rule("plugin.use", "*", "deny"),
        rule("mcp.use", "*", "deny"),
    ];
    rules.extend(server.map(|s| rule("mcp.use", s, "allow")));
    rules.into()
}

/// Configuração mínima da listagem de modelos: o mesmo isolamento, sem agente, MCP nem ferramenta.
pub(super) fn listing_config(line: OpenCodeLine) -> Value {
    match line {
        OpenCodeLine::V1 => json!({
            "share": "disabled", "autoupdate": false, "snapshot": false, "permission": {"*": "deny"},
        }),
        OpenCodeLine::V2 => json!({
            "share": "disabled", "update": "disable", "snapshots": false, "automations": false, "warming": false,
            "policies": policies(None),
            "permissions": [{"action": "*", "resource": "*", "effect": "deny"}],
        }),
    }
}

/// Configuração da 2.x.
pub(super) fn opencode2_config(spec: &SpawnSpec, agent: &str, server: &str) -> Value {
    let mut own = json!({"mode": "primary", "system": spec.system_prompt, "permissions": permissions2(server)});
    let mut cfg = json!({
        "share": "disabled",
        "update": "disable",
        "snapshots": false,
        // Sem isto este servidor rodaria as automações do usuário e manteria o cache aquecido gastando cota.
        "automations": false,
        "warming": false,
        // Sem um provedor fixo a pesquisa abre um formulário, que o Spark não tem como responder.
        "websearch": {"provider": "exa"},
        "policies": policies(Some(server)),
        "default_agent": agent,
        "permissions": permissions2(server),
    });
    if !spec.model.is_empty() {
        cfg["model"] = json!(spec.model);
        own["model"] = json!(spec.model);
    }
    cfg["agents"] = json!({ agent: own, "title": {"disabled": true} });
    if let Some(mcp) = &spec.mcp {
        let environment: serde_json::Map<String, Value> = mcp
            .env
            .iter()
            .map(|(k, v)| (k.clone(), v.0.clone()))
            .chain(mcp_env_overrides())
            .map(|(k, v)| (k, v.into()))
            .collect();
        // Fora do "code mode": cada ferramenta com o próprio nome e a própria permissão.
        cfg["mcp"] = json!({"servers": {server: {
            "type": "local", "command": [mcp.command], "environment": environment, "codemode": false,
        }}});
    }
    cfg
}

/// O OpenCode troca `{env:…}` e `{file:…}` no texto da configuração: o prompt (que leva a memória do usuário)
/// não pode puxar arquivo nem variável. Escapada, a chave volta igual ao ler o JSON.
pub(super) fn config_text(config: &Value) -> String {
    config
        .to_string()
        .replace("{env:", "\\u007benv:")
        .replace("{file:", "\\u007bfile:")
}

/// A casa do usuário de verdade.
pub(super) fn real_home() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_default()
}

/// Onde ficam login, cache e estado do OpenCode: continuam os do usuário.
const KEPT: [(&str, &str); 3] = [
    ("XDG_DATA_HOME", ".local/share"),
    ("XDG_CACHE_HOME", ".cache"),
    ("XDG_STATE_HOME", ".local/state"),
];

/// Sem isto o OpenCode instala por npm o `@opencode-ai/plugin` em cada pasta de configuração nova
/// (cerca de 10 s de um núcleo e mais de 700 MB por abertura). Ele só instala se `node_modules`
/// faltar ou se o `package-lock.json` não declarar a dependência; o pacote em si só serve a plugins
/// e ferramentas do usuário, que o Spark não carrega.
fn skip_plugin_install(dir: &Path) -> std::io::Result<()> {
    let deps = json!({"@opencode-ai/plugin": "*"});
    std::fs::create_dir_all(dir.join("node_modules"))?;
    std::fs::write(
        dir.join("package.json"),
        json!({"dependencies": deps}).to_string(),
    )?;
    std::fs::write(
        dir.join("package-lock.json"),
        json!({"lockfileVersion": 3, "packages": {"": {"dependencies": deps}}}).to_string(),
    )
}

/// Ambiente que tira do caminho a configuração do usuário (`~/.config/opencode`, `~/.opencode`, a do projeto,
/// skills): casa e configuração apontam para uma pasta nova da sessão. Login, cache e estado ficam onde estão.
pub(super) fn opencode_env(
    session: &Path,
    config: &Value,
) -> Result<Vec<(OsString, OsString)>, String> {
    let home = session.join("home");
    let xdg = session.join("config");
    for d in [&home, &xdg] {
        std::fs::create_dir_all(d)
            .map_err(|e| format!("não foi possível preparar a configuração do OpenCode: {e}"))?;
    }
    let real = real_home();
    skip_plugin_install(&xdg.join("opencode"))
        .map_err(|e| format!("não preparei a configuração do OpenCode: {e}"))?;
    let mut env: Vec<(OsString, OsString)> = vec![("XDG_CONFIG_HOME".into(), xdg.into())];
    for k in ["USERPROFILE", "HOME", "OPENCODE_TEST_HOME"] {
        env.push((k.into(), home.clone().into()));
    }
    for (k, sub) in KEPT {
        let v = std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| real.join(sub).into());
        env.push((k.into(), v));
    }
    for (k, v) in [
        // Só a 2.x lê estas quatro; a primeira passaria na frente de `OPENCODE_DISABLE_PROJECT_CONFIG`.
        ("OPENCODE_CONFIG_PROJECT_DISABLE", "1"),
        ("OPENCODE_DISABLE_CLAUDE_CODE_SKILLS", "1"),
        ("OPENCODE_FLAGS", ""),
        ("OPENCODE_DISABLE_AUTOUPDATE", "1"),
        ("OPENCODE_CONFIG", ""),
        ("OPENCODE_CONFIG_DIR", ""),
        ("OPENCODE_PERMISSION", ""),
        ("OPENCODE_DISABLE_PROJECT_CONFIG", "1"),
        ("OPENCODE_DISABLE_CLAUDE_CODE", "1"),
        ("OPENCODE_DISABLE_EXTERNAL_SKILLS", "1"),
        // Sem isto a ferramenta `websearch` não existe fora do provedor do próprio OpenCode.
        ("OPENCODE_ENABLE_EXA", "1"),
    ] {
        env.push((k.into(), v.into()));
    }
    // Sempre definida: senão a do ambiente do Spark passaria para o processo.
    env.push(("OPENCODE_CONFIG_CONTENT".into(), config_text(config).into()));
    Ok(env)
}

/// O `spark-mcp` é filho do OpenCode e abre aplicativos para o usuário: eles não podem herdar a casa falsa nem
/// o resto do nosso ambiente (inclusive o prompt de sistema).
pub(super) fn mcp_env_overrides() -> Vec<(String, String)> {
    let var = |k: &str| std::env::var(k).unwrap_or_default();
    let home = real_home().to_string_lossy().into_owned();
    let mut env = vec![
        ("USERPROFILE".into(), home.clone()),
        (
            "HOME".into(),
            std::env::var("HOME").unwrap_or_else(|_| home.clone()),
        ),
        ("OPENCODE_TEST_HOME".into(), String::new()),
        ("OPENCODE_CONFIG_CONTENT".into(), String::new()),
    ];
    for k in std::iter::once("XDG_CONFIG_HOME").chain(KEPT.map(|(k, _)| k)) {
        env.push((k.into(), var(k)));
    }
    env
}

/// O `settings.json` global da `.gemini` própria. `strict` pergunta até para ler arquivo.
pub(super) fn agy_settings() -> Value {
    json!({
        "toolPermission": "strict",
        "allowNonWorkspaceAccess": false,
        "permissions": {"deny": ["command(*)", "write_file(*)", "execute_url(*)", "unsandboxed(*)"]},
    })
}

/// Regex (RE2) que casa qualquer nome FORA da lista: uma ferramenta nova do CLI nasce barrada.
pub(super) fn complement_regex(allowed: &[&str]) -> String {
    fn walk(words: &[&[u8]]) -> String {
        let mut heads: Vec<u8> = words.iter().filter_map(|w| w.first().copied()).collect();
        heads.sort_unstable();
        heads.dedup();
        if heads.is_empty() {
            return ".+".into();
        }
        let class: String = heads.iter().map(|&c| c as char).collect();
        let mut alts = vec![format!("[^{class}].*")];
        for c in heads {
            let rest: Vec<&[u8]> = words
                .iter()
                .filter(|w| w.first() == Some(&c))
                .map(|w| &w[1..])
                .collect();
            alts.push(format!("{}{}", c as char, walk(&rest)));
        }
        // Parar aqui só é permitido se este prefixo é um nome liberado.
        if !words.iter().any(|w| w.is_empty()) {
            alts.push(String::new());
        }
        format!("(?:{})", alts.join("|"))
    }
    let words: Vec<&[u8]> = allowed.iter().map(|w| w.as_bytes()).collect();
    format!("^{}$", walk(&words))
}

/// Hook que nega antes de executar: cobre o que o CLI roda sem perguntar (subagentes, por exemplo).
pub(super) fn agy_hooks() -> Value {
    // Saída fixa por `echo` (cmd ou sh): um hook que falha deixa a ferramenta passar.
    let deny = if cfg!(windows) {
        r#"echo {"decision":"deny","reason":"bloqueado pelo Spark"}"#
    } else {
        r#"echo '{"decision":"deny","reason":"bloqueado pelo Spark"}'"#
    };
    json!({"spark": {"PreToolUse": [{
        "matcher": complement_regex(&AGY_HOOK_ALLOWED),
        "hooks": [{"type": "command", "command": deny, "timeout": 10}],
    }]}})
}

/// Pasta onde o Antigravity guarda o schema das ferramentas do spark, lido por ele antes de chamá-las.
pub(super) fn agy_schema_dir(gemini_dir: &Path, server: &str) -> PathBuf {
    gemini_dir.join("antigravity-cli").join("mcp").join(server)
}

fn write_agy_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir.join("antigravity-cli"))?;
    std::fs::create_dir_all(dir.join("config"))?;
    std::fs::write(
        dir.join("antigravity-cli").join("settings.json"),
        agy_settings().to_string(),
    )?;
    std::fs::write(
        dir.join("config").join("hooks.json"),
        agy_hooks().to_string(),
    )
}

fn antigravity(id: u64, server: String) -> Result<Launch, String> {
    // Uma `.gemini` só nossa: hooks, MCPs, plugins, skills e regras do usuário não são carregados. O login fica
    // no cofre do sistema e continua valendo.
    let dir = SessionDir::new("spark-agy", id)?;
    write_agy_dir(&dir.0)
        .map_err(|e| format!("não foi possível preparar a sessão do Antigravity: {e}"))?;
    // O modelo vai por `session/set_model`: o `acp` ignora `--model` e `--settings` (medido).
    let args = vec![
        "--no-server".into(),
        "acp".into(),
        "--gemini-dir".into(),
        dir.0.clone().into_os_string(),
        "--include-default-customizations=false".into(),
    ];
    Ok(Launch {
        args,
        env: Vec::new(),
        agent: String::new(),
        server,
        mcp_in_config: false,
        dir,
    })
}
