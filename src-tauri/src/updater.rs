//! Atualizações automáticas (tauri-plugin-updater): verificar, avisar, baixar, instalar e reiniciar.
//!
//! * [`Machine`] é a lógica pura (sem Tauri, sem rede, com o relógio vindo de fora): agenda a verificação
//!   (ao iniciar, depois a cada 24 h), guarda a versão "silenciada" por "Depois" e decide quando baixar e
//!   quando instalar. Nunca instala com turno, voz ou confirmação em andamento.
//! * O resto do arquivo liga a máquina ao plugin, à bandeja e à interface (comandos e `spark://update`).
//!
//! Falhas (rede, assinatura, instalador) viram log e uma mensagem discreta; nunca travam o app.
//! O contrato com a interface está em `docs/ARCHITECTURE.md`.

use serde::Serialize;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::{
    AppHandle, Emitter, Manager, State,
    menu::{Menu, MenuItem},
};
use tauri_plugin_updater::{Update, UpdaterExt};
use tokio::sync::Notify;

/// Espera depois da partida para a primeira verificação (não compete com a abertura nem com o aquecimento
/// do Claude).
pub const STARTUP_DELAY: Duration = Duration::from_secs(25);
/// Intervalo entre verificações automáticas enquanto o Spark está aberto.
pub const CHECK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
/// A atividade precisa ter acabado há tanto tempo antes de instalar (cobre pausas entre a resposta e a
/// próxima escuta, quando a conversa contínua retoma).
pub const IDLE_GRACE: Duration = Duration::from_secs(3);
/// Passo do laço de fundo.
const TICK: Duration = Duration::from_secs(5);
/// Prazo de cada pedido de rede (verificação e download).
const NET_TIMEOUT: Duration = Duration::from_secs(60);
const TRAY_ID: &str = "update";
const TRAY_TIP: &str = "Spark";

// ───────────────────────── lógica pura ─────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    /// Nada pendente.
    Idle,
    Checking,
    /// Há versão nova; ainda não baixada.
    Available,
    Downloading,
    /// Baixada e verificada; falta instalar.
    Ready,
    Installing,
}

/// O que o Spark está fazendo agora (decide se pode reiniciar).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Activity {
    /// Turno do motor em andamento.
    pub turn: bool,
    /// Voz ouvindo, transcrevendo, falando ou em conversa contínua.
    pub voice: bool,
    /// Confirmação de ação pendente.
    pub confirm: bool,
    /// Painel aberto ou confirmação na tela (a ilha em repouso não conta).
    pub engaged: bool,
}

impl Activity {
    /// Algo que reiniciar interromperia.
    pub fn busy(self) -> bool {
        self.turn || self.voice || self.confirm
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    pub auto_check: bool,
    pub auto_install: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    None,
    Check,
    Download,
    Install,
}

#[derive(Debug)]
pub struct Machine {
    started: Instant,
    last_check: Option<Instant>,
    phase: Phase,
    version: Option<String>,
    notes: Option<String>,
    /// Versão silenciada por "Depois" (vale até a próxima verificação).
    dismissed: Option<String>,
    /// O usuário pediu "Atualizar agora".
    want_install: bool,
    /// Uma falha de download/instalação não é repetida sozinha até a próxima verificação.
    auto_blocked: bool,
    downloaded: u64,
    total: Option<u64>,
    /// A última verificação terminou bem sem versão nova.
    up_to_date: bool,
    message: Option<String>,
    idle_since: Option<Instant>,
}

impl Machine {
    pub fn new(now: Instant) -> Self {
        Self {
            started: now,
            last_check: None,
            phase: Phase::Idle,
            version: None,
            notes: None,
            dismissed: None,
            want_install: false,
            auto_blocked: false,
            downloaded: 0,
            total: None,
            up_to_date: false,
            message: None,
            idle_since: None,
        }
    }

    #[cfg(test)]
    fn phase(&self) -> Phase {
        self.phase
    }

    pub fn dismissed(&self) -> bool {
        self.version.is_some() && self.dismissed == self.version
    }

    /// Verificação automática vencida? (só com a opção ligada e sem outra operação em curso)
    pub fn check_due(&self, now: Instant, auto_check: bool) -> bool {
        if !auto_check || !matches!(self.phase, Phase::Idle | Phase::Available) {
            return false;
        }
        match self.last_check {
            None => now.saturating_duration_since(self.started) >= STARTUP_DELAY,
            Some(t) => now.saturating_duration_since(t) >= CHECK_INTERVAL,
        }
    }

    /// Registra a atividade observada neste passo (para exigir `IDLE_GRACE` de calma antes de instalar).
    pub fn observe(&mut self, now: Instant, busy: bool) {
        if busy {
            self.idle_since = None;
        } else if self.idle_since.is_none() {
            self.idle_since = Some(now);
        }
    }

    fn idle_for(&self, now: Instant) -> Duration {
        self.idle_since
            .map_or(Duration::ZERO, |t| now.saturating_duration_since(t))
    }

    /// Próximo passo do laço de fundo.
    pub fn next_action(&self, now: Instant, opts: Options, act: Activity) -> Action {
        match self.phase {
            Phase::Idle if self.check_due(now, opts.auto_check) => Action::Check,
            Phase::Available => {
                if self.check_due(now, opts.auto_check) {
                    return Action::Check;
                }
                let auto = opts.auto_install && !self.auto_blocked && !self.dismissed();
                if self.want_install || auto {
                    Action::Download
                } else {
                    Action::None
                }
            }
            Phase::Ready => {
                let calm = !act.busy() && self.idle_for(now) >= IDLE_GRACE;
                let auto = opts.auto_install && !self.dismissed() && !act.engaged;
                if calm && (self.want_install || auto) {
                    Action::Install
                } else {
                    Action::None
                }
            }
            _ => Action::None,
        }
    }

    /// Começa uma verificação. `false` = já há uma operação em curso.
    pub fn begin_check(&mut self) -> bool {
        if !matches!(self.phase, Phase::Idle | Phase::Available) {
            return false;
        }
        self.phase = Phase::Checking;
        self.message = None;
        true
    }

    /// Fim da verificação. `Ok(Some((versão, notas)))` = há versão nova. Tanto uma verificação
    /// automática quanto uma manual contam para o intervalo de 24 h e desfazem o "Depois".
    pub fn check_done(
        &mut self,
        now: Instant,
        result: Result<Option<(String, Option<String>)>, String>,
        manual: bool,
    ) {
        self.last_check = Some(now);
        self.dismissed = None;
        self.auto_blocked = false;
        match result {
            Ok(Some((v, notes))) => {
                self.version = Some(v);
                self.notes = notes;
                self.phase = Phase::Available;
                self.up_to_date = false;
            }
            Ok(None) => {
                self.version = None;
                self.notes = None;
                self.want_install = false;
                self.phase = Phase::Idle;
                self.up_to_date = true;
            }
            Err(e) => {
                // Falha: o estado anterior vale (uma versão já conhecida continua disponível).
                self.phase = if self.version.is_some() {
                    Phase::Available
                } else {
                    Phase::Idle
                };
                self.up_to_date = false;
                // Só a verificação manual mostra o erro; a automática fica no log.
                self.message = manual.then_some(e);
            }
        }
    }

    /// "Atualizar agora". `true` = o pedido valeu (há versão para instalar).
    pub fn request_install(&mut self) -> bool {
        if self.version.is_none() || matches!(self.phase, Phase::Checking | Phase::Installing) {
            return false;
        }
        self.want_install = true;
        self.auto_blocked = false;
        self.dismissed = None;
        self.message = None;
        true
    }

    /// "Depois": silencia a versão atual até a próxima verificação.
    pub fn dismiss(&mut self) {
        if self.version.is_some() && !self.want_install {
            self.dismissed = self.version.clone();
        }
    }

    pub fn begin_download(&mut self) {
        self.phase = Phase::Downloading;
        self.downloaded = 0;
        self.total = None;
        self.message = None;
    }

    pub fn progress(&mut self, downloaded: u64, total: Option<u64>) {
        self.downloaded = downloaded;
        self.total = total;
    }

    pub fn download_done(&mut self, result: Result<(), String>) {
        match result {
            Ok(()) => self.phase = Phase::Ready,
            Err(e) => {
                self.phase = Phase::Available;
                self.want_install = false;
                self.auto_blocked = true;
                self.message = Some(e);
            }
        }
    }

    pub fn begin_install(&mut self) {
        self.phase = Phase::Installing;
    }

    pub fn install_failed(&mut self, e: String) {
        self.phase = Phase::Available;
        self.want_install = false;
        self.auto_blocked = true;
        self.message = Some(e);
    }

    /// O botão "Atualizar agora" já foi apertado e o instalador espera o Spark ficar ocioso?
    fn waiting(&self, act: Activity) -> bool {
        self.phase == Phase::Ready && act.busy()
    }

    pub fn status(&self, current: &str, act: Activity) -> UpdateStatus {
        // A faixa fica enquanto a versão não foi silenciada ou o usuário já pediu para atualizar.
        let banner = self.version.is_some() && (self.want_install || !self.dismissed());
        UpdateStatus {
            current: current.to_string(),
            phase: self.phase,
            version: self.version.clone(),
            notes: self.notes.clone(),
            banner,
            waiting: self.waiting(act),
            downloaded: self.downloaded,
            total: self.total,
            up_to_date: self.up_to_date,
            message: self.message.clone(),
        }
    }
}

/// Estado publicado para a interface (`spark://update` e `update_status`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UpdateStatus {
    /// Versão instalada.
    pub current: String,
    pub phase: Phase,
    /// Versão nova conhecida.
    pub version: Option<String>,
    pub notes: Option<String>,
    /// A faixa do overlay deve aparecer (nova versão não silenciada, ou atualização em andamento).
    pub banner: bool,
    /// Baixada; esperando o Spark ficar ocioso para reiniciar.
    pub waiting: bool,
    pub downloaded: u64,
    pub total: Option<u64>,
    /// A última verificação terminou sem versão nova.
    pub up_to_date: bool,
    /// Erro discreto (verificação manual, download ou instalação).
    pub message: Option<String>,
}

// ───────────────────────── integração com o app ─────────────────────────

/// Estado gerenciado pelo Tauri.
pub struct Updater {
    m: Mutex<Machine>,
    /// A atualização anunciada e o pacote baixado (já verificado pelo plugin).
    update: Mutex<Option<Update>>,
    package: Mutex<Option<Vec<u8>>>,
    wake: Notify,
    tray: Mutex<Option<TrayHandles>>,
    last_emitted: Mutex<Option<UpdateStatus>>,
}

struct TrayHandles {
    menu: Menu<tauri::Wry>,
    item: Option<MenuItem<tauri::Wry>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn updater(app: &AppHandle) -> Option<State<'_, Updater>> {
    app.try_state::<Updater>()
}

fn activity(app: &AppHandle) -> Activity {
    Activity {
        turn: crate::engine::is_busy(app),
        voice: crate::voice::interaction_active(app),
        confirm: crate::confirm::has_pending(app),
        engaged: crate::island::is_engaged(app),
    }
}

fn options(app: &AppHandle) -> Options {
    let (auto_check, auto_install) = crate::voice::update_options(app);
    Options {
        auto_check,
        auto_install,
    }
}

fn current_version(app: &AppHandle) -> String {
    app.package_info().version.to_string()
}

/// Registra o estado e inicia o laço de fundo. O `plugin` é registrado em `lib.rs`.
pub fn setup(app: &AppHandle) {
    app.manage(Updater {
        m: Mutex::new(Machine::new(Instant::now())),
        update: Mutex::new(None),
        package: Mutex::new(None),
        wake: Notify::new(),
        tray: Mutex::new(None),
        last_emitted: Mutex::new(None),
    });
    let app = app.clone();
    tauri::async_runtime::spawn(async move { run(app).await });
}

/// Guarda o menu da bandeja para acrescentar o item "Atualizar para vX.Y.Z" quando houver versão nova.
pub fn attach_tray(app: &AppHandle, menu: Menu<tauri::Wry>) {
    if let Some(u) = updater(app) {
        *lock(&u.tray) = Some(TrayHandles { menu, item: None });
    }
}

/// Item de menu da bandeja (id) que dispara a atualização.
pub fn is_tray_item(id: &str) -> bool {
    id == TRAY_ID
}

pub fn tray_clicked(app: &AppHandle) {
    request_install(app);
}

/// Publica o estado (evento + bandeja) se mudou desde a última vez.
fn publish(app: &AppHandle) {
    let Some(u) = updater(app) else { return };
    let st = status(app);
    {
        let mut last = lock(&u.last_emitted);
        if last.as_ref() == Some(&st) {
            return;
        }
        *last = Some(st.clone());
    }
    let _ = app.emit("spark://update", &st);
    refresh_tray(app, &u, &st);
}

fn refresh_tray(app: &AppHandle, u: &Updater, st: &UpdateStatus) {
    let mut guard = lock(&u.tray);
    let Some(t) = guard.as_mut() else { return };
    let tooltip = match (&st.version, st.phase) {
        (Some(v), Phase::Available) => format!("{TRAY_TIP} — atualização v{v} disponível"),
        (Some(v), _) => format!("{TRAY_TIP} — atualizando para v{v}"),
        _ => TRAY_TIP.to_string(),
    };
    if let Some(tray) = app.tray_by_id("spark-tray") {
        let _ = tray.set_tooltip(Some(tooltip));
    }
    match (&st.version, &mut t.item) {
        (Some(v), item) => {
            let (text, enabled) = match st.phase {
                Phase::Available => (format!("Atualizar para v{v}"), true),
                Phase::Downloading => (format!("Baixando v{v}…"), false),
                Phase::Ready if st.waiting => (format!("Instalando v{v} quando ocioso…"), false),
                Phase::Ready | Phase::Installing => (format!("Instalando v{v}…"), false),
                _ => (format!("Atualizar para v{v}"), true),
            };
            if let Some(i) = item {
                let _ = i.set_text(&text);
                let _ = i.set_enabled(enabled);
            } else if let Ok(i) = MenuItem::with_id(app, TRAY_ID, &text, enabled, None::<&str>) {
                // Logo abaixo de "Abrir Spark".
                if t.menu.insert(&i, 1).is_ok() {
                    *item = Some(i);
                }
            }
        }
        (None, item) => {
            if let Some(i) = item.take() {
                let _ = t.menu.remove(&i);
            }
        }
    }
}

fn status(app: &AppHandle) -> UpdateStatus {
    let act = activity(app);
    match updater(app) {
        Some(u) => lock(&u.m).status(&current_version(app), act),
        None => Machine::new(Instant::now()).status(&current_version(app), act),
    }
}

/// Monta o verificador do plugin. Em builds de desenvolvimento, `SPARK_UPDATE_ENDPOINT` (e
/// `SPARK_UPDATE_PUBKEY`) apontam para um servidor de teste; builds de release ignoram as duas.
fn build_updater(app: &AppHandle) -> Result<tauri_plugin_updater::Updater, String> {
    let mut b = app.updater_builder().timeout(NET_TIMEOUT);
    #[cfg(debug_assertions)]
    {
        if let Ok(url) = std::env::var("SPARK_UPDATE_ENDPOINT") {
            let url: tauri::Url = url
                .parse()
                .map_err(|e| format!("SPARK_UPDATE_ENDPOINT inválido: {e}"))?;
            b = b.endpoints(vec![url]).map_err(|e| e.to_string())?;
        }
        if let Ok(key) = std::env::var("SPARK_UPDATE_PUBKEY") {
            b = b.pubkey(key);
        }
    }
    // Antes de o instalador assumir (o plugin encerra o processo em seguida), fecha o que o Exit normal fecharia.
    let a = app.clone();
    b = b.on_before_exit(move || {
        crate::display::shutdown();
        crate::voice::shutdown(&a);
        crate::engine::shutdown(&a);
    });
    b.build().map_err(|e| e.to_string())
}

/// Mensagem curta e sem detalhes técnicos para a interface; o erro completo vai para o log.
fn friendly(e: &dyn std::fmt::Display, what: &str) -> String {
    log::warn!("atualização: {what}: {e}");
    format!("{what}. Tente de novo mais tarde.")
}

async fn do_check(app: &AppHandle, manual: bool) {
    let Some(u) = updater(app) else { return };
    if !lock(&u.m).begin_check() {
        return;
    }
    publish(app);
    let result: Result<Option<Update>, String> = async {
        let up = build_updater(app)
            .map_err(|e| friendly(&e, "Não foi possível verificar atualizações"))?;
        up.check()
            .await
            .map_err(|e| friendly(&e, "Não foi possível verificar atualizações"))
    }
    .await;
    let summary = result.map(|o| {
        o.map(|up| {
            let info = (up.version.clone(), up.body.clone());
            *lock(&u.update) = Some(up);
            info
        })
    });
    match &summary {
        Ok(Some((v, _))) => log::info!("atualização: v{v} disponível"),
        Ok(None) => log::info!("atualização: já na versão mais recente"),
        Err(_) => {}
    }
    if matches!(summary, Ok(None)) {
        *lock(&u.update) = None;
        *lock(&u.package) = None;
    }
    lock(&u.m).check_done(Instant::now(), summary, manual);
    publish(app);
}

async fn do_download(app: &AppHandle) {
    let Some(u) = updater(app) else { return };
    let Some(update) = lock(&u.update).clone() else {
        lock(&u.m).download_done(Err("Atualização indisponível.".into()));
        publish(app);
        return;
    };
    lock(&u.m).begin_download();
    publish(app);
    log::info!("atualização: baixando v{}", update.version);
    let mut got: u64 = 0;
    let mut last_pct: i64 = -1;
    let a = app.clone();
    let result = update
        .download(
            |chunk, total| {
                got += chunk as u64;
                if let Some(u) = updater(&a) {
                    lock(&u.m).progress(got, total);
                }
                // Evita inundar a interface: só quando muda 1 % (ou sem tamanho conhecido, a cada ~256 KB).
                let pct = total.map_or((got / 262_144) as i64, |t| {
                    (got.saturating_mul(100) / t.max(1)) as i64
                });
                if pct != last_pct {
                    last_pct = pct;
                    publish(&a);
                }
            },
            || {},
        )
        .await;
    match result {
        Ok(bytes) => {
            log::info!(
                "atualização: v{} baixada e assinatura verificada",
                update.version
            );
            *lock(&u.package) = Some(bytes);
            lock(&u.m).download_done(Ok(()));
        }
        Err(e) => {
            let msg = friendly(&e, "Não foi possível baixar a atualização");
            lock(&u.m).download_done(Err(msg));
        }
    }
    publish(app);
}

fn do_install(app: &AppHandle) {
    let Some(u) = updater(app) else { return };
    let (Some(update), Some(bytes)) = (lock(&u.update).clone(), lock(&u.package).clone()) else {
        lock(&u.m).install_failed("Atualização indisponível.".into());
        publish(app);
        return;
    };
    lock(&u.m).begin_install();
    publish(app);
    log::info!("atualização: instalando v{}", update.version);
    // Em caso de sucesso o plugin encerra o processo (o instalador reabre o Spark).
    if let Err(e) = update.install(bytes) {
        let msg = friendly(&e, "Não foi possível instalar a atualização");
        *lock(&u.package) = None;
        lock(&u.m).install_failed(msg);
        publish(app);
    }
}

async fn run(app: AppHandle) {
    loop {
        let Some(u) = updater(&app) else { return };
        let _ = tokio::time::timeout(TICK, u.wake.notified()).await;
        let (act, opts) = (activity(&app), options(&app));
        let action = {
            let mut m = lock(&u.m);
            let now = Instant::now();
            m.observe(now, act.busy());
            m.next_action(now, opts, act)
        };
        match action {
            Action::None => {}
            Action::Check => do_check(&app, false).await,
            Action::Download => do_download(&app).await,
            Action::Install => do_install(&app),
        }
        // Atividade e opções mudam sem avisar: mantém `waiting` e a bandeja em dia.
        publish(&app);
    }
}

fn request_install(app: &AppHandle) -> UpdateStatus {
    if let Some(u) = updater(app) {
        if lock(&u.m).request_install() {
            u.wake.notify_one();
        }
        publish(app);
    }
    status(app)
}

// ───────────────────────── comandos ─────────────────────────

#[tauri::command]
pub fn update_status(app: AppHandle) -> UpdateStatus {
    status(&app)
}

/// "Verificar agora": verifica mesmo com a opção automática desligada. Devolve o estado final.
#[tauri::command]
pub async fn update_check(app: AppHandle) -> UpdateStatus {
    do_check(&app, true).await;
    status(&app)
}

/// "Atualizar agora": baixa, verifica e instala quando o Spark estiver ocioso.
#[tauri::command]
pub fn update_install(app: AppHandle) -> UpdateStatus {
    request_install(&app)
}

/// "Depois": silencia a versão até o próximo início ou a próxima verificação.
#[tauri::command]
pub fn update_dismiss(app: AppHandle) -> UpdateStatus {
    if let Some(u) = updater(&app) {
        lock(&u.m).dismiss();
        publish(&app);
    }
    status(&app)
}

/// `async` para gravar no disco fora da thread principal.
#[tauri::command]
pub async fn set_update_options(
    app: AppHandle,
    auto_check: bool,
    auto_install: bool,
) -> Result<(), String> {
    let saver = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        crate::voice::save_update_options(&saver, auto_check, auto_install)
    })
    .await
    .map_err(|e| e.to_string())??;
    if let Some(u) = updater(&app) {
        u.wake.notify_one();
    }
    publish(&app);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ON: Options = Options {
        auto_check: true,
        auto_install: false,
    };
    const OFF: Options = Options {
        auto_check: false,
        auto_install: false,
    };
    const AUTO: Options = Options {
        auto_check: true,
        auto_install: true,
    };
    const IDLE: Activity = Activity {
        turn: false,
        voice: false,
        confirm: false,
        engaged: false,
    };

    fn s(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    fn found(m: &mut Machine, now: Instant, v: &str) {
        assert!(m.begin_check());
        m.check_done(now, Ok(Some((v.into(), Some("notas".into())))), false);
    }

    /// Deixa a máquina calma por `IDLE_GRACE`.
    fn calm(m: &mut Machine, now: Instant) -> Instant {
        m.observe(now, false);
        now + IDLE_GRACE
    }

    #[test]
    fn first_check_waits_for_startup_delay() {
        let t0 = Instant::now();
        let m = Machine::new(t0);
        assert_eq!(m.next_action(t0, ON, IDLE), Action::None);
        assert_eq!(
            m.next_action(t0 + STARTUP_DELAY - s(1), ON, IDLE),
            Action::None
        );
        assert_eq!(m.next_action(t0 + STARTUP_DELAY, ON, IDLE), Action::Check);
    }

    #[test]
    fn rechecks_every_24_hours() {
        let t0 = Instant::now();
        let mut m = Machine::new(t0);
        let t1 = t0 + STARTUP_DELAY;
        assert!(m.begin_check());
        m.check_done(t1, Ok(None), false);
        assert_eq!(m.phase(), Phase::Idle);
        assert_eq!(
            m.next_action(t1 + CHECK_INTERVAL - s(1), ON, IDLE),
            Action::None
        );
        assert_eq!(m.next_action(t1 + CHECK_INTERVAL, ON, IDLE), Action::Check);
    }

    #[test]
    fn disabled_option_never_checks() {
        let t0 = Instant::now();
        let m = Machine::new(t0);
        assert_eq!(
            m.next_action(t0 + s(10 * 24 * 3600), OFF, IDLE),
            Action::None
        );
        assert!(!m.check_due(t0 + s(10 * 24 * 3600), false));
    }

    #[test]
    fn failed_check_still_counts_for_the_interval() {
        let t0 = Instant::now();
        let mut m = Machine::new(t0);
        let t1 = t0 + STARTUP_DELAY;
        assert!(m.begin_check());
        m.check_done(t1, Err("sem rede".into()), false);
        // Automática: sem mensagem para o usuário, e sem nova tentativa até as próximas 24 h.
        let st = m.status("0.1.1", IDLE);
        assert_eq!(st.message, None);
        assert!(!st.up_to_date);
        assert_eq!(m.next_action(t1 + s(60), ON, IDLE), Action::None);
        assert_eq!(m.phase(), Phase::Idle);
    }

    #[test]
    fn manual_check_failure_shows_a_message() {
        let t0 = Instant::now();
        let mut m = Machine::new(t0);
        assert!(m.begin_check());
        m.check_done(t0, Err("sem rede".into()), true);
        assert_eq!(m.status("0.1.1", IDLE).message.as_deref(), Some("sem rede"));
        assert!(m.begin_check(), "dá para tentar de novo");
        assert_eq!(m.status("0.1.1", IDLE).message, None);
    }

    #[test]
    fn found_update_shows_banner_without_downloading() {
        let t0 = Instant::now();
        let mut m = Machine::new(t0);
        found(&mut m, t0, "0.2.0");
        let st = m.status("0.1.1", IDLE);
        assert!(st.banner);
        assert_eq!(st.version.as_deref(), Some("0.2.0"));
        assert_eq!(st.phase, Phase::Available);
        assert_eq!(m.next_action(t0 + s(1), ON, IDLE), Action::None);
    }

    #[test]
    fn later_silences_that_version_until_next_check() {
        let t0 = Instant::now();
        let mut m = Machine::new(t0);
        found(&mut m, t0, "0.2.0");
        m.dismiss();
        assert!(!m.status("0.1.1", IDLE).banner, "silenciada");
        assert!(m.dismissed());
        // Continua silenciada nos passos do laço…
        assert!(!m.status("0.1.1", IDLE).banner);
        // …e a verificação de 24 h a anuncia de novo.
        let t1 = t0 + CHECK_INTERVAL;
        assert_eq!(m.next_action(t1, ON, IDLE), Action::Check);
        found(&mut m, t1, "0.2.0");
        assert!(m.status("0.1.1", IDLE).banner);
        // Uma versão ainda mais nova também aparece (o "Depois" era só da anterior).
        m.dismiss();
        found(&mut m, t1 + s(1), "0.3.0");
        assert!(m.status("0.1.1", IDLE).banner);
    }

    #[test]
    fn dismissed_version_is_not_auto_installed() {
        let t0 = Instant::now();
        let mut m = Machine::new(t0);
        found(&mut m, t0, "0.2.0");
        m.dismiss();
        assert_eq!(m.next_action(t0 + s(1), AUTO, IDLE), Action::None);
    }

    #[test]
    fn install_now_downloads_then_waits_for_idle() {
        let t0 = Instant::now();
        let mut m = Machine::new(t0);
        found(&mut m, t0, "0.2.0");
        assert!(m.request_install());
        assert_eq!(m.next_action(t0, ON, IDLE), Action::Download);
        m.begin_download();
        m.progress(50, Some(100));
        let st = m.status("0.1.1", IDLE);
        assert!(st.banner && st.phase == Phase::Downloading);
        assert_eq!((st.downloaded, st.total), (50, Some(100)));
        m.download_done(Ok(()));
        // Baixou, mas há um turno em andamento: espera.
        let busy = Activity { turn: true, ..IDLE };
        m.observe(t0, true);
        assert_eq!(m.next_action(t0 + s(10), ON, busy), Action::None);
        assert!(m.status("0.1.1", busy).waiting);
        // Terminou o turno: ainda precisa de IDLE_GRACE de calma.
        m.observe(t0 + s(10), false);
        assert_eq!(m.next_action(t0 + s(11), ON, IDLE), Action::None);
        assert_eq!(
            m.next_action(t0 + s(10) + IDLE_GRACE, ON, IDLE),
            Action::Install
        );
    }

    #[test]
    fn never_installs_with_turn_voice_or_confirmation_active() {
        let t0 = Instant::now();
        let mut m = Machine::new(t0);
        found(&mut m, t0, "0.2.0");
        assert!(m.request_install());
        m.begin_download();
        m.download_done(Ok(()));
        let later = calm(&mut m, t0);
        for act in [
            Activity { turn: true, ..IDLE },
            Activity {
                voice: true,
                ..IDLE
            },
            Activity {
                confirm: true,
                ..IDLE
            },
        ] {
            assert_eq!(
                m.next_action(later + s(60), ON, act),
                Action::None,
                "{act:?}"
            );
        }
        // Atividade interrompe a contagem de calma.
        m.observe(later, true);
        m.observe(later + s(1), false);
        assert_eq!(m.next_action(later + s(2), ON, IDLE), Action::None);
        assert_eq!(
            m.next_action(later + s(1) + IDLE_GRACE, ON, IDLE),
            Action::Install
        );
    }

    #[test]
    fn explicit_install_does_not_need_the_island_at_rest() {
        let t0 = Instant::now();
        let mut m = Machine::new(t0);
        found(&mut m, t0, "0.2.0");
        assert!(m.request_install());
        m.begin_download();
        m.download_done(Ok(()));
        let later = calm(&mut m, t0);
        let open = Activity {
            engaged: true,
            ..IDLE
        };
        assert_eq!(m.next_action(later, ON, open), Action::Install);
    }

    #[test]
    fn auto_install_needs_idle_and_island_out_of_use() {
        let t0 = Instant::now();
        let mut m = Machine::new(t0);
        found(&mut m, t0, "0.2.0");
        // Baixa sozinha em segundo plano.
        assert_eq!(m.next_action(t0, AUTO, IDLE), Action::Download);
        m.begin_download();
        m.download_done(Ok(()));
        let later = calm(&mut m, t0);
        let open = Activity {
            engaged: true,
            ..IDLE
        };
        assert_eq!(
            m.next_action(later, AUTO, open),
            Action::None,
            "painel aberto"
        );
        assert_eq!(
            m.next_action(later, AUTO, Activity { turn: true, ..IDLE }),
            Action::None
        );
        assert_eq!(m.next_action(later, AUTO, IDLE), Action::Install);
        // Sem a opção e sem pedido do usuário, nunca instala.
        assert_eq!(m.next_action(later, ON, IDLE), Action::None);
    }

    #[test]
    fn download_failure_is_not_retried_automatically() {
        let t0 = Instant::now();
        let mut m = Machine::new(t0);
        found(&mut m, t0, "0.2.0");
        assert_eq!(m.next_action(t0, AUTO, IDLE), Action::Download);
        m.begin_download();
        m.download_done(Err("falhou".into()));
        assert_eq!(m.phase(), Phase::Available);
        assert_eq!(m.status("0.1.1", IDLE).message.as_deref(), Some("falhou"));
        assert_eq!(m.next_action(t0 + s(60), AUTO, IDLE), Action::None);
        // O usuário pode tentar de novo.
        assert!(m.request_install());
        assert_eq!(m.next_action(t0 + s(61), AUTO, IDLE), Action::Download);
    }

    #[test]
    fn install_failure_returns_to_available() {
        let t0 = Instant::now();
        let mut m = Machine::new(t0);
        found(&mut m, t0, "0.2.0");
        assert!(m.request_install());
        m.begin_download();
        m.download_done(Ok(()));
        m.begin_install();
        assert_eq!(m.next_action(t0 + s(60), AUTO, IDLE), Action::None);
        m.install_failed("sem permissão".into());
        assert_eq!(m.phase(), Phase::Available);
        assert_eq!(
            m.next_action(t0 + s(60), AUTO, IDLE),
            Action::None,
            "sem laço de repetição"
        );
    }

    #[test]
    fn no_check_while_busy_with_another_operation() {
        let t0 = Instant::now();
        let mut m = Machine::new(t0);
        assert!(m.begin_check());
        assert!(!m.begin_check(), "já verificando");
        m.check_done(t0, Ok(Some(("0.2.0".into(), None))), false);
        assert!(m.request_install());
        m.begin_download();
        assert!(!m.begin_check(), "baixando");
        assert!(!m.check_due(t0 + CHECK_INTERVAL * 2, true));
    }

    #[test]
    fn request_install_without_update_is_refused() {
        let mut m = Machine::new(Instant::now());
        assert!(!m.request_install());
    }

    #[test]
    fn up_to_date_after_clean_check() {
        let t0 = Instant::now();
        let mut m = Machine::new(t0);
        assert!(m.begin_check());
        m.check_done(t0, Ok(None), true);
        let st = m.status("0.1.1", IDLE);
        assert!(st.up_to_date && !st.banner && st.version.is_none());
    }
}
