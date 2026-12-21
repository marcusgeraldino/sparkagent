//! Acorda o monitor quando o usuário chama o Spark e o mantém acordado durante a conversa.
//!
//! Por quê: quando o som sai pelo monitor (HDMI/DisplayPort) e ele entra em descanso, o Windows remove o
//! endpoint de áudio. Sem tela acordada não há saída para falar.
//!
//! * Acordar: `SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED)` + `SendInput` de movimento
//!   nulo (medido: só o primeiro NÃO liga uma tela já apagada; o segundo sim, ~0,4 s até o endpoint voltar).
//! * Quem segura é UMA thread própria e duradoura (o estado de execução vale por thread e some com ela),
//!   que reavalia a cada segundo. `Wake` é a máquina de estados pura, testada à parte.

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};

/// Sem nenhuma atividade por tanto tempo, solta a tela mesmo que o overlay siga aberto.
pub const SAFETY_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// Depois que a interação acaba, espera isto antes de soltar (cobre pausas entre a resposta e a próxima
/// escuta, e a troca de estado do overlay).
pub const RELEASE_GRACE: Duration = Duration::from_secs(3);
const TICK: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// A interação terminou.
    Done,
    /// Timeout de segurança.
    Timeout,
    /// O usuário desligou a opção.
    Disabled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
    None,
    /// Passa a segurar a tela (e acorda-a).
    Acquire,
    /// Já segurando: nova interação, reforça o acordar (movimento nulo).
    Nudge,
    Release(Reason),
}

/// Máquina de estados: quando segurar e soltar a tela. Pura (o relógio vem de fora).
#[derive(Debug)]
pub struct Wake {
    held: bool,
    last_activity: Instant,
    unwanted_since: Option<Instant>,
}

impl Wake {
    pub fn new(now: Instant) -> Self {
        Self {
            held: false,
            last_activity: now,
            unwanted_since: None,
        }
    }

    #[cfg(test)]
    pub fn held(&self) -> bool {
        self.held
    }

    /// Um passo. `enabled`: opção ligada. `want`: há interação em curso (overlay visível, ouvindo,
    /// transcrevendo, falando ou conversa contínua). `activity`: aconteceu algo agora (renova o timeout de
    /// segurança). `start`: começou uma interação (palavra de ativação, atalho, botão, overlay aberto).
    pub fn step(
        &mut self,
        now: Instant,
        enabled: bool,
        want: bool,
        activity: bool,
        start: bool,
    ) -> Act {
        if activity || start {
            self.last_activity = now;
        }
        if !enabled {
            self.unwanted_since = None;
            return self.release(Reason::Disabled);
        }
        let timed_out = now.saturating_duration_since(self.last_activity) >= SAFETY_TIMEOUT;
        if timed_out {
            self.unwanted_since = None;
            return self.release(Reason::Timeout);
        }
        if want {
            self.unwanted_since = None;
            return if !self.held {
                self.held = true;
                Act::Acquire
            } else if start {
                Act::Nudge
            } else {
                Act::None
            };
        }
        if !self.held {
            return Act::None;
        }
        let since = *self.unwanted_since.get_or_insert(now);
        if now.saturating_duration_since(since) >= RELEASE_GRACE {
            self.unwanted_since = None;
            return self.release(Reason::Done);
        }
        Act::None
    }

    fn release(&mut self, r: Reason) -> Act {
        if self.held {
            self.held = false;
            Act::Release(r)
        } else {
            Act::None
        }
    }

    /// Saída do app: solta incondicionalmente.
    pub fn shutdown(&mut self) -> Act {
        self.unwanted_since = None;
        self.release(Reason::Done)
    }
}

enum Msg {
    Touch { start: bool },
    Shutdown,
}

static TX: OnceLock<Sender<Msg>> = OnceLock::new();
static LAST_ACQUIRE: Mutex<Option<Instant>> = Mutex::new(None);

/// Há quanto tempo (recente) o Spark acordou a tela, se foi há pouco. Serve para medir quanto a saída
/// de áudio levou para voltar.
pub fn since_acquire() -> Option<Duration> {
    let t = (*LAST_ACQUIRE.lock().unwrap_or_else(|e| e.into_inner()))?;
    (t.elapsed() < Duration::from_secs(30)).then(|| t.elapsed())
}

/// Algo aconteceu (`start` = uma interação começou): reavalia já em vez de esperar o próximo tick.
pub fn touch(start: bool) {
    if let Some(tx) = TX.get() {
        let _ = tx.send(Msg::Touch { start });
    }
}

/// Solta a tela e encerra a thread (saída do app).
pub fn shutdown() {
    if let Some(tx) = TX.get() {
        let _ = tx.send(Msg::Shutdown);
    }
}

pub fn setup(app: &AppHandle) {
    let (tx, rx) = channel();
    if TX.set(tx).is_err() {
        return;
    }
    let app = app.clone();
    if let Err(e) = std::thread::Builder::new()
        .name("spark-display".into())
        .spawn(move || run(app, rx))
    {
        log::warn!("tela: thread não iniciou: {e}");
    }
}

fn overlay_visible(app: &AppHandle) -> bool {
    app.get_webview_window("overlay")
        .and_then(|w| w.is_visible().ok())
        .unwrap_or(false)
}

fn apply(act: Act) {
    match act {
        Act::None => {}
        Act::Acquire => {
            spark_voice::display::keep_display_awake(true);
            let nudged = spark_voice::display::nudge_input();
            *LAST_ACQUIRE.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
            log::info!(
                "tela: acordando o monitor e mantendo-o acordado (movimento nulo aceito={nudged})"
            );
        }
        Act::Nudge => {
            let nudged = spark_voice::display::nudge_input();
            *LAST_ACQUIRE.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
            log::info!("tela: nova interação; reforçando o acordar (aceito={nudged})");
        }
        Act::Release(r) => {
            spark_voice::display::keep_display_awake(false);
            log::info!(
                "tela: liberada para o descanso normal do Windows ({})",
                match r {
                    Reason::Done => "interação encerrada",
                    Reason::Timeout => "timeout de segurança",
                    Reason::Disabled => "opção desligada",
                }
            );
        }
    }
}

fn run(app: AppHandle, rx: Receiver<Msg>) {
    let mut wake = Wake::new(Instant::now());
    loop {
        let (activity, start) = match rx.recv_timeout(TICK) {
            Ok(Msg::Touch { start }) => (true, start),
            Ok(Msg::Shutdown) | Err(RecvTimeoutError::Disconnected) => {
                apply(wake.shutdown());
                return;
            }
            Err(RecvTimeoutError::Timeout) => (false, false),
        };
        let enabled = crate::voice::wake_display_enabled(&app);
        // Só consulta o estado da voz/overlay quando a opção está ligada.
        let want = enabled && (overlay_visible(&app) || crate::voice::interaction_active(&app));
        apply(wake.step(Instant::now(), enabled, want, activity, start));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: Duration = Duration::from_secs(1);

    fn at(t0: Instant, secs: u64) -> Instant {
        t0 + S * secs as u32
    }

    #[test]
    fn interaction_acquires_then_releases_after_grace() {
        let t0 = Instant::now();
        let mut w = Wake::new(t0);
        assert_eq!(w.step(at(t0, 0), true, false, false, false), Act::None);
        assert_eq!(w.step(at(t0, 1), true, true, true, true), Act::Acquire);
        assert!(w.held());
        assert_eq!(w.step(at(t0, 2), true, true, false, false), Act::None);
        // acabou: segura durante a tolerância e então solta
        assert_eq!(w.step(at(t0, 3), true, false, false, false), Act::None);
        assert_eq!(w.step(at(t0, 5), true, false, false, false), Act::None);
        assert_eq!(
            w.step(at(t0, 6), true, false, false, false),
            Act::Release(Reason::Done)
        );
        assert!(!w.held());
        assert_eq!(w.step(at(t0, 7), true, false, false, false), Act::None);
    }

    #[test]
    fn short_gap_between_turns_does_not_release() {
        let t0 = Instant::now();
        let mut w = Wake::new(t0);
        w.step(at(t0, 0), true, true, true, true);
        assert_eq!(w.step(at(t0, 1), true, false, false, false), Act::None);
        // volta a ouvir antes da tolerância: o relógio de soltar zera
        assert_eq!(w.step(at(t0, 3), true, true, true, false), Act::None);
        assert_eq!(w.step(at(t0, 4), true, false, false, false), Act::None);
        assert_eq!(w.step(at(t0, 6), true, false, false, false), Act::None);
        assert_eq!(
            w.step(at(t0, 7), true, false, false, false),
            Act::Release(Reason::Done)
        );
    }

    #[test]
    fn new_interaction_while_held_nudges() {
        let t0 = Instant::now();
        let mut w = Wake::new(t0);
        w.step(at(t0, 0), true, true, true, true);
        assert_eq!(w.step(at(t0, 1), true, true, true, true), Act::Nudge);
    }

    #[test]
    fn safety_timeout_releases_even_if_overlay_stays_open() {
        let t0 = Instant::now();
        let mut w = Wake::new(t0);
        assert_eq!(w.step(t0, true, true, true, true), Act::Acquire);
        // overlay aberto, sem atividade nenhuma
        let late = t0 + SAFETY_TIMEOUT - S;
        assert_eq!(w.step(late, true, true, false, false), Act::None);
        let late = t0 + SAFETY_TIMEOUT;
        assert_eq!(
            w.step(late, true, true, false, false),
            Act::Release(Reason::Timeout)
        );
        // não readquire sozinho depois do timeout...
        assert_eq!(w.step(late + S, true, true, false, false), Act::None);
        assert!(!w.held());
        // ...mas uma nova interação sim
        assert_eq!(w.step(late + S * 2, true, true, true, true), Act::Acquire);
    }

    #[test]
    fn activity_renews_the_safety_timeout() {
        let t0 = Instant::now();
        let mut w = Wake::new(t0);
        w.step(t0, true, true, true, true);
        let mid = t0 + SAFETY_TIMEOUT - S;
        assert_eq!(w.step(mid, true, true, true, false), Act::None);
        assert_eq!(
            w.step(mid + SAFETY_TIMEOUT - S, true, true, false, false),
            Act::None
        );
    }

    #[test]
    fn turning_the_option_off_releases_immediately_and_blocks_acquire() {
        let t0 = Instant::now();
        let mut w = Wake::new(t0);
        w.step(t0, true, true, true, true);
        assert_eq!(
            w.step(at(t0, 1), false, false, true, false),
            Act::Release(Reason::Disabled)
        );
        assert_eq!(w.step(at(t0, 2), false, false, true, true), Act::None);
        // `want` já vem falso quando desligada; mesmo que viesse verdadeiro não segura
        assert_eq!(w.step(at(t0, 3), false, true, true, true), Act::None);
        assert!(!w.held());
    }

    #[test]
    fn shutdown_always_releases() {
        let t0 = Instant::now();
        let mut w = Wake::new(t0);
        assert_eq!(w.shutdown(), Act::None);
        w.step(t0, true, true, true, true);
        assert_eq!(w.shutdown(), Act::Release(Reason::Done));
        assert!(!w.held());
    }

    #[test]
    fn every_exit_path_ends_up_released() {
        // Esc / erro / overlay escondido = `want` cai: em até a tolerância, solta.
        let t0 = Instant::now();
        let mut w = Wake::new(t0);
        w.step(t0, true, true, true, true);
        let mut released = false;
        for s in 1..=(RELEASE_GRACE.as_secs() + 1) {
            if w.step(at(t0, s), true, false, false, false) == Act::Release(Reason::Done) {
                released = true;
            }
        }
        assert!(released);
    }
}
