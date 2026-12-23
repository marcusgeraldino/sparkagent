//! Configuração remota do OpenCode. Ela entra antes da nossa, e por isso as políticas dela vencem as nossas; a da
//! 1.x e a de `auth login <url>` ainda declaram MCPs locais, que rodam programas. Não há como barrar com
//! segurança: havendo, o Spark não inicia o OpenCode. Só leitura, sem tocar em login nem em dados.

use super::config::real_home;
use crate::launcher::OpenCodeLine;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Novas tentativas de leitura do banco, a cada 200 ms.
const RETRIES: u32 = 15;

const WELLKNOWN: &str = "O OpenCode está ligado a uma configuração remota (`opencode auth login <url>`), que pode \
    rodar programas e liberar ações que o Spark não consegue barrar. Para usá-lo aqui, rode `opencode auth logout`.";
const ORGANIZATION: &str = "O OpenCode está com uma organização do Console ativa, cuja configuração o Spark não \
    consegue barrar. Para usá-lo aqui, rode `opencode console logout`.";

fn unreadable(why: impl std::fmt::Display) -> String {
    log::warn!("configuração remota do OpenCode não conferida: {why}");
    "Não consegui conferir se o OpenCode usa configuração remota. Tente de novo.".into()
}

/// Onde está o que se confere: o mesmo que o processo do OpenCode vai ler.
pub(super) struct Places {
    pub data: PathBuf,
    pub database: PathBuf,
    /// Só a 1.x: o `auth.json` inteiro, quando vem pelo ambiente.
    pub auth_content: Option<String>,
}

impl Places {
    pub fn from_env() -> Self {
        let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty());
        let data = var("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| real_home().join(".local/share"))
            .join("opencode");
        let database = data.join(var("OPENCODE_DB").unwrap_or_else(|| "opencode.db".into()));
        Places {
            data,
            database,
            auth_content: std::env::var("OPENCODE_AUTH_CONTENT").ok(),
        }
    }
}

/// `Err` com a frase para o usuário se há configuração remota, ou se não deu para conferir.
pub(super) fn check(line: OpenCodeLine, places: &Places) -> Result<(), String> {
    match line {
        OpenCodeLine::V1 => check_v1(places),
        OpenCodeLine::V2 => check_v2(places),
    }
}

/// Tem entrada `wellknown` no `auth.json` da 1.x?
fn legacy_wellknown(text: Option<&str>) -> Result<bool, String> {
    let Some(text) = text.filter(|t| !t.trim().is_empty()) else {
        return Ok(false);
    };
    let auth: Value = serde_json::from_str(text).map_err(unreadable)?;
    Ok(auth
        .as_object()
        .is_some_and(|o| o.values().any(|v| v["type"] == "wellknown")))
}

fn auth_file(data: &Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(data.join("auth.json")) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(unreadable(e)),
    }
}

fn check_v1(places: &Places) -> Result<(), String> {
    if legacy_wellknown(places.auth_content.as_deref())?
        || legacy_wellknown(auth_file(&places.data)?.as_deref())?
    {
        return Err(WELLKNOWN.into());
    }
    let org = column(
        &places.database,
        "SELECT active_org_id FROM account_state WHERE active_org_id IS NOT NULL AND active_org_id <> ''",
    )?;
    match org {
        Some(rows) if !rows.is_empty() => Err(ORGANIZATION.into()),
        _ => Ok(()),
    }
}

/// Na 2.x uma fonte remota só entrega configuração com o login dela guardado.
fn check_v2(places: &Places) -> Result<(), String> {
    let sources = column(
        &places.database,
        "SELECT value FROM kv WHERE key = 'wellknown:sources'",
    )?;
    let logins = column(
        &places.database,
        "SELECT integration_id FROM credential WHERE integration_id IS NOT NULL",
    )?;
    let (Some(sources), Some(logins)) = (sources, logins) else {
        // Banco ainda por criar ou da 1.x: a primeira abertura importa o `auth.json`.
        return match legacy_wellknown(auth_file(&places.data)?.as_deref())? {
            true => Err(WELLKNOWN.into()),
            false => Ok(()),
        };
    };
    for text in sources {
        let origins: Vec<String> = serde_json::from_str(&text).map_err(unreadable)?;
        if origins.iter().any(|o| logins.contains(o)) {
            return Err(WELLKNOWN.into());
        }
    }
    Ok(())
}

/// A primeira coluna da consulta. `None`: não há banco ou a tabela.
fn column(database: &Path, sql: &str) -> Result<Option<Vec<String>>, String> {
    if !database.try_exists().map_err(unreadable)? {
        return Ok(None);
    }
    let mut tries = 0;
    loop {
        match sqlite::query(database, sql) {
            Ok(rows) => return Ok(Some(rows)),
            Err(e) if e.contains("no such table") => return Ok(None),
            // Logo depois de um OpenCode ser morto, a leitura falha até o Windows soltar os arquivos dele.
            Err(e) if tries < RETRIES => {
                log::debug!("banco do OpenCode ocupado: {e}");
                tries += 1;
                std::thread::sleep(Duration::from_millis(200));
            }
            Err(e) => return Err(unreadable(e)),
        }
    }
}

/// O SQLite que vem com o Windows, para não carregar outro no executável.
#[cfg(windows)]
pub(super) mod sqlite {
    use std::ffi::{CStr, CString, c_char, c_int, c_void};
    use std::path::Path;

    const OK: c_int = 0;
    const ROW: c_int = 100;
    const DONE: c_int = 101;
    const READ_ONLY: c_int = 0x1;
    #[cfg(test)]
    const READ_WRITE: c_int = 0x2;

    #[link(name = "winsqlite3")]
    unsafe extern "system" {
        fn sqlite3_open_v2(
            name: *const c_char,
            db: *mut *mut c_void,
            flags: c_int,
            vfs: *const c_char,
        ) -> c_int;
        fn sqlite3_busy_timeout(db: *mut c_void, ms: c_int) -> c_int;
        fn sqlite3_prepare_v2(
            db: *mut c_void,
            sql: *const c_char,
            len: c_int,
            statement: *mut *mut c_void,
            tail: *mut *const c_char,
        ) -> c_int;
        fn sqlite3_step(statement: *mut c_void) -> c_int;
        fn sqlite3_column_text(statement: *mut c_void, column: c_int) -> *const c_char;
        fn sqlite3_finalize(statement: *mut c_void) -> c_int;
        fn sqlite3_errmsg(db: *mut c_void) -> *const c_char;
        fn sqlite3_close(db: *mut c_void) -> c_int;
    }

    fn run(database: &Path, sql: &str, flags: c_int) -> Result<Vec<String>, String> {
        let name = database.to_str().ok_or("caminho do banco inválido")?;
        let name = CString::new(name).map_err(|e| e.to_string())?;
        let sql = CString::new(sql).map_err(|e| e.to_string())?;
        // SAFETY: os ponteiros valem durante cada chamada; o que é aberto aqui é fechado aqui.
        unsafe {
            let mut db = std::ptr::null_mut();
            let mut statement = std::ptr::null_mut();
            let mut rows = Vec::new();
            let mut code = sqlite3_open_v2(name.as_ptr(), &mut db, flags, std::ptr::null());
            if code == OK {
                sqlite3_busy_timeout(db, 3000);
                code =
                    sqlite3_prepare_v2(db, sql.as_ptr(), -1, &mut statement, std::ptr::null_mut());
            }
            if code == OK {
                loop {
                    code = sqlite3_step(statement);
                    if code != ROW {
                        break;
                    }
                    let text = sqlite3_column_text(statement, 0);
                    if !text.is_null() {
                        rows.push(CStr::from_ptr(text).to_string_lossy().into_owned());
                    }
                }
            }
            let result = if code == DONE {
                Ok(rows)
            } else if db.is_null() {
                Err(format!("sqlite {code}"))
            } else {
                Err(CStr::from_ptr(sqlite3_errmsg(db))
                    .to_string_lossy()
                    .into_owned())
            };
            sqlite3_finalize(statement);
            sqlite3_close(db);
            result
        }
    }

    pub fn query(database: &Path, sql: &str) -> Result<Vec<String>, String> {
        run(database, sql, READ_ONLY)
    }

    /// Só os testes escrevem, em bancos isolados.
    #[cfg(test)]
    pub fn execute(database: &Path, sql: &str) -> Result<(), String> {
        run(database, sql, READ_WRITE).map(drop)
    }
}

#[cfg(not(windows))]
pub(super) mod sqlite {
    pub fn query(_: &std::path::Path, _: &str) -> Result<Vec<String>, String> {
        Err("leitura do banco só no Windows".into())
    }
}
