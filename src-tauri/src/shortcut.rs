//! O atalho global escolhido pelo usuário: validação, registro no Windows, troca sem reiniciar e os
//! comandos da página Atalhos. O que o atalho faz (toque, segurar para falar) fica em `lib.rs`.

use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard};
use tauri::menu::MenuItem;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Modifiers, Shortcut, ShortcutState};

static CURRENT: LazyLock<Mutex<Shortcut>> = LazyLock::new(|| Mutex::new(default_shortcut()));
/// Uma troca por vez. Registrar espera a thread principal: nunca trave isto nela.
static CHANGING: Mutex<()> = Mutex::new(());
/// A página Atalhos está esperando a combinação nova.
static CAPTURING: AtomicBool = AtomicBool::new(false);

/// Item "Abrir Spark" da bandeja, que mostra o atalho.
pub struct TrayOpen(pub MenuItem<tauri::Wry>);

#[derive(Debug, Clone, Serialize)]
pub struct HotkeyStatus {
    label: String,
    is_default: bool,
    /// `false`: o Windows recusou o registro (outro programa usa a combinação).
    registered: bool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn default_shortcut() -> Shortcut {
    Shortcut::new(Some(Modifiers::CONTROL), Code::Space)
}

pub fn current() -> Shortcut {
    *lock(&CURRENT)
}

/// Código virtual do Windows e nome da tecla. `None` = tecla não aceita. Ficam de fora a pontuação (muda de
/// lugar conforme o teclado), o teclado numérico (muda com o Num Lock) e teclas de edição como Enter e Tab.
fn key_info(code: Code) -> Option<(i32, String)> {
    let name = code.to_string();
    for prefix in ["Key", "Digit"] {
        if let Some(&[c]) = name.strip_prefix(prefix).map(str::as_bytes) {
            return Some((i32::from(c), char::from(c).to_string()));
        }
    }
    if let Some(n) = function_key(code) {
        return Some((0x70 + n - 1, name));
    }
    let (vk, label) = match code {
        Code::Space => (0x20, "Espaço"),
        Code::PageUp => (0x21, "Page Up"),
        Code::PageDown => (0x22, "Page Down"),
        Code::End => (0x23, "End"),
        Code::Home => (0x24, "Home"),
        Code::ArrowLeft => (0x25, "Seta para a esquerda"),
        Code::ArrowUp => (0x26, "Seta para cima"),
        Code::ArrowRight => (0x27, "Seta para a direita"),
        Code::ArrowDown => (0x28, "Seta para baixo"),
        Code::Insert => (0x2D, "Insert"),
        _ => return None,
    };
    Some((vk, label.into()))
}

/// F1 a F24.
fn function_key(code: Code) -> Option<i32> {
    let n = code.to_string().strip_prefix('F')?.parse().ok()?;
    (1..=24).contains(&n).then_some(n)
}

fn label(s: &Shortcut) -> String {
    let mut parts = Vec::new();
    for (m, name) in [
        (Modifiers::CONTROL, "Ctrl"),
        (Modifiers::ALT, "Alt"),
        (Modifiers::SHIFT, "Shift"),
    ] {
        if s.mods.contains(m) {
            parts.push(name.to_string());
        }
    }
    parts.push(key_info(s.key).map_or_else(|| s.key.to_string(), |(_, name)| name));
    parts.join("+")
}

/// Lê e valida uma combinação ("control+alt+KeyK"). O atalho vale em todos os programas: não pode ser uma
/// tecla de digitação sozinha nem tirar do usuário comandos como copiar e colar.
fn parse(text: &str) -> Result<Shortcut, String> {
    const UNSUPPORTED: &str =
        "Essa tecla não pode ser usada. Tente uma letra, um número, Espaço ou F1 a F24.";
    let s: Shortcut = text.parse().map_err(|_| UNSUPPORTED.to_string())?;
    if key_info(s.key).is_none() {
        return Err(UNSUPPORTED.into());
    }
    if s.mods.contains(Modifiers::SUPER) {
        return Err("A tecla Windows é reservada ao sistema. Use Ctrl ou Alt.".into());
    }
    if !s.mods.intersects(Modifiers::CONTROL | Modifiers::ALT) && function_key(s.key).is_none() {
        return Err("Inclua Ctrl ou Alt na combinação.".into());
    }
    let essential = s.mods == Modifiers::CONTROL
        && matches!(
            s.key,
            Code::KeyA | Code::KeyC | Code::KeyS | Code::KeyV | Code::KeyX | Code::KeyZ
        );
    if essential || (s.mods == Modifiers::ALT && s.key == Code::F4) {
        return Err(format!(
            "{} já tem uso em quase todos os programas. Escolha outra.",
            label(&s)
        ));
    }
    Ok(s)
}

/// O atalho salvo; ausente ou inválido = o padrão.
fn from_saved(saved: Option<&str>) -> Shortcut {
    let Some(text) = saved else {
        return default_shortcut();
    };
    parse(text).unwrap_or_else(|e| {
        log::warn!("atalho salvo inválido ({e}); usando o padrão");
        default_shortcut()
    })
}

/// Registra o atalho salvo. Depois de `voice::setup`, que carrega o settings.json.
pub fn setup(app: &AppHandle) {
    let shortcut = from_saved(crate::voice::saved_hotkey(app).as_deref());
    *lock(&CURRENT) = shortcut;
    if let Err(e) = app.global_shortcut().register(shortcut) {
        // Outro programa pode já usar o atalho; a bandeja continua funcionando.
        log::warn!("não foi possível registrar {}: {e}", label(&shortcut));
    }
    update_tray(app);
}

fn update_tray(app: &AppHandle) {
    if let Some(item) = app.try_state::<TrayOpen>() {
        let _ = item.0.set_text(tray_text());
    }
}

pub fn tray_text() -> String {
    format!("Abrir Spark  ({})", label(&current()))
}

/// Com a página Atalhos esperando uma combinação, apertar o atalho atual não abre nem fecha nada: só avisa a
/// interface (o Windows não entrega essas teclas a ela). Vale apenas com o painel aberto, para uma captura
/// esquecida nunca deixar o atalho mudo.
pub fn intercepted(app: &AppHandle, state: ShortcutState) -> bool {
    if !CAPTURING.load(Ordering::Acquire) || !crate::island::is_engaged(app) {
        return false;
    }
    if state == ShortcutState::Pressed {
        let _ = app.emit("spark://hotkey-pressed", ());
    }
    true
}

/// As teclas do atalho estão realmente pressionadas agora? (fora do Windows: assume que sim).
#[cfg(windows)]
pub fn physically_held() -> bool {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetAsyncKeyState(vkey: i32) -> i16;
    }
    // SAFETY: função Win32 sem ponteiros; só lê o estado do teclado.
    let down = |vk: i32| unsafe { GetAsyncKeyState(vk) < 0 };
    let s = current();
    [
        (Modifiers::SHIFT, 0x10),
        (Modifiers::CONTROL, 0x11),
        (Modifiers::ALT, 0x12),
    ]
    .into_iter()
    .all(|(m, vk)| !s.mods.contains(m) || down(vk))
        && key_info(s.key).is_none_or(|(vk, _)| down(vk))
}

#[cfg(not(windows))]
pub fn physically_held() -> bool {
    true
}

/// Registra o novo, grava e só então solta o antigo: qualquer falha deixa o antigo valendo.
fn change(app: &AppHandle, new: Shortcut) -> Result<(), String> {
    let _turn = lock(&CHANGING);
    let shortcuts = app.global_shortcut();
    let old = current();
    let added = !shortcuts.is_registered(new);
    if added {
        shortcuts.register(new).map_err(|e| {
            log::warn!("não foi possível registrar {}: {e}", label(&new));
            format!(
                "{} já é usado pelo Windows ou por outro programa.",
                label(&new)
            )
        })?;
    }
    if new == old {
        return Ok(());
    }
    let saved = (new != default_shortcut()).then(|| new.to_string());
    if let Err(e) = crate::voice::save_hotkey(app, saved) {
        if added {
            let _ = shortcuts.unregister(new);
        }
        return Err(e);
    }
    *lock(&CURRENT) = new;
    crate::hotkey_reset(app);
    if shortcuts.is_registered(old)
        && let Err(e) = shortcuts.unregister(old)
    {
        log::warn!("não foi possível soltar {}: {e}", label(&old));
    }
    update_tray(app);
    Ok(())
}

#[tauri::command]
pub fn hotkey_status(app: AppHandle) -> HotkeyStatus {
    let s = current();
    HotkeyStatus {
        label: label(&s),
        is_default: s == default_shortcut(),
        registered: app.global_shortcut().is_registered(s),
    }
}

/// Troca o atalho; `null` = o padrão. Fora da thread principal: grava no disco e espera o registro.
#[tauri::command]
pub async fn set_hotkey(app: AppHandle, hotkey: Option<String>) -> Result<HotkeyStatus, String> {
    let new = hotkey.as_deref().map_or(Ok(default_shortcut()), parse)?;
    let worker = app.clone();
    tauri::async_runtime::spawn_blocking(move || change(&worker, new))
        .await
        .map_err(|e| e.to_string())??;
    Ok(hotkey_status(app))
}

/// A página Atalhos começou ou parou de esperar uma combinação.
#[tauri::command]
pub fn hotkey_capture(active: bool) {
    CAPTURING.store(active, Ordering::Release);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepted_combinations_have_a_label_and_survive_the_file() {
        for (text, name, vk) in [
            ("control+Space", "Ctrl+Espaço", 0x20),
            ("control+alt+shift+KeyK", "Ctrl+Alt+Shift+K", 0x4B),
            ("alt+Digit1", "Alt+1", 0x31),
            ("F9", "F9", 0x78),
            ("shift+F24", "Shift+F24", 0x87),
            ("alt+ArrowUp", "Alt+Seta para cima", 0x26),
        ] {
            let s = parse(text).unwrap();
            assert_eq!(label(&s), name);
            assert_eq!(key_info(s.key).unwrap().0, vk, "{text}");
            assert_eq!(parse(&s.to_string()), Ok(s), "ida e volta: {text}");
        }
    }

    #[test]
    fn combinations_that_would_hurt_other_programs_are_refused() {
        for text in [
            "",
            "KeyA",
            "Space",
            "shift+KeyA",
            "super+KeyJ",
            "control+KeyC",
            "control+KeyV",
            "alt+F4",
            "control+Enter",
            "alt+Tab",
            "control+Numpad1",
            "control+Comma",
            "control",
            "control+foo",
        ] {
            assert!(parse(text).is_err(), "{text}");
        }
        assert!(parse("control+shift+KeyC").is_ok(), "só Ctrl+C é reservado");
    }

    #[test]
    fn missing_or_invalid_saved_hotkey_is_the_default() {
        for saved in [None, Some(""), Some("KeyA"), Some("lixo")] {
            assert_eq!(from_saved(saved), default_shortcut(), "{saved:?}");
        }
        assert_eq!(label(&from_saved(Some("alt+KeyS"))), "Alt+S");
    }
}
