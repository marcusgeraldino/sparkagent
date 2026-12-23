//! Spark — núcleo do app: bandeja, atalho global e janela overlay (a "ilha", em [`island`]).
//! O motor de IA vive em [`engine`]; contrato em `docs/ARCHITECTURE.md`.

mod confirm;
mod display;
mod engine;
mod history;
mod island;
mod memory;
mod secrets;
mod settings;
mod shortcut;
mod updater;
mod vision;
mod voice;

use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::{
    AppHandle, Manager, RunEvent, WebviewWindow,
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
};
use tauri_plugin_global_shortcut::ShortcutState;

const OVERLAY: &str = "overlay";
/// Segurar o atalho por mais que isso = falar; menos = toque (ver [`island::tap`]).
const HOLD_TO_TALK: Duration = Duration::from_millis(300);

/// Se um Pressed chega com o atalho "preso" e sem eventos há mais que isso, o Released anterior se perdeu
/// (a repetição automática do teclado renova o relógio a cada ~30 ms).
const STALE_PRESS: Duration = Duration::from_millis(1000);

/// Estado do atalho (segurar para falar), atrás de UM mutex: toda transição é decidida sob o lock;
/// as ações (overlay, microfone) rodam depois, fora dele (mexer na janela com o lock travado
/// travaria a thread principal).
static HOTKEY: Mutex<Hotkey> = Mutex::new(Hotkey::new());

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    /// Passou `HOLD_TO_TALK`; a captura está sendo aberta. `released`: o usuário soltou nesse meio tempo.
    Starting {
        generation: u64,
        released: bool,
    },
    Talking,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Act {
    None,
    /// Toque curto: abre/fecha o overlay.
    Toggle,
    /// Soltou durante a captura: transcrever.
    Finish,
}

/// O que fazer depois de a captura abrir.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Started {
    /// Continua capturando (o usuário ainda segura).
    Keep,
    /// Soltou durante a abertura: finalizar já.
    FinishNow,
    /// Esc / nova ação invalidou: cancelar o que foi aberto.
    Abort,
}

/// Máquina de estados pura do atalho (testável sem Tauri nem teclado).
#[derive(Debug)]
struct Hotkey {
    down: bool,
    generation: u64,
    phase: Phase,
    /// O próximo Released não deve alternar o overlay (Esc ou captura abortada).
    ignore_release: bool,
    last_press: Option<Instant>,
}

impl Hotkey {
    const fn new() -> Self {
        Self {
            down: false,
            generation: 0,
            phase: Phase::Idle,
            ignore_release: false,
            last_press: None,
        }
    }

    /// Pressed. `phys_down`: estado físico do atalho. Devolve (release sintético recuperado, geração
    /// a agendar). `None` na geração = repetição automática, ignore.
    fn press(&mut self, now: Instant, phys_down: bool) -> (Act, Option<u64>) {
        let mut recovered = Act::None;
        if self.down {
            let gap_stale = self
                .last_press
                .is_some_and(|t| now.duration_since(t) > STALE_PRESS);
            if phys_down && !gap_stale {
                self.last_press = Some(now); // repetição automática
                return (Act::None, None);
            }
            // Released perdido: fecha o ciclo anterior (sem alternar o overlay fora de hora).
            recovered = match self.release() {
                Act::Finish => Act::Finish,
                _ => Act::None,
            };
        }
        self.down = true;
        self.last_press = Some(now);
        self.ignore_release = false;
        self.generation += 1;
        (recovered, Some(self.generation))
    }

    fn release(&mut self) -> Act {
        if !self.down {
            return Act::None;
        }
        self.down = false;
        if std::mem::take(&mut self.ignore_release) {
            return Act::None;
        }
        match self.phase {
            Phase::Idle => Act::Toggle,
            Phase::Starting { generation, .. } => {
                self.phase = Phase::Starting {
                    generation,
                    released: true,
                };
                Act::None // quem está abrindo a captura finaliza (`started`)
            }
            Phase::Talking => {
                self.phase = Phase::Idle;
                Act::Finish
            }
        }
    }

    /// Passou o tempo de segurar: `true` = comece a abrir a captura.
    fn hold_elapsed(&mut self, generation: u64) -> bool {
        if self.down && self.generation == generation && self.phase == Phase::Idle {
            self.phase = Phase::Starting {
                generation,
                released: false,
            };
            true
        } else {
            false
        }
    }

    /// A captura não deve abrir (tecla já solta fisicamente): encerra o ciclo sem alternar o overlay.
    fn abort_start(&mut self, generation: u64) {
        if matches!(self.phase, Phase::Starting { generation: g, .. } if g == generation) {
            self.phase = Phase::Idle;
            self.down = false;
            self.ignore_release = false;
        }
    }

    /// A captura terminou de abrir.
    fn started(&mut self, generation: u64) -> Started {
        match self.phase {
            Phase::Starting {
                generation: g,
                released,
            } if g == generation => {
                if released {
                    self.phase = Phase::Idle;
                    Started::FinishNow
                } else {
                    self.phase = Phase::Talking;
                    Started::Keep
                }
            }
            _ => Started::Abort,
        }
    }

    /// Esc / botão: o ciclo atual do atalho deixa de valer.
    fn invalidate(&mut self) {
        self.generation += 1;
        self.phase = Phase::Idle;
        self.ignore_release = self.down;
    }

    /// O atalho mudou: o Released do antigo não chega mais. `true` = havia uma captura aberta por ele.
    fn reset(&mut self) -> bool {
        let talking = self.phase == Phase::Talking;
        *self = Self {
            generation: self.generation + 1,
            ..Self::new()
        };
        talking
    }
}

fn hotkey() -> std::sync::MutexGuard<'static, Hotkey> {
    HOTKEY.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn hotkey_invalidate() {
    hotkey().invalidate();
}

pub(crate) fn hotkey_reset(app: &AppHandle) {
    let talking = hotkey().reset();
    if talking {
        voice::cancel(app);
    }
}

fn overlay(app: &AppHandle) -> Option<WebviewWindow> {
    app.get_webview_window(OVERLAY)
}

fn run_act(app: &AppHandle, act: Act) {
    match act {
        Act::None => {}
        Act::Toggle => island::tap(app),
        Act::Finish => voice::finish_listening(app),
    }
}

fn on_hotkey(app: &AppHandle, state: ShortcutState) {
    match state {
        ShortcutState::Pressed => {
            let (recovered, generation) =
                hotkey().press(Instant::now(), shortcut::physically_held());
            run_act(app, recovered);
            let Some(generation) = generation else { return };
            if !voice::available(app) {
                return; // sem voz: o atalho só alterna o overlay (no Released)
            }
            // Carrega a transcrição já no aperto: se for "segurar para falar", ela fica pronta
            // enquanto o usuário fala (~1,7 s de carga escondidos).
            voice::preload(app);
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(HOLD_TO_TALK).await;
                if !hotkey().hold_elapsed(generation) {
                    return;
                }
                // Um Released perdido deixaria a captura abrir com a tecla já solta.
                if !shortcut::physically_held() {
                    hotkey().abort_start(generation);
                    return;
                }
                show_overlay(&app, island::Reason::Voice);
                voice::listen_now(&app);
                let outcome = hotkey().started(generation);
                match outcome {
                    Started::Keep => {}
                    Started::FinishNow => voice::finish_listening(&app),
                    Started::Abort => voice::cancel(&app),
                }
            });
        }
        ShortcutState::Released => {
            let act = hotkey().release();
            run_act(app, act);
        }
    }
}

/// Mostra a ilha. O motivo decide a forma e se toma o foco (só texto e confirmação).
pub(crate) fn show_overlay(app: &AppHandle, reason: island::Reason) {
    island::show(app, reason);
    renew_activity(app);
}

/// Mostra o cartão do pedido `id`, se ele ainda estiver pendente.
pub(crate) fn show_confirm(app: &AppHandle, id: u64) {
    island::show_confirm(app, id);
    renew_activity(app);
}

/// Toda abertura adianta os modelos de voz e renova a atividade do monitor.
fn renew_activity(app: &AppHandle) {
    voice::preload(app);
    display::touch(true);
}

/// Recolhe a ilha para o repouso (a interface pediu); nega a confirmação pendente.
#[tauri::command]
fn hide_overlay(app: AppHandle) {
    island::dismiss(&app, false);
}

fn build_tray(app: &AppHandle) -> tauri::Result<Menu<tauri::Wry>> {
    let open = MenuItem::with_id(app, "open", shortcut::tray_text(), true, None::<&str>)?;
    app.manage(shortcut::TrayOpen(open.clone()));
    let reset = MenuItem::with_id(app, "reset", "Nova conversa", true, None::<&str>)?;
    let sep = PredefinedMenuItem::separator(app)?;
    let quit = MenuItem::with_id(app, "quit", "Sair", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open, &reset, &sep, &quit])?;

    TrayIconBuilder::with_id("spark-tray")
        .icon(
            app.default_window_icon()
                .cloned()
                .expect("ícone padrão ausente"),
        )
        .tooltip("Spark")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "open" => show_overlay(app, island::Reason::Text),
            "reset" => {
                let app = app.clone();
                tauri::async_runtime::spawn(async move { engine::reset(&app).await });
            }
            "quit" => app.exit(0),
            id if updater::is_tray_item(id) => updater::tray_clicked(app),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                island::tray_click(tray.app_handle());
            }
        })
        .build(app)?;
    Ok(menu)
}

/// Log em arquivo: `%LOCALAPPDATA%\com.spark.assistant\logs\spark.log`, nível info, ~500 KB por arquivo e UM
/// arquivo anterior datado (`KeepSome(2)`: no máximo ~1 MB no total). Nunca registra o conteúdo das conversas
/// (as transcrições só aparecem em `debug`, que fica desligado aqui).
fn log_plugin<R: tauri::Runtime>() -> tauri::plugin::TauriPlugin<R> {
    use tauri_plugin_log::{RotationStrategy, Target, TargetKind};
    let mut b = tauri_plugin_log::Builder::new()
        .level(log::LevelFilter::Info)
        // Bibliotecas ruidosas: só avisos e erros.
        .level_for("tao", log::LevelFilter::Warn)
        .level_for("wry", log::LevelFilter::Warn)
        .level_for("tracing", log::LevelFilter::Warn)
        .max_file_size(500_000)
        .rotation_strategy(RotationStrategy::KeepSome(2))
        .clear_targets()
        .target(Target::new(TargetKind::LogDir {
            file_name: Some("spark".into()),
        }));
    if cfg!(debug_assertions) {
        b = b.target(Target::new(TargetKind::Stdout));
    }
    b.build()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(log_plugin())
        .plugin(tauri_plugin_updater::Builder::new().build())
        // Uma segunda instância só abre o overlay da que já está rodando.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show_overlay(app, island::Reason::Text)
        }))
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, pressed, event| {
                    let state = event.state();
                    if *pressed == shortcut::current() && !shortcut::intercepted(app, state) {
                        on_hotkey(app, state);
                    }
                })
                .build(),
        )
        .setup(move |app| {
            let tray_menu = build_tray(app.handle())?;
            // Perder o foco recolhe a ilha, como um launcher (nunca com confirmação pendente).
            if let Some(win) = overlay(app.handle()) {
                let w = win.clone();
                win.on_window_event(move |e| match e {
                    tauri::WindowEvent::Focused(false) => island::on_blur(w.app_handle()),
                    tauri::WindowEvent::ScaleFactorChanged { .. } => {
                        island::on_scale_changed(w.app_handle())
                    }
                    // Alt+F4 destruiria a ilha e o Spark não a reabriria mais: só recolhe.
                    tauri::WindowEvent::CloseRequested { api, .. } => {
                        api.prevent_close();
                        island::dismiss(w.app_handle(), true);
                    }
                    _ => {}
                });
            }
            memory::setup(app.handle()); // antes do motor, que a consulta
            history::setup(app.handle());
            let settings = engine::setup(app.handle())?;
            voice::setup(app.handle(), settings);
            shortcut::setup(app.handle()); // depois da voz, que carrega o settings.json
            island::setup(app.handle()); // idem
            display::setup(app.handle());
            vision::setup(app.handle(), voice::screen_vision_enabled(app.handle()));
            updater::setup(app.handle());
            updater::attach_tray(app.handle(), tray_menu);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            hide_overlay,
            island::island_layout,
            island::island_open,
            island::island_drag,
            island::get_appearance,
            island::set_appearance,
            engine::ask,
            engine::reset_conversation,
            engine::engine_status,
            engine::options::engine_options,
            engine::options::engine_models,
            engine::options::set_engine,
            engine::options::set_api_key,
            confirm::confirm_action,
            voice::voice_listen,
            voice::voice_cancel,
            voice::voice_status,
            voice::audio_devices,
            voice::get_settings,
            voice::set_settings,
            voice::test_output,
            voice::audio_in_use,
            voice::voice_options,
            voice::set_voice,
            shortcut::hotkey_status,
            shortcut::set_hotkey,
            shortcut::hotkey_capture,
            memory::memory_list,
            memory::memory_forget,
            memory::memory_clear,
            history::history_info,
            history::history_clear,
            updater::update_status,
            updater::update_check,
            updater::update_install,
            updater::update_dismiss,
            updater::set_update_options,
        ])
        .build(tauri::generate_context!())
        .expect("falha ao iniciar o Spark")
        .run(|app, event| match event {
            // Spark vive na bandeja: fechar janelas não encerra o app.
            RunEvent::ExitRequested {
                code: None, api, ..
            } => api.prevent_exit(),
            RunEvent::Exit => {
                display::shutdown();
                voice::shutdown(app);
                engine::shutdown(app);
            }
            _ => {}
        });
}

#[cfg(test)]
mod hotkey_tests {
    use super::*;

    fn t0() -> Instant {
        Instant::now()
    }

    #[test]
    fn tap_toggles_overlay() {
        let mut h = Hotkey::new();
        let (_, g) = h.press(t0(), true);
        assert!(g.is_some());
        assert_eq!(h.release(), Act::Toggle);
    }

    #[test]
    fn changing_the_hotkey_forgets_the_old_cycle() {
        let mut h = Hotkey::new();
        let now = t0();
        let g = h.press(now, true).1.unwrap();
        assert!(!h.reset(), "só apertado: nada a cancelar");
        assert!(!h.hold_elapsed(g), "o segurar antigo não abre a captura");
        assert_eq!(h.release(), Act::None);
        let g = h.press(now, true).1.expect("o novo atalho vale na hora");
        assert!(h.hold_elapsed(g));
        assert_eq!(h.started(g), Started::Keep);
        assert!(h.reset(), "havia captura aberta");
    }

    #[test]
    fn autorepeat_is_ignored() {
        let mut h = Hotkey::new();
        let now = t0();
        assert!(h.press(now, true).1.is_some());
        assert_eq!(
            h.press(now + Duration::from_millis(30), true),
            (Act::None, None)
        );
    }

    #[test]
    fn hold_then_release_finishes() {
        let mut h = Hotkey::new();
        let g = h.press(t0(), true).1.unwrap();
        assert!(h.hold_elapsed(g));
        assert_eq!(h.started(g), Started::Keep);
        assert_eq!(h.release(), Act::Finish);
        assert!(!h.down);
    }

    #[test]
    fn release_while_starting_is_finished_by_starter() {
        let mut h = Hotkey::new();
        let g = h.press(t0(), true).1.unwrap();
        assert!(h.hold_elapsed(g));
        assert_eq!(
            h.release(),
            Act::None,
            "não alterna o overlay nem finaliza antes de abrir"
        );
        assert_eq!(h.started(g), Started::FinishNow);
    }

    #[test]
    fn lost_release_recovered_by_physical_state() {
        let mut h = Hotkey::new();
        let g = h.press(t0(), true).1.unwrap();
        assert!(h.hold_elapsed(g));
        assert_eq!(h.started(g), Started::Keep);
        // Released perdido; novo Pressed com a tecla fisicamente solta (ex.: evento atrasado).
        let (rec, g2) = h.press(t0(), false);
        assert_eq!(rec, Act::Finish);
        assert!(g2.is_some_and(|x| x > g));
        assert!(h.down);
    }

    #[test]
    fn lost_release_recovered_by_gap() {
        let mut h = Hotkey::new();
        let now = t0();
        h.press(now, true);
        let (_, g) = h.press(now + STALE_PRESS + Duration::from_millis(1), true);
        assert!(
            g.is_some(),
            "um novo ciclo começa em vez de descartar todos os Pressed"
        );
    }

    #[test]
    fn escape_invalidates_and_swallows_release() {
        let mut h = Hotkey::new();
        let g = h.press(t0(), true).1.unwrap();
        assert!(h.hold_elapsed(g));
        h.invalidate();
        assert_eq!(h.started(g), Started::Abort);
        assert_eq!(
            h.release(),
            Act::None,
            "soltar depois do Esc não alterna o overlay"
        );
        assert!(!h.hold_elapsed(g));
    }

    #[test]
    fn stale_hold_timer_is_ignored() {
        let mut h = Hotkey::new();
        let g1 = h.press(t0(), true).1.unwrap();
        assert_eq!(h.release(), Act::Toggle);
        let g2 = h.press(t0(), true).1.unwrap();
        assert!(!h.hold_elapsed(g1));
        assert!(h.hold_elapsed(g2));
    }

    #[test]
    fn abort_start_when_key_already_up() {
        let mut h = Hotkey::new();
        let g = h.press(t0(), true).1.unwrap();
        assert!(h.hold_elapsed(g));
        h.abort_start(g);
        assert_eq!(h.release(), Act::None);
        assert_eq!(h.phase, Phase::Idle);
    }
}
