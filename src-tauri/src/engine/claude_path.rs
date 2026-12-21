//! Resolução do Claude CLI para algo que o `CreateProcess` executa de verdade.
//!
//! O que o `PATH` acha nem sempre é executável: a instalação via npm cria shims (`claude.cmd`, `claude.ps1`,
//! `claude` sem extensão) que só o shell entende. Ordem de preferência:
//! 1. `claude.exe` nativo (instalador oficial em `~\.local\bin`, ou o binário que o pacote npm traz em `bin/`);
//! 2. `node` + o entrypoint JS do pacote `@anthropic-ai/claude-code` (instalação npm antiga).
//!
//! A lógica é pura sobre listas de diretórios (testável com diretórios temporários); `resolve_claude` só
//! monta essas listas a partir do ambiente real.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

const PACKAGE: [&str; 2] = ["@anthropic-ai", "claude-code"];

/// Programa + argumentos iniciais que lançam o Claude CLI (ex.: `node` + `cli.js`).
#[derive(Debug, Clone, PartialEq)]
pub struct Launcher {
    pub program: PathBuf,
    pub prefix_args: Vec<OsString>,
}

impl Launcher {
    pub fn exe(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            prefix_args: Vec::new(),
        }
    }
}

impl From<&str> for Launcher {
    fn from(s: &str) -> Self {
        Self::exe(s)
    }
}

pub const NOT_FOUND: &str =
    "Claude CLI não encontrado — instale o Claude Code e rode `claude` uma vez para logar";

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

pub fn resolve_with(requested: &str, s: &Search) -> Result<Launcher, String> {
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
        match launcher_for(&c, s) {
            Ok(l) => return Ok(l),
            Err(e) => why.push(e),
        }
    }
    // Sem shim: o pacote npm direto nos diretórios globais.
    if !explicit {
        for root in &s.node_roots {
            let pkg = package_dir(root);
            if pkg.is_dir() {
                match from_package(&pkg, s) {
                    Ok(l) => return Ok(l),
                    Err(e) => why.push(e),
                }
            }
        }
    }
    Err(match why.into_iter().next() {
        Some(first) => format!("{NOT_FOUND} ({first})"),
        None => NOT_FOUND.to_string(),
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

fn package_dir(node_modules: &Path) -> PathBuf {
    node_modules.join(PACKAGE[0]).join(PACKAGE[1])
}

fn launcher_for(file: &Path, s: &Search) -> Result<Launcher, String> {
    let ext = file
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase());
    match ext.as_deref() {
        Some("exe") => Ok(Launcher::exe(file)),
        Some("js" | "mjs" | "cjs") => Ok(Launcher {
            program: find_node(s)?,
            prefix_args: vec![file.as_os_str().to_owned()],
        }),
        // Shim do npm (`.cmd`, `.ps1`, `.bat` ou sem extensão): o pacote está ao lado ou em `../lib`.
        _ => {
            let dir = file.parent().unwrap_or(Path::new(""));
            let lib = dir.parent().map(|p| p.join("lib").join("node_modules"));
            for nm in std::iter::once(dir.join("node_modules")).chain(lib) {
                let pkg = package_dir(&nm);
                if pkg.is_dir() {
                    return from_package(&pkg, s);
                }
            }
            Err(format!(
                "{} é um atalho do npm, mas o pacote @anthropic-ai/claude-code não está ao lado dele",
                file.display()
            ))
        }
    }
}

/// Entrypoint declarado em `bin` do `package.json`: `.exe` nativo, ou JS que roda com `node`.
fn from_package(pkg: &Path, s: &Search) -> Result<Launcher, String> {
    let text = std::fs::read_to_string(pkg.join("package.json"))
        .map_err(|e| format!("package.json de {}: {e}", pkg.display()))?;
    let json: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("package.json inválido: {e}"))?;
    let bin = match &json["bin"] {
        serde_json::Value::String(p) => Some(p.as_str()),
        serde_json::Value::Object(m) => m.get("claude").and_then(|v| v.as_str()),
        _ => None,
    }
    .ok_or_else(|| format!("package.json de {} sem `bin`", pkg.display()))?;
    let entry = pkg.join(bin);
    if !entry.is_file() {
        return Err(format!("entrypoint {} não existe", entry.display()));
    }
    launcher_for(&entry, s)
}

fn find_node(s: &Search) -> Result<PathBuf, String> {
    for dir in s.path_dirs.iter().chain(&s.extra_dirs) {
        let p = dir.join("node.exe");
        if p.is_file() {
            return Ok(p);
        }
    }
    Err("o Claude Code instalado via npm precisa do Node.js, que não está no PATH".into())
}

fn env_dirs(var: &str) -> Vec<PathBuf> {
    std::env::var_os(var)
        .map(|v| std::env::split_paths(&v).collect())
        .unwrap_or_default()
}

/// Resolve o Claude CLI no ambiente real (PATH, `%APPDATA%\npm`, `~\.local\bin`, `npm root -g`).
pub fn resolve_claude(requested: &str) -> Result<Launcher, String> {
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
    match resolve_with(requested, &s) {
        Ok(l) => Ok(l),
        Err(first) => {
            // Último recurso: perguntar ao npm onde ficam os pacotes globais.
            if let Some(root) = npm_root_global() {
                s.extra_dirs.extend(root.parent().map(Path::to_path_buf));
                s.node_roots.push(root);
                resolve_with(requested, &s).map_err(|_| first)
            } else {
                Err(first)
            }
        }
    }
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
        let l = resolve_with("claude", &search(&[&t.0.join("bin")])).unwrap();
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
        let l = resolve_with("claude", &search(&[&t.0.join("npm"), &t.0.join("node")])).unwrap();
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
        let l = resolve_with("claude", &search(&[&t.0.join("npm")])).unwrap();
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
        let l = resolve_with("claude", &s).unwrap();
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
        assert_eq!(resolve_with("claude", &s).unwrap(), Launcher::exe(a));
        let mut s = search(&[]);
        s.extra_dirs.push(t.0.join("b"));
        assert!(resolve_with("claude", &s).is_ok());
    }

    #[test]
    fn explicit_ps1_path_is_resolved() {
        let t = Tmp::new("explicit");
        let shim = t.touch("npm/claude.ps1");
        let cli = t.touch(&format!("npm/{PKG}/cli.js"));
        t.pkg_json(&format!("npm/{PKG}"), r#"{"claude":"cli.js"}"#);
        let node = t.touch("n/node.exe");
        let l = resolve_with(shim.to_str().unwrap(), &search(&[&t.0.join("n")])).unwrap();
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
        let e = resolve_with("claude", &search(&[&t.0.join("npm")])).unwrap_err();
        assert!(e.contains("Node.js"), "{e}");
    }

    #[test]
    fn shim_without_package_is_an_error() {
        let t = Tmp::new("orphan");
        t.touch("npm/claude.cmd");
        let e = resolve_with("claude", &search(&[&t.0.join("npm")])).unwrap_err();
        assert!(e.starts_with(NOT_FOUND), "{e}");
    }

    #[test]
    fn nothing_found() {
        let t = Tmp::new("empty");
        let e = resolve_with("claude", &search(&[&t.0])).unwrap_err();
        assert_eq!(e, NOT_FOUND);
    }
}
