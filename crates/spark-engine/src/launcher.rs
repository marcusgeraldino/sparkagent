//! Resolução dos CLIs de IA para algo que o `CreateProcess` executa de verdade.
//!
//! O que o `PATH` acha nem sempre é executável: a instalação via npm cria shims (`claude.cmd`, `claude.ps1`,
//! `claude` sem extensão) que só o shell entende. Ordem de preferência:
//! 1. `claude.exe` nativo (instalador oficial em `~\.local\bin`, ou o binário que o pacote npm traz em `bin/`);
//! 2. `node` + o entrypoint JS do pacote `@anthropic-ai/claude-code` (instalação npm antiga).
//!
//! A lógica é pura sobre listas de diretórios (testável com diretórios temporários); `resolve` só
//! monta essas listas a partir do ambiente real.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

/// Um CLI conhecido: como se chama, qual pacote npm o traz e o que dizer quando ele falta.
#[derive(Debug)]
pub struct Cli {
    /// Nome do comando, sem extensão.
    pub name: &'static str,
    /// Pacotes npm globais (caminhos dentro de `node_modules`) que trazem o CLI, do preferido ao antigo.
    pub packages: &'static [&'static str],
    /// Pastas extras de instalação, relativas a `%LOCALAPPDATA%`.
    pub local_dirs: &'static [&'static str],
    pub not_found: &'static str,
}

pub static CLAUDE: Cli = Cli {
    name: "claude",
    packages: &["@anthropic-ai/claude-code"],
    local_dirs: &[],
    not_found: "Claude CLI não encontrado — instale o Claude Code e rode `claude` uma vez para logar",
};
pub static CODEX: Cli = Cli {
    name: "codex",
    packages: &["@openai/codex"],
    local_dirs: &["Programs/OpenAI/Codex/bin"],
    not_found: "Codex CLI não encontrado — instale o Codex e rode `codex login` uma vez",
};
pub static OPENCODE: Cli = Cli {
    name: "opencode",
    // 2.x e 1.x.
    packages: &["@opencode/cli", "opencode-ai"],
    local_dirs: &[],
    not_found: "OpenCode não encontrado — instale o OpenCode e rode `opencode auth login` uma vez",
};
pub static ANTIGRAVITY: Cli = Cli {
    name: "agy",
    packages: &[],
    local_dirs: &["agy/bin"],
    not_found: "Antigravity CLI não encontrado — instale o Antigravity CLI e rode `agy login` uma vez",
};

/// Programa + argumentos iniciais que lançam o Claude CLI (ex.: `node` + `cli.js`).
#[derive(Debug, Clone, PartialEq)]
pub struct Launcher {
    pub program: PathBuf,
    pub prefix_args: Vec<OsString>,
    /// Só OpenCode: a linha da versão, descoberta na resolução.
    pub opencode: Option<OpenCodeLine>,
}

impl Launcher {
    pub fn exe(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            prefix_args: Vec::new(),
            opencode: None,
        }
    }
}

impl From<&str> for Launcher {
    fn from(s: &str) -> Self {
        Self::exe(s)
    }
}

/// Onde procurar, além do `PATH`, e onde está o `node`.
#[derive(Debug, Default)]
pub struct Search {
    /// Diretórios do `PATH`, em ordem.
    pub path_dirs: Vec<PathBuf>,
    /// Lugares conhecidos de instalação (depois do `PATH`).
    pub extra_dirs: Vec<PathBuf>,
    /// Diretórios `node_modules` globais do npm (para achar o pacote sem shim).
    pub node_roots: Vec<PathBuf>,
}

/// A linha do OpenCode: os argumentos e o formato da configuração mudam entre elas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenCodeLine {
    V1,
    V2,
}

/// A primeira 2.x em que o isolamento do driver foi conferido.
const OPENCODE_V2_MIN: (u32, u32, u32) = (2, 6, 7);
/// Prazo do `opencode --version`, usado quando não há `package.json` por perto.
const VERSION_TIMEOUT: Duration = Duration::from_secs(10);
/// Quanto a consulta da lista de motores espera por ele; a sonda continua e o resultado fica guardado.
const QUICK_TIMEOUT: Duration = Duration::from_millis(1500);

const UNKNOWN_VERSION: &str =
    "Não consegui identificar a versão do OpenCode. Reinstale o OpenCode.";

fn line_of(version: &str) -> Result<OpenCodeLine, String> {
    let mut parts = version
        .split(['.', '-', '+'])
        .map(|p| p.parse::<u32>().unwrap_or(0));
    let v = (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    );
    match v.0 {
        1 => Ok(OpenCodeLine::V1),
        2 if v >= OPENCODE_V2_MIN => Ok(OpenCodeLine::V2),
        _ => Err(format!(
            "OpenCode {version} ainda não é compatível com o Spark. Use a 1.x, ou a 2.6.7 ou mais nova."
        )),
    }
}

/// A `version` do pacote npm que contém o programa.
fn package_version(launcher: &Launcher) -> Option<String> {
    let entry = launcher
        .prefix_args
        .first()
        .map_or(launcher.program.as_path(), Path::new);
    entry.ancestors().skip(1).take(3).find_map(|dir| {
        let text = std::fs::read_to_string(dir.join("package.json")).ok()?;
        let json: serde_json::Value = serde_json::from_str(&text).ok()?;
        let name = json["name"].as_str()?;
        // Também os pacotes por plataforma (`opencode-windows-x64`, `@opencode/cli-windows-x64`).
        OPENCODE
            .packages
            .iter()
            .any(|p| name.starts_with(p.trim_end_matches("-ai")))
            .then(|| json["version"].as_str().map(str::to_owned))?
    })
}

/// Uma sonda em andamento ou terminada (`Some(None)`: não respondeu a versão).
type Probe = Arc<(Mutex<Option<Option<String>>>, Condvar)>;
type ProbeKey = (PathBuf, Vec<OsString>, Option<SystemTime>);

/// Instalação sem npm: pergunta ao próprio programa, no máximo uma vez por arquivo e em outra thread.
/// `None`: ainda não respondeu dentro de `wait`; `Some(None)`: não respondeu a versão.
fn probed_version(launcher: &Launcher, wait: Duration) -> Option<Option<String>> {
    static PROBES: LazyLock<Mutex<HashMap<ProbeKey, Probe>>> = LazyLock::new(Mutex::default);
    let modified = std::fs::metadata(&launcher.program)
        .and_then(|m| m.modified())
        .ok();
    let key = (
        launcher.program.clone(),
        launcher.prefix_args.clone(),
        modified,
    );
    let probe = lock(&PROBES)
        .entry(key.clone())
        .or_insert_with(|| {
            let probe = Probe::default();
            let (done, launcher) = (probe.clone(), launcher.clone());
            std::thread::spawn(move || {
                let version = reported_version(&launcher);
                *lock(&done.0) = Some(version);
                done.1.notify_all();
            });
            probe
        })
        .clone();
    let (result, _) = probe
        .1
        .wait_timeout_while(lock(&probe.0), wait, |v| v.is_none())
        .unwrap_or_else(|e| e.into_inner());
    let version = result.clone();
    drop(result);
    // Falha não fica guardada: a próxima resolução tenta de novo.
    if version == Some(None) {
        lock(&PROBES).remove(&key);
    }
    version
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// `1.19.6` ou `opencode v2.6.7`.
fn reported_version(launcher: &Launcher) -> Option<String> {
    let mut cmd = std::process::Command::new(&launcher.program);
    cmd.args(&launcher.prefix_args)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = cmd.spawn().ok()?;
    let started = Instant::now();
    while child.try_wait().ok()?.is_none() {
        if started.elapsed() > VERSION_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let out = child.wait_with_output().ok()?;
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .map(|w| w.trim_start_matches('v'))
        .find(|w| w.starts_with(|c: char| c.is_ascii_digit()) && w.contains('.'))
        .map(str::to_owned)
}

/// Achado não basta: o OpenCode precisa ser de uma versão que o driver sabe isolar. Se `quick` e o programa ainda
/// não respondeu, passa sem a versão: quem for abrir o motor resolve de novo, esperando.
fn usable(cli: &Cli, mut launcher: Launcher, quick: bool) -> Result<Launcher, String> {
    if cli.name != OPENCODE.name {
        return Ok(launcher);
    }
    let wait = if quick {
        QUICK_TIMEOUT
    } else {
        VERSION_TIMEOUT + Duration::from_secs(1)
    };
    let version = match package_version(&launcher) {
        Some(version) => Some(version),
        None => match probed_version(&launcher, wait) {
            Some(version) => Some(version.ok_or(UNKNOWN_VERSION)?),
            None if quick => None,
            None => return Err(UNKNOWN_VERSION.into()),
        },
    };
    launcher.opencode = version.as_deref().map(line_of).transpose()?;
    Ok(launcher)
}

pub fn resolve_with(cli: &Cli, requested: &str, s: &Search) -> Result<Launcher, String> {
    find(cli, requested, s).and_then(|l| usable(cli, l, true))
}

fn find(cli: &Cli, requested: &str, s: &Search) -> Result<Launcher, String> {
    let req = Path::new(requested);
    let explicit = req.components().count() > 1 || req.is_absolute();
    let mut why: Vec<String> = Vec::new();

    let mut candidates: Vec<PathBuf> = Vec::new();
    if explicit {
        push_variants(&mut candidates, req);
    } else {
        for dir in s.path_dirs.iter().chain(&s.extra_dirs) {
            push_variants(&mut candidates, &dir.join(requested));
        }
    }
    for c in candidates {
        match launcher_for(cli, &c, s) {
            Ok(l) => return Ok(l),
            Err(e) => why.push(e),
        }
    }
    // Sem shim: o pacote npm direto nos diretórios globais.
    if !explicit {
        for root in &s.node_roots {
            for pkg in package_dirs(cli, root) {
                match from_package(cli, &pkg, s) {
                    Ok(l) => return Ok(l),
                    Err(e) => why.push(e),
                }
            }
        }
    }
    Err(match why.into_iter().next() {
        Some(first) => format!("{} ({first})", cli.not_found),
        None => cli.not_found.to_string(),
    })
}

/// `dir/<nome>.<ext>` para cada extensão, só se o arquivo existe. Nome com extensão própria vale como está.
fn push_variants(out: &mut Vec<PathBuf>, base: &Path) {
    if base.extension().is_some() {
        if base.is_file() {
            out.push(base.to_path_buf());
        }
        return;
    }
    for ext in ["exe", "cmd", "bat", "ps1", ""] {
        let p = if ext.is_empty() {
            base.to_path_buf()
        } else {
            base.with_extension(ext)
        };
        if p.is_file() {
            out.push(p);
        }
    }
}

fn package_dirs<'a>(cli: &'a Cli, node_modules: &'a Path) -> impl Iterator<Item = PathBuf> + 'a {
    cli.packages
        .iter()
        .map(|p| node_modules.join(p))
        .filter(|p| p.is_dir())
}

fn launcher_for(cli: &Cli, file: &Path, s: &Search) -> Result<Launcher, String> {
    let ext = file
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase());
    match ext.as_deref() {
        Some("exe") => Ok(Launcher::exe(file)),
        Some("js" | "mjs" | "cjs") => Ok(Launcher {
            program: find_node(s)?,
            prefix_args: vec![file.as_os_str().to_owned()],
            opencode: None,
        }),
        // Shim do npm (`.cmd`, `.ps1`, `.bat` ou sem extensão): o pacote está ao lado ou em `../lib`.
        _ => {
            let dir = file.parent().unwrap_or(Path::new(""));
            let lib = dir.parent().map(|p| p.join("lib").join("node_modules"));
            // Com os dois pacotes instalados, vale o que o atalho chama.
            let shim = std::fs::read(file).unwrap_or_default();
            let shim = String::from_utf8_lossy(&shim).replace('\\', "/");
            let named = cli
                .packages
                .iter()
                .find(|p| shim.contains(&format!("node_modules/{p}/")));
            for nm in std::iter::once(dir.join("node_modules")).chain(lib) {
                let pkg = named
                    .map(|p| nm.join(p))
                    .filter(|p| p.is_dir())
                    .or_else(|| package_dirs(cli, &nm).next());
                if let Some(pkg) = pkg {
                    return from_package(cli, &pkg, s);
                }
            }
            Err(format!(
                "{} é um atalho do npm, mas o pacote {} não está ao lado dele",
                file.display(),
                if cli.packages.is_empty() {
                    cli.name.to_owned()
                } else {
                    cli.packages.join(" ou ")
                }
            ))
        }
    }
}

/// Entrypoint declarado em `bin` do `package.json`: `.exe` nativo, ou JS que roda com `node`.
fn from_package(cli: &Cli, pkg: &Path, s: &Search) -> Result<Launcher, String> {
    let text = std::fs::read_to_string(pkg.join("package.json"))
        .map_err(|e| format!("package.json de {}: {e}", pkg.display()))?;
    let json: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("package.json inválido: {e}"))?;
    let bin = match &json["bin"] {
        serde_json::Value::String(p) => Some(p.as_str()),
        serde_json::Value::Object(m) => m.get(cli.name).and_then(|v| v.as_str()),
        _ => None,
    }
    .ok_or_else(|| format!("package.json de {} sem `bin`", pkg.display()))?;
    let entry = pkg.join(bin);
    if !entry.is_file() {
        return Err(format!("entrypoint {} não existe", entry.display()));
    }
    launcher_for(cli, &entry, s)
}

fn find_node(s: &Search) -> Result<PathBuf, String> {
    for dir in s.path_dirs.iter().chain(&s.extra_dirs) {
        let p = dir.join("node.exe");
        if p.is_file() {
            return Ok(p);
        }
    }
    Err("o CLI instalado via npm precisa do Node.js, que não está no PATH".into())
}

fn env_dirs(var: &str) -> Vec<PathBuf> {
    std::env::var_os(var)
        .map(|v| std::env::split_paths(&v).collect())
        .unwrap_or_default()
}

/// Resolve o CLI no ambiente real (PATH, `%APPDATA%\npm`, `~\.local\bin`, `npm root -g`).
pub fn resolve(cli: &Cli, requested: &str) -> Result<Launcher, String> {
    let mut s = Search {
        path_dirs: env_dirs("PATH"),
        ..Search::default()
    };
    if let Some(appdata) = std::env::var_os("APPDATA") {
        let npm = PathBuf::from(appdata).join("npm");
        s.node_roots.push(npm.join("node_modules"));
        s.extra_dirs.push(npm);
    }
    if let Some(home) = std::env::var_os("USERPROFILE") {
        s.extra_dirs
            .push(PathBuf::from(home).join(".local").join("bin"));
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let local = PathBuf::from(local);
        s.extra_dirs
            .extend(cli.local_dirs.iter().map(|d| local.join(d)));
    }
    match find(cli, requested, &s) {
        Ok(l) => Ok(l),
        Err(first) => {
            // Último recurso: perguntar ao npm onde ficam os pacotes globais.
            if let Some(root) = npm_root_global() {
                s.extra_dirs.extend(root.parent().map(Path::to_path_buf));
                s.node_roots.push(root);
                find(cli, requested, &s).map_err(|_| first)
            } else {
                Err(first)
            }
        }
    }
    .and_then(|l| usable(cli, l, false))
}

fn npm_root_global() -> Option<PathBuf> {
    let mut cmd = std::process::Command::new("npm");
    cmd.args(["root", "-g"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let line = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!line.is_empty()).then(|| PathBuf::from(line))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct Tmp(PathBuf);
    impl Tmp {
        fn new(name: &str) -> Self {
            let p = std::env::temp_dir()
                .join(format!("spark-claude-path-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            Tmp(p)
        }
        fn touch(&self, rel: &str) -> PathBuf {
            let p = self.0.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, "x").unwrap();
            p
        }
        fn pkg_json(&self, rel: &str, bin: &str) {
            let p = self.0.join(rel);
            fs::create_dir_all(&p).unwrap();
            fs::write(p.join("package.json"), format!(r#"{{"bin":{bin}}}"#)).unwrap();
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn search(dirs: &[&Path]) -> Search {
        Search {
            path_dirs: dirs.iter().map(|d| d.to_path_buf()).collect(),
            ..Search::default()
        }
    }

    fn norm(p: &std::ffi::OsStr) -> String {
        p.to_string_lossy().replace('\\', "/")
    }

    const PKG: &str = "node_modules/@anthropic-ai/claude-code";

    #[test]
    fn native_exe_wins_over_shims() {
        let t = Tmp::new("native");
        let exe = t.touch("bin/claude.exe");
        t.touch("bin/claude.cmd");
        t.touch("bin/claude.ps1");
        let l = resolve_with(&CLAUDE, "claude", &search(&[&t.0.join("bin")])).unwrap();
        assert_eq!(l, Launcher::exe(exe));
    }

    #[test]
    fn npm_shim_with_js_entrypoint_uses_node() {
        let t = Tmp::new("npmjs");
        t.touch("npm/claude.cmd");
        t.touch("npm/claude.ps1");
        t.touch("npm/claude");
        let cli = t.touch(&format!("npm/{PKG}/cli.js"));
        t.pkg_json(&format!("npm/{PKG}"), r#"{"claude":"cli.js"}"#);
        let node = t.touch("node/node.exe");
        let l = resolve_with(
            &CLAUDE,
            "claude",
            &search(&[&t.0.join("npm"), &t.0.join("node")]),
        )
        .unwrap();
        assert_eq!(l.program, node);
        assert_eq!(l.prefix_args.len(), 1);
        assert_eq!(norm(&l.prefix_args[0]), norm(cli.as_os_str()));
    }

    #[test]
    fn npm_shim_with_native_binary_in_package() {
        let t = Tmp::new("npmexe");
        t.touch("npm/claude.ps1");
        let exe = t.touch(&format!("npm/{PKG}/bin/claude.exe"));
        t.pkg_json(&format!("npm/{PKG}"), r#""bin/claude.exe""#);
        let l = resolve_with(&CLAUDE, "claude", &search(&[&t.0.join("npm")])).unwrap();
        assert_eq!(l, Launcher::exe(exe));
    }

    #[test]
    fn unix_style_layout_lib_node_modules() {
        let t = Tmp::new("lib");
        t.touch("prefix/bin/claude");
        let cli = t.touch("prefix/lib/node_modules/@anthropic-ai/claude-code/cli.js");
        t.pkg_json(
            "prefix/lib/node_modules/@anthropic-ai/claude-code",
            r#"{"claude":"cli.js"}"#,
        );
        let node = t.touch("n/node.exe");
        let l = resolve_with(
            &CLAUDE,
            "claude",
            &search(&[&t.0.join("prefix/bin"), &t.0.join("n")]),
        )
        .unwrap();
        assert_eq!(l.program, node);
        assert_eq!(l.prefix_args.len(), 1);
        assert_eq!(norm(&l.prefix_args[0]), norm(cli.as_os_str()));
    }

    #[test]
    fn package_without_shim_found_via_node_roots() {
        let t = Tmp::new("roots");
        let cli = t.touch(&format!("g/{PKG}/cli.js"));
        t.pkg_json(&format!("g/{PKG}"), r#"{"claude":"cli.js"}"#);
        let node = t.touch("n/node.exe");
        let mut s = search(&[&t.0.join("n")]);
        s.node_roots.push(t.0.join("g/node_modules"));
        let l = resolve_with(&CLAUDE, "claude", &s).unwrap();
        assert_eq!(l.program, node);
        assert_eq!(l.prefix_args.len(), 1);
        assert_eq!(norm(&l.prefix_args[0]), norm(cli.as_os_str()));
    }

    #[test]
    fn extra_dirs_come_after_path() {
        let t = Tmp::new("extra");
        let a = t.touch("a/claude.exe");
        t.touch("b/claude.exe");
        let mut s = search(&[&t.0.join("a")]);
        s.extra_dirs.push(t.0.join("b"));
        assert_eq!(
            resolve_with(&CLAUDE, "claude", &s).unwrap(),
            Launcher::exe(a)
        );
        let mut s = search(&[]);
        s.extra_dirs.push(t.0.join("b"));
        assert!(resolve_with(&CLAUDE, "claude", &s).is_ok());
    }

    #[test]
    fn explicit_ps1_path_is_resolved() {
        let t = Tmp::new("explicit");
        let shim = t.touch("npm/claude.ps1");
        let cli = t.touch(&format!("npm/{PKG}/cli.js"));
        t.pkg_json(&format!("npm/{PKG}"), r#"{"claude":"cli.js"}"#);
        let node = t.touch("n/node.exe");
        let l = resolve_with(&CLAUDE, shim.to_str().unwrap(), &search(&[&t.0.join("n")])).unwrap();
        assert_eq!(l.program, node);
        assert_eq!(l.prefix_args.len(), 1);
        assert_eq!(norm(&l.prefix_args[0]), norm(cli.as_os_str()));
    }

    #[test]
    fn missing_node_is_a_clear_error() {
        let t = Tmp::new("nonode");
        t.touch("npm/claude.cmd");
        t.touch(&format!("npm/{PKG}/cli.js"));
        t.pkg_json(&format!("npm/{PKG}"), r#"{"claude":"cli.js"}"#);
        let e = resolve_with(&CLAUDE, "claude", &search(&[&t.0.join("npm")])).unwrap_err();
        assert!(e.contains("Node.js"), "{e}");
    }

    #[test]
    fn shim_without_package_is_an_error() {
        let t = Tmp::new("orphan");
        t.touch("npm/claude.cmd");
        let e = resolve_with(&CLAUDE, "claude", &search(&[&t.0.join("npm")])).unwrap_err();
        assert!(e.starts_with(CLAUDE.not_found), "{e}");
    }

    #[test]
    fn opencode_versions_accepted() {
        assert_eq!(line_of("1.19.6"), Ok(OpenCodeLine::V1));
        assert_eq!(line_of("2.6.7"), Ok(OpenCodeLine::V2));
        assert_eq!(line_of("2.7.0-beta.1"), Ok(OpenCodeLine::V2));
        for v in ["2.6.6", "2.0.0", "3.0.0", "0.9.0"] {
            let e = line_of(v).unwrap_err();
            assert!(e.contains("ainda não é compatível"), "{e}");
        }
    }

    /// Instala um pacote do OpenCode com shim, como o npm faz.
    fn opencode_package(t: &Tmp, name: &str, version: &str) -> PathBuf {
        t.touch("npm/opencode.cmd");
        let exe = t.touch(&format!("npm/node_modules/{name}/bin/opencode.exe"));
        fs::write(
            t.0.join(format!("npm/node_modules/{name}/package.json")),
            format!(
                r#"{{"name":"{name}","version":"{version}","bin":{{"opencode":"bin/opencode.exe"}}}}"#
            ),
        )
        .unwrap();
        exe
    }

    #[test]
    fn opencode_is_found_in_either_package() {
        for (name, version, line) in [
            ("@opencode/cli", "2.6.7", OpenCodeLine::V2),
            ("opencode-ai", "1.19.6", OpenCodeLine::V1),
        ] {
            let t = Tmp::new(&format!("oc-{version}"));
            let exe = opencode_package(&t, name, version);
            let l = resolve_with(&OPENCODE, "opencode", &search(&[&t.0.join("npm")])).unwrap();
            assert_eq!((l.program, l.opencode), (exe, Some(line)));
        }
    }

    #[test]
    fn unsupported_opencode_is_not_reported_as_missing() {
        let t = Tmp::new("oc-novo");
        opencode_package(&t, "@opencode/cli", "3.0.0");
        let e = resolve_with(&OPENCODE, "opencode", &search(&[&t.0.join("npm")])).unwrap_err();
        assert!(e.starts_with("OpenCode 3.0.0 ainda não"), "{e}");
        assert!(!e.contains("encontrado"), "{e}");
    }

    #[test]
    fn shim_decides_between_the_two_packages() {
        for (ext, name, line) in [
            ("cmd", "opencode-ai", OpenCodeLine::V1),
            ("ps1", "@opencode/cli", OpenCodeLine::V2),
        ] {
            let t = Tmp::new(&format!("oc-ambos-{ext}"));
            opencode_package(&t, "@opencode/cli", "2.6.7");
            opencode_package(&t, "opencode-ai", "1.19.6");
            fs::remove_file(t.0.join("npm/opencode.cmd")).unwrap();
            let target = name.replace('/', "\\");
            fs::write(
                t.0.join(format!("npm/opencode.{ext}")),
                format!("\"%dp0%\\node_modules\\{target}\\bin\\opencode.exe\" %*"),
            )
            .unwrap();
            let l = resolve_with(&OPENCODE, "opencode", &search(&[&t.0.join("npm")])).unwrap();
            assert_eq!(l.opencode, Some(line), "{name}");
        }
    }

    /// Sem `package.json`: uma sonda só, em outra thread; a consulta rápida não espera o programa lento.
    #[cfg(windows)]
    #[test]
    fn version_probe_runs_once_and_quick_lookup_does_not_wait() {
        let t = Tmp::new("oc-sonda");
        let count = t.0.join("sondas");
        let script = t.0.join("opencode.cmd");
        fs::write(
            &script,
            format!(
                "@echo off\r\necho x>>\"{}\"\r\nping -n 4 127.0.0.1 >nul\r\necho opencode v2.6.7\r\n",
                count.display()
            ),
        )
        .unwrap();
        let launcher = Launcher::exe(&script);
        let started = Instant::now();
        let quick = usable(&OPENCODE, launcher.clone(), true).unwrap();
        assert_eq!(quick.opencode, None);
        assert!(started.elapsed() < Duration::from_millis(2500));
        for quick in [false, true] {
            let l = usable(&OPENCODE, launcher.clone(), quick).unwrap();
            assert_eq!(l.opencode, Some(OpenCodeLine::V2));
        }
        assert_eq!(fs::read_to_string(&count).unwrap().lines().count(), 1);
    }

    #[test]
    fn nothing_found() {
        let t = Tmp::new("empty");
        let e = resolve_with(&CLAUDE, "claude", &search(&[&t.0])).unwrap_err();
        assert_eq!(e, CLAUDE.not_found);
    }
}
