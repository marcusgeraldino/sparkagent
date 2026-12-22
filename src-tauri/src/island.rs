//! A "ilha": a janela `overlay` como cápsula que cresce e encolhe. Contrato em `docs/INTERFACE.md`.
//!
//! **Janela sem tremor:** ela tem tamanho máximo FIXO ([`WINDOW_W`] x [`WINDOW_H`] px lógicos) e é
//! transparente; `SetWindowRgn` recorta a área visível e clicável (vale também para os filhos do
//! WebView2). Mudar de forma só troca o recorte: o WebView2 não refaz layout.
//!
//! **Visibilidade sem roubar foco:** a janela é mostrada e escondida direto pela Win32
//! (`SW_SHOWNOACTIVATE`), nunca por `show()`/`hide()` do Tauri (que ativam a janela e, para o tao,
//! fariam a janela "continuar escondida"). Só `panel` e `confirm` tomam o foco.
//!
//! **Sem área não cliente:** o tao mantém `WS_CAPTION` mesmo sem decorações, e numa janela recortada o
//! Windows desenha a barra de título clássica nas pontas transparentes. Ver `sys::remove_frame`.
//!
//! O arquivo tem três partes: geometria e regras (puras, testadas), o estado com os comandos, e a Win32.

use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, State};

/// Tamanho máximo da janela, em px lógicos (menor se a área útil do monitor não comportar). A interface
/// não consegue uma área maior que esta. Justo ao maior pedido da interface (o painel, 752 de largura, em `src/island.ts`):
/// superfície transparente maior só gasta memória de vídeo.
pub const WINDOW_W: f64 = 752.0;
pub const WINDOW_H: f64 = 480.0;
/// Caixa do repouso enquanto a interface ainda não informou a dela (px lógicos).
const DEFAULT_REST_BOX: (f64, f64) = (60.0, 60.0);
/// Um clique na bandeja logo depois de a perda de foco fechar o painel significa "fechar".
const TRAY_AFTER_BLUR: Duration = Duration::from_millis(500);
/// Teto de um arrasto (rede de segurança se o botão "prender").
const DRAG_LIMIT: Duration = Duration::from_secs(60);
/// Menor recorte com confirmação pendente (px lógicos): o menor cartão da interface (título e detalhe de
/// uma linha, sem aviso), com as margens. Quem mede o cartão de verdade é a interface.
const CONFIRM_MIN: (f64, f64) = (472.0, 226.0);
/// Segunda tentativa de foco (o Windows o recusa enquanto um menu está aberto).
const FOCUS_RETRY: Duration = Duration::from_millis(150);
/// Grava e aplica a aparência na mesma ordem (fila justa: quem chegou primeiro).
static APPEARANCE_WRITES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

// ───────────────────────── tipos do contrato ─────────────────────────

/// Tema da interface. `System` segue o do Windows (quem resolve é o WebView2, por `prefers-color-scheme`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RestMode {
    #[default]
    Capsule,
    Line,
    Mascot,
    Hidden,
}

pub const OPACITY_MIN: f64 = 0.2;
pub const OPACITY_MAX: f64 = 1.0;
pub const OPACITY_DEFAULT: f64 = 0.45;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Appearance {
    #[serde(default)]
    pub theme: Theme,
    pub rest_mode: RestMode,
    pub mascot_opacity: f64,
    pub hide_in_fullscreen: bool,
}

impl Default for Appearance {
    fn default() -> Self {
        Self {
            theme: Theme::default(),
            rest_mode: RestMode::default(),
            mascot_opacity: OPACITY_DEFAULT,
            hide_in_fullscreen: true,
        }
    }
}

impl Appearance {
    /// Traz a opacidade para dentro dos limites.
    pub fn validated(mut self) -> Self {
        self.mascot_opacity = if self.mascot_opacity.is_finite() {
            self.mascot_opacity.clamp(OPACITY_MIN, OPACITY_MAX)
        } else {
            OPACITY_DEFAULT
        };
        self
    }

    /// Leitura tolerante do `settings.json`: um campo estragado vira o padrão dele, sem derrubar o resto
    /// do arquivo (as escolhas de áudio continuam valendo).
    pub fn lenient<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = serde_json::Value::deserialize(d)?;
        let def = Self::default();
        Ok(Self {
            theme: v
                .get("theme")
                .and_then(|t| Theme::deserialize(t).ok())
                .unwrap_or(def.theme),
            rest_mode: v
                .get("rest_mode")
                .and_then(|m| RestMode::deserialize(m).ok())
                .unwrap_or(def.rest_mode),
            mascot_opacity: v
                .get("mascot_opacity")
                .and_then(serde_json::Value::as_f64)
                .unwrap_or(def.mascot_opacity),
            hide_in_fullscreen: v
                .get("hide_in_fullscreen")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(def.hide_in_fullscreen),
        }
        .validated())
    }
}

/// Ponto da tela em px físicos (centro do mascote).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

impl Point {
    pub fn lenient<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Self>, D::Error> {
        let v = serde_json::Value::deserialize(d)?;
        Ok(Self::deserialize(v).ok())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Shape {
    Rest,
    Active,
    Peek,
    Panel,
    Confirm,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum OriginX {
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum OriginY {
    Top,
    Bottom,
}

/// Onde a ilha se prende dentro da janela.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Layout {
    pub origin_x: OriginX,
    pub origin_y: OriginY,
}

/// Resposta de `island_layout`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct LayoutReply {
    #[serde(flatten)]
    pub layout: Layout,
    /// O recorte pedido está em vigor (recusado: pedido de confirmação trocado ou pendente).
    pub applied: bool,
    /// Área máxima agora, em px lógicos, já descontada a área útil do monitor.
    pub max_width: f64,
    pub max_height: f64,
}

const TOP_CENTER: Layout = Layout {
    origin_x: OriginX::Center,
    origin_y: OriginY::Top,
};

/// Por que o Spark mostrou a ilha (`spark://overlay-shown`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Reason {
    Text,
    Voice,
    Confirm,
}

impl Reason {
    fn takes_focus(self) -> bool {
        matches!(self, Reason::Text | Reason::Confirm)
    }
}

// ───────────────────────── geometria (pura) ─────────────────────────

/// Retângulo em px físicos.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    fn right(self) -> i32 {
        self.x + self.w
    }

    fn bottom(self) -> i32 {
        self.y + self.h
    }

    fn covers(self, o: Rect) -> bool {
        self.x <= o.x && self.y <= o.y && self.right() >= o.right() && self.bottom() >= o.bottom()
    }

    /// Distância ao quadrado de um ponto até o retângulo (0 = dentro). O ponto vem do `settings.json`:
    /// qualquer `i32` precisa caber na conta.
    fn distance2(self, p: Point) -> i128 {
        let axis = |start: i32, len: i32, v: i32| {
            let (start, len, v) = (i128::from(start), i128::from(len), i128::from(v));
            (start - v).max(v - (start + len - 1)).max(0)
        };
        let (dx, dy) = (axis(self.x, self.w, p.x), axis(self.y, self.h, p.y));
        dx * dx + dy * dy
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Monitor {
    pub bounds: Rect,
    /// Área útil (sem a barra de tarefas).
    pub work: Rect,
    pub scale: f64,
    pub primary: bool,
}

fn physical(logical: f64, scale: f64) -> i32 {
    (logical * scale).round() as i32
}

/// Monitor da ilha: o principal; com o mascote salvo, o que contém o ponto (ou o mais próximo).
fn pick_monitor(monitors: &[Monitor], mode: RestMode, mascot: Option<Point>) -> Option<Monitor> {
    let primary = monitors
        .iter()
        .find(|m| m.primary)
        .or_else(|| monitors.first());
    match mascot {
        Some(p) if mode == RestMode::Mascot => {
            monitors.iter().min_by_key(|m| m.bounds.distance2(p))
        }
        _ => primary,
    }
    .copied()
}

fn window_size(m: &Monitor) -> (i32, i32) {
    (
        physical(WINDOW_W, m.scale).min(m.work.w),
        physical(WINDOW_H, m.scale).min(m.work.h),
    )
}

/// Área máxima da ilha no monitor, em px lógicos (arredondada para baixo: nada além do que cabe).
fn max_area(m: &Monitor) -> (f64, f64) {
    let one = |max: f64, work: i32| (f64::from(work) / m.scale).floor().min(max);
    (one(WINDOW_W, m.work.w), one(WINDOW_H, m.work.h))
}

/// Caixa do repouso em px físicos (nunca maior que a área útil).
fn rest_box_px(m: &Monitor, rest_box: (f64, f64)) -> (i32, i32) {
    (
        physical(rest_box.0, m.scale).clamp(1, m.work.w.max(1)),
        physical(rest_box.1, m.scale).clamp(1, m.work.h.max(1)),
    )
}

/// Traz o centro do mascote para onde a caixa dele cabe inteira na área útil.
fn clamp_center(c: Point, bx: (i32, i32), work: Rect) -> Point {
    let one = |v: i32, size: i32, start: i32, len: i32| {
        let min = start + size / 2;
        let max = (start + len - (size - size / 2)).max(min);
        v.clamp(min, max)
    };
    Point {
        x: one(c.x, bx.0, work.x, work.w),
        y: one(c.y, bx.1, work.y, work.h),
    }
}

/// Centro do mascote a usar: o salvo (trazido para dentro) ou o topo central da área útil.
fn mascot_center(m: &Monitor, saved: Option<Point>, rest_box: (f64, f64)) -> Point {
    let bx = rest_box_px(m, rest_box);
    let c = saved.unwrap_or(Point {
        x: m.work.x + m.work.w / 2,
        y: m.work.y + bx.1 / 2,
    });
    clamp_center(c, bx, m.work)
}

/// Origem pelo quadrante do mascote: a ilha cresce na direção do meio da tela; no meio exato da largura
/// (a posição inicial), cresce para os dois lados. Nos outros modos, topo central.
fn origin_for(mode: RestMode, center: Point, work: Rect) -> Layout {
    if mode != RestMode::Mascot {
        return TOP_CENTER;
    }
    let from_middle = center.x - (work.x + work.w / 2);
    Layout {
        origin_x: if from_middle.abs() <= 1 {
            OriginX::Center
        } else if from_middle < 0 {
            OriginX::Left
        } else {
            OriginX::Right
        },
        origin_y: if center.y < work.y + work.h / 2 {
            OriginY::Top
        } else {
            OriginY::Bottom
        },
    }
}

/// A área da ilha em coordenadas da janela. `size` em px lógicos; `None` = a janela inteira.
fn island_rect(win: (i32, i32), layout: Layout, size: Option<(f64, f64)>, scale: f64) -> Rect {
    let Some((lw, lh)) = size else {
        return Rect {
            x: 0,
            y: 0,
            w: win.0,
            h: win.1,
        };
    };
    // Arredonda para fora: um pixel a mais não corta a borda da ilha.
    let w = (lw * scale).max(0.0).min(f64::from(win.0));
    let h = (lh * scale).max(0.0).min(f64::from(win.1));
    let (x0, x1) = match layout.origin_x {
        OriginX::Left => (0, w.ceil() as i32),
        OriginX::Right => (win.0 - w.ceil() as i32, win.0),
        OriginX::Center => {
            let left = (f64::from(win.0) - w) / 2.0;
            (left.floor() as i32, (left + w).ceil() as i32)
        }
    };
    let (y0, y1) = match layout.origin_y {
        OriginY::Top => (0, h.ceil() as i32),
        OriginY::Bottom => (win.1 - h.ceil() as i32, win.1),
    };
    Rect {
        x: x0,
        y: y0,
        w: x1 - x0,
        h: y1 - y0,
    }
}

/// Posição da janela (na tela) e recorte (na janela) para uma forma.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Plan {
    window: Rect,
    region: Rect,
}

fn plan(
    m: &Monitor,
    mode: RestMode,
    saved: Option<Point>,
    rest_box: (f64, f64),
    layout: Layout,
    size: Option<(f64, f64)>,
) -> Plan {
    let win = window_size(m);
    let region = island_rect(win, layout, size, m.scale);
    let (mut x, mut y) = if mode == RestMode::Mascot {
        let c = mascot_center(m, saved, rest_box);
        let w = window_for_center(c, layout, win, rest_box_px(m, rest_box));
        (w.x, w.y)
    } else {
        (m.work.x + (m.work.w - win.0) / 2, m.work.y)
    };
    // A ilha (não a janela, que é quase toda transparente) precisa caber na área útil.
    let shift = |pos: i32, start: i32, len: i32, work_start: i32, work_len: i32| {
        let min = work_start - start;
        let max = (work_start + work_len - (start + len)).max(min);
        pos.clamp(min, max)
    };
    x = shift(x, region.x, region.w, m.work.x, m.work.w);
    y = shift(y, region.y, region.h, m.work.y, m.work.h);
    Plan {
        window: Rect {
            x,
            y,
            w: win.0,
            h: win.1,
        },
        region,
    }
}

/// Janela que põe o centro do mascote em `c`: o canto (ou meio) apontado pela origem coincide com o da
/// caixa do mascote. Sem trazer para dentro de nada.
fn window_for_center(c: Point, layout: Layout, win: (i32, i32), bx: (i32, i32)) -> Rect {
    let x = match layout.origin_x {
        OriginX::Left => c.x.saturating_sub(bx.0 / 2),
        OriginX::Center => c.x.saturating_sub(win.0 / 2),
        OriginX::Right => c.x.saturating_sub(bx.0 / 2).saturating_add(bx.0 - win.0),
    };
    let y = match layout.origin_y {
        OriginY::Top => c.y.saturating_sub(bx.1 / 2),
        OriginY::Bottom => c.y.saturating_sub(bx.1 / 2).saturating_add(bx.1 - win.1),
    };
    Rect {
        x,
        y,
        w: win.0,
        h: win.1,
    }
}

/// Plano durante um arrasto: segue o centro pedido, mesmo além da borda, com o tamanho e a escala do
/// monitor onde o centro está (posição, tamanho e recorte mudam juntos ao trocar de escala).
fn drag_plan(
    m: &Monitor,
    center: Point,
    rest_box: (f64, f64),
    layout: Layout,
    size: Option<(f64, f64)>,
) -> Plan {
    let win = window_size(m);
    Plan {
        window: window_for_center(center, layout, win, rest_box_px(m, rest_box)),
        region: island_rect(win, layout, size, m.scale),
    }
}

/// Centro do mascote a partir da posição da janela (inverso de [`window_for_center`]).
fn center_from_window(window: Rect, layout: Layout, bx: (i32, i32)) -> Point {
    Point {
        x: match layout.origin_x {
            OriginX::Left => window.x + bx.0 / 2,
            OriginX::Center => window.x + window.w / 2,
            OriginX::Right => window.right() - bx.0 + bx.0 / 2,
        },
        y: match layout.origin_y {
            OriginY::Top => window.y + bx.1 / 2,
            OriginY::Bottom => window.bottom() - bx.1 + bx.1 / 2,
        },
    }
}

// ───────────────────────── regras (puras) ─────────────────────────

/// "Em uso": painel aberto ou confirmação na tela. Estar visível não basta.
fn engaged(panel_open: bool, confirm_pending: bool) -> bool {
    panel_open || confirm_pending
}

/// Toque em Ctrl+Espaço.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tap {
    CancelVoice,
    /// Recolher (nega a confirmação pendente).
    Collapse,
    OpenPanel,
}

fn tap_action(voice_active: bool, panel_open: bool, confirm_pending: bool) -> Tap {
    if voice_active {
        Tap::CancelVoice
    } else if engaged(panel_open, confirm_pending) {
        Tap::Collapse
    } else {
        Tap::OpenPanel
    }
}

/// Perder o foco recolhe? Nunca com confirmação pendente; e só há o que recolher num painel (a espiada não
/// tem foco: o aviso que chega nela é o da própria devolução, e não a fecha). O aviso chega atrasado: se a ilha já
/// voltou à frente (`still_foreground`), ele é de antes e não fecha o painel recém-aberto.
fn blur_collapses(
    panel_open: bool,
    confirm_pending: bool,
    shape: Shape,
    still_foreground: bool,
) -> bool {
    !still_foreground && !confirm_pending && (panel_open || shape == Shape::Panel)
}

/// Entrar numa forma passiva devolve o foco, se a ilha o tem.
fn releases_focus(shape: Shape, confirm_pending: bool) -> bool {
    !confirm_pending && matches!(shape, Shape::Rest | Shape::Active | Shape::Peek)
}

/// A confirmação terminou com a ilha em segundo plano: o painel que estava aberto não volta por cima do
/// trabalho, recolhe.
fn collapses_after_confirm(panel_open: bool, confirm_pending: bool, foreground: bool) -> bool {
    panel_open && !confirm_pending && !foreground
}

/// Formas passivas: clicar ou arrastar nelas não ativa a janela.
fn passive(shape: Shape, panel_open: bool, confirm_pending: bool) -> bool {
    !engaged(panel_open, confirm_pending)
        && matches!(shape, Shape::Rest | Shape::Active | Shape::Peek)
}

fn should_show(
    ui_ready: bool,
    confirm_pending: bool,
    shape: Shape,
    look: Appearance,
    fullscreen: bool,
) -> bool {
    if confirm_pending {
        return true; // uma confirmação pendente nunca fica invisível
    }
    if !ui_ready {
        return false; // a interface ainda não desenhou nada
    }
    shape != Shape::Rest
        || (look.rest_mode != RestMode::Hidden && !(look.hide_in_fullscreen && fullscreen))
}

/// Um `confirm` só vale se for do pedido pendente (`confirm_id`; sem pendência, `None`). Com confirmação
/// pendente, só ele muda o recorte: qualquer outro pedido (até um `panel` que estava a caminho) cortaria o
/// cartão.
fn layout_allowed(shape: Shape, pending: Option<u64>, confirm_id: Option<u64>) -> bool {
    match shape {
        Shape::Confirm => confirm_id == pending,
        _ => pending.is_none(),
    }
}

/// Janelas do shell: cobrem o monitor sem ser um "app em tela cheia".
fn is_shell_class(class: &str) -> bool {
    matches!(
        class,
        "Progman"
            | "WorkerW"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "NotifyIconOverflowWindow"
            | "TopLevelWindowForOverflowXamlIsland"
            | "XamlExplorerHostIslandWindow"
            | "MultitaskingViewFrame"
            | "ForegroundStaging"
            | "Windows.UI.Core.CoreWindow"
    )
}

/// A janela em primeiro plano.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Foreground {
    hwnd: isize,
    rect: Rect,
    class: String,
    /// Maximizada comum (com barra de título): cobre o monitor quando a barra de tarefas se esconde.
    maximized_captioned: bool,
    own: bool,
}

impl Foreground {
    /// Um app de terceiros (nem o Spark, nem o shell).
    fn is_app(&self) -> bool {
        !self.own && !is_shell_class(&self.class)
    }

    fn is_fullscreen_on(&self, monitor: Rect) -> bool {
        self.is_app() && !self.maximized_captioned && self.rect.covers(monitor)
    }
}

/// Há um app em tela cheia no monitor `monitor`, onde a ilha está? Com o foco na própria ilha o estado
/// se mantém, desde que ela continue no monitor a que ele se refere (`current_on`).
fn next_fullscreen(
    current: bool,
    current_on: Rect,
    monitor: Rect,
    foreground: Option<&Foreground>,
) -> bool {
    match foreground {
        Some(f) if !f.own => f.is_fullscreen_on(monitor),
        Some(_) => current && current_on == monitor,
        None => false,
    }
}

/// Só vale acompanhar os movimentos da janela da frente se a tela cheia pode esconder a ilha.
fn follows_fullscreen(look: Appearance) -> bool {
    look.hide_in_fullscreen && look.rest_mode != RestMode::Hidden
}

/// Aviso do Windows entregue à vigia.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notice {
    /// Outra janela veio para a frente (ou a vigia acabou de começar).
    Foreground,
    /// A janela da frente mudou de posição ou tamanho.
    Moved,
    /// Resolução, monitores ou área útil (barra de tarefas) mudaram.
    Screen,
    /// A aparência mudou.
    Settings,
}

// ───────────────────────── estado ─────────────────────────

struct Inner {
    /// HWND da janela `overlay` (0 = indisponível).
    hwnd: isize,
    look: Appearance,
    mascot: Option<Point>,
    shape: Shape,
    /// Área pedida (px lógicos); `None` = a janela inteira (provisório, até a interface informar).
    size: Option<(f64, f64)>,
    rest_box: (f64, f64),
    /// Origem que a interface conhece: só `island_layout` a muda (senão o desenho e o recorte divergem).
    layout: Layout,
    /// A interface já chamou `island_layout` ao menos uma vez.
    ui_ready: bool,
    /// Chamado antes de a interface carregar: repetido quando ela aparecer.
    queued: Option<Reason>,
    panel_open: bool,
    /// Pedido de confirmação a que a forma `confirm` se refere.
    card_id: Option<u64>,
    fullscreen: bool,
    /// Monitor a que `fullscreen` se refere.
    fullscreen_on: Rect,
    /// Geometria das telas, relida nos avisos do Windows (não a cada movimento de janela).
    monitors: Vec<Monitor>,
    drag: Option<Drag>,
    /// Área máxima que a interface conhece (a última resposta de `island_layout`).
    told_max: (f64, f64),
    /// Para onde devolver o foco.
    previous: isize,
    blur_closed_at: Option<Instant>,
    region: Option<Rect>,
}

impl Inner {
    fn new(hwnd: isize, look: Appearance, mascot: Option<Point>) -> Self {
        Self {
            hwnd,
            look,
            mascot,
            shape: Shape::Rest,
            size: Some((0.0, 0.0)),
            rest_box: DEFAULT_REST_BOX,
            layout: TOP_CENTER,
            ui_ready: false,
            queued: None,
            panel_open: false,
            card_id: None,
            fullscreen: false,
            fullscreen_on: Rect::default(),
            monitors: Vec::new(),
            drag: None,
            told_max: (WINDOW_W, WINDOW_H),
            previous: 0,
            blur_closed_at: None,
            region: None,
        }
    }
}

/// Um arrasto em andamento.
struct Drag {
    /// Centro do mascote quando começou.
    from: Point,
    /// Onde ele deve estar agora.
    to: Point,
    /// Encerra o laço que lê o mouse e anula os movimentos ainda na fila.
    stop: Arc<AtomicBool>,
}

impl Drag {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
}

fn offset(from: Point, (dx, dy): (i32, i32)) -> Point {
    Point {
        x: from.x.saturating_add(dx),
        y: from.y.saturating_add(dy),
    }
}

/// Monitor onde a ilha está (no arrasto, o do ponto onde o mascote vai).
fn current_monitor(s: &Inner) -> Option<Monitor> {
    match s.drag.as_ref().filter(|d| !d.stopped()) {
        Some(d) => pick_monitor(&s.monitors, RestMode::Mascot, Some(d.to)),
        None => pick_monitor(&s.monitors, s.look.rest_mode, s.mascot),
    }
}

/// A interface precisa chamar `island_layout` de novo: a origem ou a área máxima deixaram de valer.
fn needs_relayout(s: &Inner) -> bool {
    s.ui_ready
        && current_monitor(s).is_some_and(|m| {
            let center = mascot_center(&m, s.mascot, s.rest_box);
            origin_for(s.look.rest_mode, center, m.work) != s.layout || max_area(&m) != s.told_max
        })
}

/// Onde o mascote fica ao ser largado em `at`: inteiro na área útil do monitor dali.
fn settle(monitors: &[Monitor], at: Point, rest_box: (f64, f64)) -> Option<(Point, Monitor)> {
    let m = pick_monitor(monitors, RestMode::Mascot, Some(at))?;
    Some((clamp_center(at, rest_box_px(&m, rest_box), m.work), m))
}

/// Começa um arrasto (só no modo `mascot`, e nunca com confirmação pendente). `window`: onde a janela
/// está, de onde sai o centro que o usuário vê.
fn start_drag(s: &mut Inner, pending: bool, window: Option<Rect>) -> Option<Arc<AtomicBool>> {
    if pending || s.look.rest_mode != RestMode::Mascot || s.drag.is_some() {
        return None;
    }
    let m = pick_monitor(&s.monitors, RestMode::Mascot, s.mascot)?;
    let from = window.map_or_else(
        || mascot_center(&m, s.mascot, s.rest_box),
        |w| center_from_window(w, s.layout, rest_box_px(&m, s.rest_box)),
    );
    let stop = Arc::new(AtomicBool::new(false));
    s.drag = Some(Drag {
        from,
        to: from,
        stop: stop.clone(),
    });
    Some(stop)
}

/// Uma confirmação encerra o arrasto: o mascote fica onde chegou e a janela volta a ser posicionada
/// para caber na tela.
fn interrupt_drag(s: &mut Inner) {
    let Some(d) = &s.drag else { return };
    if d.stop.swap(true, Ordering::Relaxed) || d.to == d.from {
        return;
    }
    if let Some((c, _)) = settle(&s.monitors, d.to, s.rest_box) {
        s.mascot = Some(c);
    }
}

/// Fim do arrasto. `delta`: quanto o mouse andou (`None` = nada). Devolve a posição a gravar e se a
/// interface precisa de um layout novo.
fn finish_drag(s: &mut Inner, delta: Option<(i32, i32)>) -> Option<(Point, bool)> {
    let d = s.drag.take()?;
    // Interrompido: vale onde estava na interrupção, não onde o mouse soltou.
    let interrupted = d.stop.swap(true, Ordering::Relaxed);
    let to = match delta {
        Some(delta) if !interrupted => offset(d.from, delta),
        _ => d.to,
    };
    if to == d.from && (interrupted || delta.is_none()) {
        return None;
    }
    let (c, m) = settle(&s.monitors, to, s.rest_box)?;
    s.mascot = Some(c);
    let relayout =
        origin_for(RestMode::Mascot, c, m.work) != s.layout || max_area(&m) != s.told_max;
    Some((c, relayout))
}

/// Forma provisória até a interface chamar `island_layout`; não desfaz o que ela já informou.
fn provisional(s: &mut Inner, reason: Reason, confirm_pending: bool) {
    if reason == Reason::Text {
        s.panel_open = true;
    }
    if !s.ui_ready {
        s.queued = Some(reason);
    }
    match reason {
        Reason::Text if s.shape != Shape::Panel && !confirm_pending => {
            s.shape = Shape::Panel;
            s.size = None;
        }
        Reason::Voice if s.shape == Shape::Rest => s.shape = Shape::Active,
        _ => {}
    }
}

/// Antes de a interface informar o tamanho do cartão `id`, vale a janela inteira.
fn provisional_confirm(s: &mut Inner, id: u64) {
    if s.card_id != Some(id) {
        s.card_id = Some(id);
        s.shape = Shape::Confirm;
        s.size = None;
    }
}

/// `island_layout`. Devolve se o foco deve ser devolvido e a resposta.
fn apply_layout(
    s: &mut Inner,
    shape: Shape,
    width: f64,
    height: f64,
    pending: Option<u64>,
    confirm_id: Option<u64>,
) -> (bool, LayoutReply) {
    let finite = |v: f64, max: f64| {
        if v.is_finite() {
            v.clamp(0.0, max)
        } else {
            0.0
        }
    };
    let (mut width, mut height) = (finite(width, WINDOW_W), finite(height, WINDOW_H));
    s.ui_ready = true;
    let allowed = layout_allowed(shape, pending, confirm_id);
    if allowed {
        if pending.is_some() {
            (width, height) = (width.max(CONFIRM_MIN.0), height.max(CONFIRM_MIN.1));
            s.card_id = pending;
        }
        s.shape = shape;
        s.size = Some((width, height));
        match shape {
            Shape::Panel => s.panel_open = true,
            Shape::Confirm => {}
            _ => s.panel_open = false,
        }
        if shape == Shape::Rest && width > 0.0 && height > 0.0 {
            s.rest_box = (width, height);
        }
    }
    // Durante um arrasto a origem não muda: a interface e o recorte seguem ancorados no mesmo canto.
    if s.drag.is_none()
        && let Some(m) = pick_monitor(&s.monitors, s.look.rest_mode, s.mascot)
    {
        let center = mascot_center(&m, s.mascot, s.rest_box);
        s.layout = origin_for(s.look.rest_mode, center, m.work);
    }
    s.told_max = current_monitor(s).map_or((WINDOW_W, WINDOW_H), |m| max_area(&m));
    let reply = LayoutReply {
        layout: s.layout,
        applied: allowed,
        max_width: s.told_max.0,
        max_height: s.told_max.1,
    };
    let release = allowed && releases_focus(shape, pending.is_some());
    (release, reply)
}

/// Como a janela deve estar agora.
struct Frame {
    plan: Plan,
    region_changed: bool,
    show: bool,
    passive: bool,
}

fn frame(s: &mut Inner, confirm_pending: bool) -> Option<Frame> {
    if confirm_pending {
        interrupt_drag(s);
    }
    let dragged = s.drag.as_ref().filter(|d| !d.stopped()).map(|d| d.to);
    let plan = match dragged {
        Some(c) => {
            let m = pick_monitor(&s.monitors, RestMode::Mascot, Some(c))?;
            drag_plan(&m, c, s.rest_box, s.layout, s.size)
        }
        None => {
            let m = pick_monitor(&s.monitors, s.look.rest_mode, s.mascot)?;
            plan(&m, s.look.rest_mode, s.mascot, s.rest_box, s.layout, s.size)
        }
    };
    let region_changed = s.region != Some(plan.region);
    s.region = Some(plan.region);
    Some(Frame {
        plan,
        region_changed,
        show: should_show(s.ui_ready, confirm_pending, s.shape, s.look, s.fullscreen),
        passive: passive(s.shape, s.panel_open, confirm_pending),
    })
}

pub struct Island(Mutex<Inner>);

impl Island {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn island(app: &AppHandle) -> Option<State<'_, Island>> {
    app.try_state::<Island>()
}

/// Cria o estado. Roda depois de `voice::setup` (dono do `settings.json`). Nada aparece até a interface
/// chamar `island_layout`.
pub fn setup(app: &AppHandle) {
    let (look, mascot) = crate::voice::island_settings(app);
    let hwnd = app
        .get_webview_window(crate::OVERLAY)
        .and_then(|w| w.hwnd().ok())
        .map_or(0, |h| h.0 as isize);
    if hwnd == 0 {
        log::warn!("ilha: janela indisponível");
    } else if !sys::remove_frame(hwnd) {
        // `setup` roda na thread principal, a dona da janela: a subclasse só entra por ela.
        log::warn!("ilha: a barra de título pode aparecer atrás da ilha");
    }
    app.manage(Island(Mutex::new(Inner::new(hwnd, look, mascot))));
    refresh_monitors(app);
    let app = app.clone();
    if let Err(e) = std::thread::Builder::new()
        .name("spark-ilha".into())
        .spawn(move || sys::watch(Box::new(move |notice| on_notice(&app, notice))))
    {
        log::warn!("ilha: vigia não iniciou: {e}");
    }
}

fn on_main(app: &AppHandle, f: impl FnOnce(&AppHandle) + Send + 'static) {
    let a = app.clone();
    if let Err(e) = app.run_on_main_thread(move || f(&a)) {
        log::warn!("ilha: thread principal indisponível: {e}");
    }
}

fn refresh_monitors(app: &AppHandle) {
    let monitors = sys::monitors();
    if let Some(st) = island(app) {
        st.lock().monitors = monitors;
    }
}

/// Leva a janela ao estado atual (posição, recorte, visibilidade). Só na thread principal.
fn reconcile(app: &AppHandle) {
    let Some(st) = island(app) else { return };
    let pending = crate::confirm::has_pending(app);
    if st.lock().monitors.is_empty() {
        refresh_monitors(app);
    }
    // Nada de Win32 com o lock travado: mexer na janela pode reentrar nos eventos dela.
    let (hwnd, f) = {
        let mut s = st.lock();
        let Some(f) = frame(&mut s, pending) else {
            return;
        };
        (s.hwnd, f)
    };
    if hwnd == 0 {
        return;
    }
    sys::set_no_activate(hwnd, f.passive);
    sys::place(hwnd, f.plan.window);
    if f.region_changed && !sys::set_region(hwnd, f.plan.region) {
        st.lock().region = None; // tenta de novo na próxima
    }
    sys::set_visible(hwnd, f.show);
}

/// Devolve o foco ao app anterior, se é a ilha que o tem.
fn release_focus(app: &AppHandle) {
    let Some(st) = island(app) else { return };
    let (hwnd, previous) = {
        let s = st.lock();
        (s.hwnd, s.previous)
    };
    if hwnd != 0 {
        sys::release_focus(hwnd, previous);
    }
}

/// `false`: o Windows recusou.
fn take_focus(app: &AppHandle) -> bool {
    let Some(st) = island(app) else { return true };
    let hwnd = st.lock().hwnd;
    if hwnd == 0 {
        return true;
    }
    if let Some(fg) = sys::foreground().filter(Foreground::is_app) {
        st.lock().previous = fg.hwnd;
    }
    sys::take_focus(hwnd)
}

/// Dá o foco enquanto `wanted` valer (conferido antes de cada tentativa); se o Windows recusar (menu
/// aberto), tenta mais uma vez.
fn focus_while(app: &AppHandle, wanted: impl Fn(&AppHandle) -> bool + Send + 'static) {
    if !wanted(app) || take_focus(app) {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(FOCUS_RETRY).await;
        on_main(&app, move |app| {
            if wanted(app) && !take_focus(app) {
                log::warn!("ilha: o Windows recusou o foco");
            }
        });
    });
}

// ───────────────────────── API do núcleo ─────────────────────────

/// Painel aberto ou confirmação na tela.
pub fn is_engaged(app: &AppHandle) -> bool {
    let pending = crate::confirm::has_pending(app);
    let open = island(app).is_some_and(|st| st.lock().panel_open);
    engaged(open, pending)
}

/// Mostra a ilha por texto ou voz (`spark://overlay-shown`). Só `text` toma o foco.
pub fn show(app: &AppHandle, reason: Reason) {
    let Some(st) = island(app) else { return };
    let pending = crate::confirm::has_pending(app);
    provisional(&mut st.lock(), reason, pending);
    on_main(app, move |app| {
        reconcile(app);
        let ready = island(app).is_some_and(|st| st.lock().ui_ready);
        if reason.takes_focus() && ready {
            focus_while(app, |app| {
                island(app).is_some_and(|st| st.lock().panel_open)
            });
        }
    });
    emit_shown(app, reason);
}

/// Mostra o cartão do pedido `id` e toma o foco. Na thread principal, revalidado antes de cada efeito: o
/// pedido pode ser resolvido por outra thread a qualquer momento (voz, prazo).
pub fn show_confirm(app: &AppHandle, id: u64) {
    on_main(app, move |app| {
        let current = move |app: &AppHandle| crate::confirm::pending_id(app) == Some(id);
        let Some(st) = island(app) else { return };
        if !current(app) {
            return;
        }
        provisional_confirm(&mut st.lock(), id);
        reconcile(app);
        focus_while(app, current);
        if current(app) {
            emit_shown(app, Reason::Confirm);
        }
    });
}

/// Uma confirmação terminou, por qualquer via: se a ilha não está em primeiro plano, o painel recolhe.
pub fn on_confirm_end(app: &AppHandle) {
    on_main(app, |app| {
        let Some(st) = island(app) else { return };
        let pending = crate::confirm::has_pending(app);
        let hwnd = st.lock().hwnd;
        let foreground = hwnd != 0 && sys::is_foreground(hwnd);
        {
            let mut s = st.lock();
            if !collapses_after_confirm(s.panel_open, pending, foreground) {
                return;
            }
            s.panel_open = false;
        }
        emit_rest(app);
    });
}

fn emit_shown(app: &AppHandle, reason: Reason) {
    #[derive(Clone, Serialize)]
    struct Shown {
        reason: Reason,
    }
    let _ = app.emit("spark://overlay-shown", Shown { reason });
}

/// Fecha o painel e devolve o foco. `notify`: avisa a interface (`spark://island-rest`); não é preciso
/// quando o pedido veio dela. A forma não muda aqui: a interface anima e chama `island_layout`.
fn collapse(app: &AppHandle, notify: bool) {
    let Some(st) = island(app) else { return };
    {
        let mut s = st.lock();
        s.panel_open = false;
        s.queued = None;
    }
    if notify {
        emit_rest(app);
    }
    on_main(app, release_focus);
}

fn emit_rest(app: &AppHandle) {
    let _ = app.emit("spark://island-rest", ());
}

/// Recolher a pedido do usuário: nega a confirmação pendente.
pub fn dismiss(app: &AppHandle, notify: bool) {
    crate::confirm::on_overlay_hidden(app);
    collapse(app, notify);
}

/// Toque curto em Ctrl+Espaço.
pub fn tap(app: &AppHandle) {
    let open = island(app).is_some_and(|st| st.lock().panel_open);
    match tap_action(
        crate::voice::interaction_active(app),
        open,
        crate::confirm::has_pending(app),
    ) {
        Tap::CancelVoice => crate::voice::cancel(app),
        Tap::Collapse => dismiss(app, true),
        Tap::OpenPanel => crate::show_overlay(app, Reason::Text),
    }
}

/// Clique no ícone da bandeja: abre ou recolhe o painel.
pub fn tray_click(app: &AppHandle) {
    let (open, just_blurred) = island(app).map_or((false, false), |st| {
        let mut s = st.lock();
        let recent = s
            .blur_closed_at
            .take()
            .is_some_and(|t| t.elapsed() < TRAY_AFTER_BLUR);
        (s.panel_open, recent)
    });
    if engaged(open, crate::confirm::has_pending(app)) {
        dismiss(app, true);
    } else if !just_blurred {
        crate::show_overlay(app, Reason::Text);
    }
}

/// A ilha perdeu o foco.
pub fn on_blur(app: &AppHandle) {
    let Some(st) = island(app) else { return };
    let pending = crate::confirm::has_pending(app);
    let hwnd = st.lock().hwnd;
    let still_foreground = hwnd != 0 && sys::is_foreground(hwnd);
    {
        let mut s = st.lock();
        if !blur_collapses(s.panel_open, pending, s.shape, still_foreground) {
            return;
        }
        if s.panel_open {
            s.blur_closed_at = Some(Instant::now());
        }
        s.panel_open = false;
    }
    emit_rest(app);
}

/// Escala mudou: reposiciona depois que o Windows terminar de aplicar a mudança.
pub fn on_scale_changed(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        on_main(&app, |app| {
            refresh_monitors(app);
            if let Some(st) = island(app) {
                st.lock().region = None;
            }
            reconcile(app);
            if island(app).is_some_and(|st| needs_relayout(&st.lock())) {
                emit_appearance(app);
            }
        });
    });
}

// ───────────────────────── comandos ─────────────────────────

/// Área visível e clicável. Comando síncrono (thread principal): quando responde, o recorte já vale.
/// `confirm_id`: o pedido a que um `confirm` se refere.
#[tauri::command]
pub fn island_layout(
    app: AppHandle,
    st: State<'_, Island>,
    shape: Shape,
    width: f64,
    height: f64,
    confirm_id: Option<u64>,
) -> LayoutReply {
    let pending = crate::confirm::pending_id(&app);
    if st.lock().monitors.is_empty() {
        refresh_monitors(&app);
    }
    let (release, queued, mut reply) = {
        let mut s = st.lock();
        let (release, reply) = apply_layout(&mut s, shape, width, height, pending, confirm_id);
        (release, s.queued.take(), reply)
    };
    if release {
        release_focus(&app);
    }
    reconcile(&app);
    // `reconcile` esquece o recorte quando o Windows o recusa.
    reply.applied &= st.lock().region.is_some();
    if let Some(reason) = queued {
        // Depois de a resposta chegar à interface.
        tauri::async_runtime::spawn(async move { show(&app, reason) });
    }
    reply
}

/// O usuário abriu o painel: marca "em uso" e dá o foco.
#[tauri::command]
pub fn island_open(app: AppHandle, st: State<'_, Island>) {
    {
        let mut s = st.lock();
        s.panel_open = true;
        if s.shape != Shape::Panel && s.shape != Shape::Confirm {
            s.shape = Shape::Panel;
            s.size = None;
        }
    }
    reconcile(&app);
    take_focus(&app);
    crate::voice::preload(&app);
    crate::display::touch(true);
}

/// Arrasta o mascote enquanto o botão do mouse estiver apertado (só no modo `mascot`). Responde ao
/// soltar, ou antes, se uma confirmação abrir.
///
/// Não usa o arrasto do sistema (`start_dragging`): ele ativa a janela e não deixa o topo dela, que é
/// transparente, passar da borda da tela.
#[tauri::command]
pub async fn island_drag(app: AppHandle, st: State<'_, Island>) -> Result<(), String> {
    refresh_monitors(&app);
    let hwnd = st.lock().hwnd;
    if hwnd == 0 {
        return Ok(());
    }
    let window = sys::window_rect(hwnd);
    // Conferido por último: um pedido pode ter aberto durante as leituras acima. Depois daqui, o
    // `reconcile` dele já encontra o arrasto e o encerra.
    let pending = crate::confirm::has_pending(&app);
    let Some(stop) = start_drag(&mut st.lock(), pending, window) else {
        return Ok(());
    };
    // Cada movimento é aplicado na thread principal, pelo mesmo caminho das outras mudanças: o que
    // encerrar o arrasto também anula os movimentos ainda na fila.
    let (mover, flag) = (app.clone(), stop.clone());
    let delta = tauri::async_runtime::spawn_blocking(move || {
        sys::drag(DRAG_LIMIT, &flag, |delta| {
            let flag = flag.clone();
            on_main(&mover, move |app| drag_move(app, &flag, delta));
        })
    })
    .await
    .unwrap_or_default();
    let moved = finish_drag(&mut st.lock(), delta);
    on_main(&app, reconcile);
    sys::poke(); // o mascote pode ter mudado de monitor: rever a tela cheia
    if let Some((center, relayout)) = moved {
        if relayout {
            // A interface reaplica o modo, chama `island_layout` e recebe a nova origem e área máxima.
            emit_appearance(&app);
        }
        let app = app.clone();
        tauri::async_runtime::spawn_blocking(move || {
            crate::voice::save_mascot_position(&app, center)
        })
        .await
        .map_err(|e| e.to_string())??;
    }
    Ok(())
}

fn drag_move(app: &AppHandle, stop: &Arc<AtomicBool>, delta: (i32, i32)) {
    let Some(st) = island(app) else { return };
    {
        let mut s = st.lock();
        let Some(d) = s
            .drag
            .as_mut()
            .filter(|d| Arc::ptr_eq(&d.stop, stop) && !d.stopped())
        else {
            return;
        };
        d.to = offset(d.from, delta);
    }
    reconcile(app);
}

#[tauri::command]
pub fn get_appearance(app: AppHandle) -> Appearance {
    island(&app).map_or_else(
        || crate::voice::island_settings(&app).0,
        |st| st.lock().look,
    )
}

/// Fora da thread principal: grava no disco.
#[tauri::command]
pub async fn set_appearance(app: AppHandle, appearance: Appearance) -> Result<(), String> {
    let look = appearance.validated();
    let _turn = APPEARANCE_WRITES.lock().await;
    let saver = app.clone();
    tauri::async_runtime::spawn_blocking(move || crate::voice::save_appearance(&saver, look))
        .await
        .map_err(|e| e.to_string())??;
    if let Some(st) = island(&app) {
        st.lock().look = look;
    }
    sys::poke(); // liga/desliga o acompanhamento de tela cheia
    on_main(&app, reconcile);
    emit_appearance(&app);
    Ok(())
}

fn emit_appearance(app: &AppHandle) {
    let _ = app.emit("spark://appearance", get_appearance(app.clone()));
}

// ───────────────────────── vigia ─────────────────────────

/// Reage aos avisos do Windows (nada periódico): app em tela cheia e mudança de monitor/resolução/barra de
/// tarefas. Devolve se os movimentos da janela da frente interessam.
fn on_notice(app: &AppHandle, notice: Notice) -> bool {
    let Some(st) = island(app) else { return false };
    // Movimentos de janela não mudam as telas: só os outros avisos as releem.
    if notice != Notice::Moved || st.lock().monitors.is_empty() {
        refresh_monitors(app);
    }
    let fg = sys::foreground();
    let screen = notice == Notice::Screen;
    let (changed, reorigin, follow) = {
        let mut s = st.lock();
        let m = pick_monitor(&s.monitors, s.look.rest_mode, s.mascot);
        let fullscreen = m
            .is_some_and(|m| next_fullscreen(s.fullscreen, s.fullscreen_on, m.bounds, fg.as_ref()));
        if let Some(m) = m {
            s.fullscreen_on = m.bounds;
        }
        if let Some(f) = fg.as_ref().filter(|f| f.is_app()) {
            s.previous = f.hwnd;
        }
        let changed = fullscreen != s.fullscreen;
        s.fullscreen = fullscreen;
        if screen {
            s.region = None;
        }
        let reorigin = screen && needs_relayout(&s);
        (changed, reorigin, follows_fullscreen(s.look))
    };
    if changed || screen {
        on_main(app, reconcile);
    }
    if reorigin {
        emit_appearance(app);
    }
    follow
}

// ───────────────────────── Win32 ─────────────────────────

#[cfg(windows)]
mod sys {
    use super::{Foreground, Monitor, Notice, Rect};
    use std::cell::{Cell, RefCell};
    use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
    use std::time::{Duration, Instant};
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        CreateRectRgn, DeleteObject, EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR,
        MONITORINFO, SetWindowRgn,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT,
        KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, SendInput, VK_LBUTTON, VK_LMENU, VK_RBUTTON,
    };
    use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, EVENT_OBJECT_LOCATIONCHANGE,
        EVENT_SYSTEM_FOREGROUND, GWL_EXSTYLE, GWL_STYLE, GetClassNameW, GetCursorPos,
        GetForegroundWindow, GetMessageW, GetSystemMetrics, GetWindowLongPtrW, GetWindowLongW,
        GetWindowRect, GetWindowThreadProcessId, HWND_TOPMOST, IsWindow, IsWindowVisible, IsZoomed,
        KillTimer, MSG, OBJID_WINDOW, PostMessageW, RegisterClassW, SM_SWAPBUTTON, SPI_SETWORKAREA,
        STYLESTRUCT, SW_HIDE, SW_SHOWNOACTIVATE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE,
        SWP_NOSIZE, SWP_NOZORDER, SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos,
        ShowWindow, WINDOW_EX_STYLE, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_APP,
        WM_DISPLAYCHANGE, WM_DPICHANGED, WM_NCACTIVATE, WM_NCDESTROY, WM_NCPAINT, WM_SETTINGCHANGE,
        WM_STYLECHANGING, WM_TIMER, WNDCLASSW, WS_CAPTION, WS_EX_APPWINDOW, WS_EX_NOACTIVATE,
        WS_EX_TOOLWINDOW, WS_POPUP,
    };
    use windows::core::{BOOL, w};

    fn h(hwnd: isize) -> HWND {
        HWND(hwnd as *mut core::ffi::c_void)
    }

    fn rect(r: RECT) -> Rect {
        Rect {
            x: r.left,
            y: r.top,
            w: r.right - r.left,
            h: r.bottom - r.top,
        }
    }

    fn rect_of(hwnd: HWND) -> Option<Rect> {
        let mut r = RECT::default();
        // SAFETY: ponteiro válido durante a chamada.
        unsafe { GetWindowRect(hwnd, &mut r) }.ok()?;
        Some(rect(r))
    }

    pub fn window_rect(hwnd: isize) -> Option<Rect> {
        rect_of(h(hwnd))
    }

    pub fn is_foreground(hwnd: isize) -> bool {
        // SAFETY: consulta sem ponteiros.
        unsafe { GetForegroundWindow() == h(hwnd) }
    }

    const FRAMELESS: usize = 1;
    /// Pedidos não documentados de desenho da moldura feitos pelo tema (uxtheme).
    const WM_NCUAHDRAWCAPTION: u32 = 0x00AE;
    const WM_NCUAHDRAWFRAME: u32 = 0x00AF;

    /// A janela nunca desenha área não cliente: perde o `WS_CAPTION` (e não o recupera quando o tao
    /// reescreve os estilos) e não repinta moldura ao ser ativada. Antes da primeira vez que ela aparece,
    /// na thread dona dela. `false`: o Windows recusou.
    pub fn remove_frame(hwnd: isize) -> bool {
        // SAFETY: HWND da própria janela; o callback é uma função estática, sem dados.
        unsafe {
            if !SetWindowSubclass(h(hwnd), Some(frameless_proc), FRAMELESS, 0).as_bool() {
                return false;
            }
            // A subclasse tira o `WS_CAPTION` de qualquer estilo gravado, inclusive deste.
            let style = GetWindowLongPtrW(h(hwnd), GWL_STYLE);
            SetWindowLongPtrW(h(hwnd), GWL_STYLE, style);
            let flags = SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
            if let Err(e) = SetWindowPos(h(hwnd), None, 0, 0, 0, 0, flags) {
                log::warn!("ilha: moldura não atualizada: {e}");
            }
        }
        true
    }

    unsafe extern "system" fn frameless_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        id: usize,
        _: usize,
    ) -> LRESULT {
        // SAFETY: repassa a mensagem recebida; `lparam` de `WM_STYLECHANGING` é um `STYLESTRUCT` válido.
        unsafe {
            match msg {
                WM_NCPAINT | WM_NCUAHDRAWCAPTION | WM_NCUAHDRAWFRAME => LRESULT(0),
                // O tao acompanha o foco por esta mensagem e a passa ao `DefWindowProc`, que com -1
                // troca o estado de ativação sem repintar.
                WM_NCACTIVATE => DefSubclassProc(hwnd, msg, wparam, LPARAM(-1)),
                WM_STYLECHANGING if wparam.0 as i32 == GWL_STYLE.0 => {
                    let result = DefSubclassProc(hwnd, msg, wparam, lparam);
                    (*(lparam.0 as *mut STYLESTRUCT)).styleNew &= !WS_CAPTION.0;
                    result
                }
                WM_NCDESTROY => {
                    let _ = RemoveWindowSubclass(hwnd, Some(frameless_proc), id);
                    DefSubclassProc(hwnd, msg, wparam, lparam)
                }
                _ => DefSubclassProc(hwnd, msg, wparam, lparam),
            }
        }
    }

    /// Clicar na janela (ou nos filhos do WebView2) deixa de ativá-la.
    pub fn set_no_activate(hwnd: isize, on: bool) {
        // SAFETY: só o estilo estendido da própria janela.
        unsafe {
            let now = GetWindowLongPtrW(h(hwnd), GWL_EXSTYLE);
            let flag = WS_EX_NOACTIVATE.0 as isize;
            let wanted = if on { now | flag } else { now & !flag };
            if now != wanted {
                SetWindowLongPtrW(h(hwnd), GWL_EXSTYLE, wanted);
            }
        }
    }

    unsafe extern "system" fn collect(m: HMONITOR, _: HDC, _: *mut RECT, out: LPARAM) -> BOOL {
        // SAFETY: `out` é o `&mut Vec<Monitor>` de `monitors`, vivo durante a enumeração.
        let out = unsafe { &mut *(out.0 as *mut Vec<Monitor>) };
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: monitor recebido da enumeração; ponteiros válidos.
        if unsafe { GetMonitorInfoW(m, &mut info) }.as_bool() {
            let (mut dx, mut dy) = (96u32, 96u32);
            // SAFETY: idem.
            let _ = unsafe { GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) };
            out.push(Monitor {
                bounds: rect(info.rcMonitor),
                work: rect(info.rcWork),
                scale: f64::from(dx.max(1)) / 96.0,
                primary: info.dwFlags & 1 != 0, // MONITORINFOF_PRIMARY
            });
        }
        true.into()
    }

    pub fn monitors() -> Vec<Monitor> {
        let mut out: Vec<Monitor> = Vec::new();
        // SAFETY: a função só usa o ponteiro durante esta chamada.
        let _ = unsafe {
            EnumDisplayMonitors(
                None,
                None,
                Some(collect),
                LPARAM(&mut out as *mut Vec<Monitor> as isize),
            )
        };
        out
    }

    /// Um único `SetWindowPos` (posição e tamanho), sem ativar; nada se já está lá.
    pub fn place(hwnd: isize, to: Rect) {
        if window_rect(hwnd) == Some(to) {
            return;
        }
        // SAFETY: HWND da própria janela.
        if let Err(e) = unsafe {
            SetWindowPos(
                h(hwnd),
                Some(HWND_TOPMOST),
                to.x,
                to.y,
                to.w,
                to.h,
                SWP_NOACTIVATE,
            )
        } {
            log::warn!("ilha: não foi possível posicionar a janela: {e}");
        }
    }

    pub fn set_region(hwnd: isize, r: Rect) -> bool {
        // SAFETY: a região passa a ser do sistema se `SetWindowRgn` aceitar; senão é apagada aqui.
        unsafe {
            let region = CreateRectRgn(r.x, r.y, r.x + r.w, r.y + r.h);
            if region.is_invalid() {
                return false;
            }
            if SetWindowRgn(h(hwnd), Some(region), true) == 0 {
                let _ = DeleteObject(region.into());
                log::warn!("ilha: não foi possível recortar a janela");
                return false;
            }
        }
        true
    }

    pub fn is_visible(hwnd: isize) -> bool {
        // SAFETY: só consulta.
        unsafe { IsWindowVisible(h(hwnd)) }.as_bool()
    }

    /// Janela de ferramenta: a ilha fica sempre visível e não pode aparecer no Alt+Tab nem na barra de
    /// tarefas (o `skipTaskbar` do tao vale só para a criação). Chamado com a janela ainda escondida.
    fn tool_window(hwnd: HWND) {
        // SAFETY: só o estilo estendido da própria janela.
        unsafe {
            let now = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let wanted = (now | WS_EX_TOOLWINDOW.0 as isize) & !(WS_EX_APPWINDOW.0 as isize);
            if now != wanted {
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, wanted);
            }
        }
    }

    pub fn set_visible(hwnd: isize, show: bool) {
        if is_visible(hwnd) == show {
            return;
        }
        // SAFETY: HWND da própria janela.
        unsafe {
            if show {
                tool_window(h(hwnd));
                let _ = ShowWindow(h(hwnd), SW_SHOWNOACTIVATE);
                let _ = SetWindowPos(
                    h(hwnd),
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            } else {
                let _ = ShowWindow(h(hwnd), SW_HIDE);
            }
        }
    }

    pub fn take_focus(hwnd: isize) -> bool {
        // SAFETY: chamadas sem ponteiros além do vetor de `SendInput`, válido durante a chamada.
        unsafe {
            if GetForegroundWindow() == h(hwnd) || SetForegroundWindow(h(hwnd)).as_bool() {
                return true;
            }
            // O Windows recusa o foco a quem não recebeu a última entrada: um toque em Alt libera
            // (o mesmo recurso que o tao usa no `set_focus`).
            let key = |flags: KEYBD_EVENT_FLAGS| INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_LMENU,
                        wScan: 0,
                        dwFlags: flags,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            };
            SendInput(
                &[
                    key(KEYEVENTF_EXTENDEDKEY),
                    key(KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP),
                ],
                std::mem::size_of::<INPUT>() as i32,
            );
            SetForegroundWindow(h(hwnd)).as_bool() || GetForegroundWindow() == h(hwnd)
        }
    }

    pub fn release_focus(hwnd: isize, previous: isize) {
        // SAFETY: `previous` é só um identificador, validado antes do uso.
        unsafe {
            if GetForegroundWindow() != h(hwnd) {
                return;
            }
            let p = h(previous);
            if previous != 0
                && previous != hwnd
                && IsWindow(Some(p)).as_bool()
                && IsWindowVisible(p).as_bool()
                && SetForegroundWindow(p).as_bool()
            {
                return;
            }
            // Sem para onde voltar: esconder faz o Windows ativar outra janela (quem chamou a mostra
            // de novo, sem ativar).
            let _ = ShowWindow(h(hwnd), SW_HIDE);
        }
    }

    type Handler = Box<dyn FnMut(Notice) -> bool>;

    /// Janela oculta da vigia, para `poke` (0 = ainda não existe).
    static WATCHER: AtomicIsize = AtomicIsize::new(0);

    thread_local! {
        static HANDLER: RefCell<Option<Handler>> = const { RefCell::new(None) };
        /// Gancho de movimento, preso à thread da janela da frente.
        static MOVES: Cell<Option<(isize, u32)>> = const { Cell::new(None) };
        /// Há um aviso de movimento esperando o temporizador.
        static MOVED_ARMED: Cell<bool> = const { Cell::new(false) };
    }

    const MOVED_TIMER: usize = 1;
    /// Os movimentos chegam em rajada: viram um aviso só a cada tanto.
    const MOVED_EVERY_MS: u32 = 100;

    /// Agrupa os avisos de movimento num temporizador de disparo único (nada periódico).
    fn moved() {
        if MOVED_ARMED.get() {
            return;
        }
        let w = WATCHER.load(Ordering::Relaxed);
        // SAFETY: temporizador da janela da vigia, desta thread.
        if w != 0 && unsafe { SetTimer(Some(h(w)), MOVED_TIMER, MOVED_EVERY_MS, None) } != 0 {
            MOVED_ARMED.set(true);
        } else {
            deliver(Notice::Moved);
        }
    }

    fn deliver(notice: Notice) {
        let follow = HANDLER.with(|h| {
            h.try_borrow_mut()
                .ok()
                .and_then(|mut h| h.as_mut().map(|f| f(notice)))
        });
        if let Some(follow) = follow
            && notice != Notice::Moved
        {
            follow_moves(follow);
        }
    }

    fn hook(event: u32, process: u32, thread: u32) -> HWINEVENTHOOK {
        // SAFETY: gancho fora de contexto; o callback é uma função estática e roda nesta thread.
        unsafe {
            SetWinEventHook(
                event,
                event,
                None,
                Some(on_event),
                process,
                thread,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            )
        }
    }

    /// `EVENT_OBJECT_LOCATIONCHANGE` de todo o sistema seria uma enxurrada (cursor, cursor de texto…):
    /// o gancho vale só para a thread da janela da frente, e é refeito quando ela muda.
    fn follow_moves(wanted: bool) {
        let (mut process, mut thread) = (0u32, 0u32);
        if wanted {
            // SAFETY: só consultas.
            thread = unsafe { GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut process)) };
        }
        // SAFETY: consulta sem ponteiros.
        if process == unsafe { GetCurrentProcessId() } {
            thread = 0;
        }
        MOVES.with(|m| {
            if m.get().is_some_and(|(_, t)| t == thread) {
                return;
            }
            if let Some((old, _)) = m.take() {
                // SAFETY: gancho criado por esta thread.
                let _ = unsafe { UnhookWinEvent(HWINEVENTHOOK(old as *mut core::ffi::c_void)) };
            }
            if thread != 0 {
                let new = hook(EVENT_OBJECT_LOCATIONCHANGE, process, thread);
                if !new.is_invalid() {
                    m.set(Some((new.0 as isize, thread)));
                }
            }
        });
    }

    unsafe extern "system" fn on_event(
        _: HWINEVENTHOOK,
        event: u32,
        hwnd: HWND,
        object: i32,
        child: i32,
        _: u32,
        _: u32,
    ) {
        if event == EVENT_SYSTEM_FOREGROUND {
            deliver(Notice::Foreground);
        } else if object == OBJID_WINDOW.0
            && child == 0
            // SAFETY: consulta sem ponteiros.
            && hwnd == unsafe { GetForegroundWindow() }
        {
            moved();
        }
    }

    unsafe extern "system" fn watcher_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_DISPLAYCHANGE | WM_DPICHANGED => deliver(Notice::Screen),
            WM_TIMER if wparam.0 == MOVED_TIMER => {
                // SAFETY: temporizador criado nesta janela.
                let _ = unsafe { KillTimer(Some(hwnd), MOVED_TIMER) };
                MOVED_ARMED.set(false);
                deliver(Notice::Moved);
            }
            WM_SETTINGCHANGE if wparam.0 == SPI_SETWORKAREA.0 as usize => deliver(Notice::Screen),
            WM_APP => deliver(Notice::Settings),
            _ => {}
        }
        // SAFETY: repassa a mensagem recebida.
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    /// Pede à vigia que releia a aparência.
    pub fn poke() {
        let w = WATCHER.load(Ordering::Relaxed);
        if w != 0 {
            // SAFETY: mensagem sem ponteiros para a janela da vigia.
            let _ = unsafe { PostMessageW(Some(h(w)), WM_APP, WPARAM(0), LPARAM(0)) };
        }
    }

    /// Laço de mensagens da vigia (não volta): ganchos de eventos e uma janela oculta de topo, que é
    /// quem recebe os avisos de tela (uma janela só de mensagens não os recebe).
    pub fn watch(handler: Box<dyn FnMut(Notice) -> bool>) {
        HANDLER.with(|h| *h.borrow_mut() = Some(handler));
        // SAFETY: classe e janela próprias desta thread; strings estáticas; `msg` válido no laço.
        unsafe {
            let class = w!("SparkIslandWatcher");
            let instance = GetModuleHandleW(None).unwrap_or_default();
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(watcher_proc),
                hInstance: instance.into(),
                lpszClassName: class,
                ..Default::default()
            });
            match CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                class,
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance.into()),
                None,
            ) {
                Ok(w) => WATCHER.store(w.0 as isize, Ordering::Relaxed),
                Err(e) => log::warn!("ilha: sem avisos de mudança de tela: {e}"),
            }
            if hook(EVENT_SYSTEM_FOREGROUND, 0, 0).is_invalid() {
                log::warn!("ilha: sem aviso de troca de janela (tela cheia não será detectada)");
            }
            deliver(Notice::Foreground);
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                DispatchMessageW(&msg);
            }
        }
    }

    pub fn foreground() -> Option<Foreground> {
        // SAFETY: consultas sobre a janela em primeiro plano; buffers válidos durante as chamadas.
        unsafe {
            let w = GetForegroundWindow();
            if w.is_invalid() || !IsWindowVisible(w).as_bool() {
                return None;
            }
            let mut class = [0u16; 128];
            let len = GetClassNameW(w, &mut class).max(0) as usize;
            let mut pid = 0u32;
            GetWindowThreadProcessId(w, Some(&mut pid));
            let style = GetWindowLongW(w, GWL_STYLE) as u32;
            Some(Foreground {
                hwnd: w.0 as isize,
                rect: rect_of(w)?,
                class: String::from_utf16_lossy(&class[..len.min(class.len())]),
                maximized_captioned: IsZoomed(w).as_bool() && style & WS_CAPTION.0 == WS_CAPTION.0,
                own: pid == GetCurrentProcessId(),
            })
        }
    }

    /// Segue o mouse até o botão principal soltar, `stop` ou `limit`, avisando quanto andou desde o
    /// começo. Devolve o último valor (`None` = não andou).
    pub fn drag(
        limit: Duration,
        stop: &AtomicBool,
        mut moved: impl FnMut((i32, i32)),
    ) -> Option<(i32, i32)> {
        // SAFETY: só consultas de mouse, com ponteiros válidos.
        unsafe {
            let button = if GetSystemMetrics(SM_SWAPBUTTON) != 0 {
                VK_RBUTTON
            } else {
                VK_LBUTTON
            };
            let mut from = POINT::default();
            GetCursorPos(&mut from).ok()?;
            let mut last = None;
            let began = Instant::now();
            while !stop.load(Ordering::Relaxed)
                && GetAsyncKeyState(i32::from(button.0)) < 0
                && began.elapsed() < limit
            {
                let mut now = POINT::default();
                if GetCursorPos(&mut now).is_ok() {
                    let delta = (now.x - from.x, now.y - from.y);
                    if delta != last.unwrap_or((0, 0)) {
                        last = Some(delta);
                        moved(delta);
                    }
                }
                std::thread::sleep(Duration::from_millis(8));
            }
            last
        }
    }
}

#[cfg(not(windows))]
mod sys {
    use super::{Foreground, Monitor, Notice, Rect};
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    pub fn poke() {}
    pub fn watch(_: Box<dyn FnMut(Notice) -> bool>) {}
    pub fn remove_frame(_: isize) -> bool {
        true
    }

    pub fn monitors() -> Vec<Monitor> {
        Vec::new()
    }
    pub fn place(_: isize, _: Rect) {}
    pub fn set_region(_: isize, _: Rect) -> bool {
        true
    }
    pub fn is_visible(_: isize) -> bool {
        false
    }
    pub fn set_visible(_: isize, _: bool) {}
    pub fn take_focus(_: isize) -> bool {
        true
    }
    pub fn window_rect(_: isize) -> Option<Rect> {
        None
    }
    pub fn is_foreground(_: isize) -> bool {
        false
    }
    pub fn set_no_activate(_: isize, _: bool) {}
    pub fn release_focus(_: isize, _: isize) {}
    pub fn foreground() -> Option<Foreground> {
        None
    }
    pub fn drag(_: Duration, _: &AtomicBool, _: impl FnMut((i32, i32))) -> Option<(i32, i32)> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor(x: i32, y: i32, w: i32, h: i32, scale: f64, primary: bool) -> Monitor {
        Monitor {
            bounds: Rect { x, y, w, h },
            work: Rect {
                x,
                y,
                w,
                h: h - physical(48.0, scale),
            },
            scale,
            primary,
        }
    }

    fn full_hd(scale: f64) -> Monitor {
        monitor(0, 0, 1920, 1080, scale, true)
    }

    /// A ilha em coordenadas de tela.
    fn on_screen(p: Plan) -> Rect {
        Rect {
            x: p.window.x + p.region.x,
            y: p.window.y + p.region.y,
            ..p.region
        }
    }

    fn layout(x: OriginX, y: OriginY) -> Layout {
        Layout {
            origin_x: x,
            origin_y: y,
        }
    }

    #[test]
    fn capsule_sits_at_the_top_center_at_every_scale() {
        for scale in [1.0, 1.25, 1.5] {
            let m = full_hd(scale);
            let p = plan(
                &m,
                RestMode::Capsule,
                None,
                DEFAULT_REST_BOX,
                TOP_CENTER,
                Some((200.0, 40.0)),
            );
            assert_eq!(p.window.w, physical(WINDOW_W, scale));
            assert_eq!(p.window.y, 0);
            assert_eq!(p.window.x, (1920 - p.window.w) / 2);
            let island = on_screen(p);
            assert_eq!(island.y, 0);
            assert!(island.w >= physical(200.0, scale) && island.w <= physical(200.0, scale) + 2);
            assert_eq!(island.h, (40.0 * scale).ceil() as i32);
            assert!((island.x + island.w / 2 - 960).abs() <= 1, "{island:?}");
        }
    }

    #[test]
    fn window_size_is_fixed_across_shapes() {
        let m = full_hd(1.25);
        let at = |size| {
            plan(
                &m,
                RestMode::Capsule,
                None,
                DEFAULT_REST_BOX,
                TOP_CENTER,
                size,
            )
        };
        let small = at(Some((120.0, 32.0)));
        let big = at(Some((640.0, 480.0)));
        let provisional = at(None);
        assert_eq!(small.window, big.window, "só o recorte muda");
        assert_eq!(small.window, provisional.window);
        assert_eq!(provisional.region.w, provisional.window.w);
        assert_eq!(provisional.region.h, provisional.window.h);
    }

    #[test]
    fn region_never_leaves_the_window() {
        let win = (760, 680);
        for l in [
            TOP_CENTER,
            layout(OriginX::Left, OriginY::Bottom),
            layout(OriginX::Right, OriginY::Top),
        ] {
            let r = island_rect(win, l, Some((5000.0, 5000.0)), 1.5);
            assert_eq!(
                r,
                Rect {
                    x: 0,
                    y: 0,
                    w: 760,
                    h: 680
                }
            );
            let empty = island_rect(win, l, Some((0.0, -3.0)), 1.0);
            assert!(empty.w <= 1 && empty.h == 0, "{empty:?}");
        }
    }

    #[test]
    fn small_screen_shrinks_the_window_to_the_work_area() {
        // 1366x768 a 150%: a área útil não comporta a janela máxima.
        let m = monitor(0, 0, 1366, 768, 1.5, true);
        let p = plan(
            &m,
            RestMode::Capsule,
            None,
            DEFAULT_REST_BOX,
            TOP_CENTER,
            None,
        );
        assert_eq!(
            (p.window.w, p.window.h),
            (physical(WINDOW_W, 1.5), m.work.h)
        );
        assert!(m.work.covers(p.window));
    }

    #[test]
    fn origin_follows_the_mascot_quadrant() {
        let work = full_hd(1.0).work;
        let at = |x, y| origin_for(RestMode::Mascot, Point { x, y }, work);
        assert_eq!(at(100, 100), layout(OriginX::Left, OriginY::Top));
        assert_eq!(at(1800, 100), layout(OriginX::Right, OriginY::Top));
        assert_eq!(at(100, 900), layout(OriginX::Left, OriginY::Bottom));
        assert_eq!(at(1800, 900), layout(OriginX::Right, OriginY::Bottom));
        assert_eq!(
            at(960, 100),
            TOP_CENTER,
            "no meio: cresce para os dois lados"
        );
        assert_eq!(at(958, 100), layout(OriginX::Left, OriginY::Top));
        assert_eq!(at(962, 900), layout(OriginX::Right, OriginY::Bottom));
        for mode in [RestMode::Capsule, RestMode::Line, RestMode::Hidden] {
            assert_eq!(origin_for(mode, Point { x: 100, y: 900 }, work), TOP_CENTER);
        }
    }

    #[test]
    fn mascot_grows_from_its_corner_toward_the_middle() {
        let m = full_hd(1.0);
        let bx = (96.0, 96.0);
        for (c, l) in [
            (
                Point { x: 200, y: 200 },
                layout(OriginX::Left, OriginY::Top),
            ),
            (
                Point { x: 1700, y: 200 },
                layout(OriginX::Right, OriginY::Top),
            ),
            (
                Point { x: 200, y: 850 },
                layout(OriginX::Left, OriginY::Bottom),
            ),
            (
                Point { x: 1700, y: 850 },
                layout(OriginX::Right, OriginY::Bottom),
            ),
        ] {
            let rest = on_screen(plan(&m, RestMode::Mascot, Some(c), bx, l, Some(bx)));
            assert_eq!(
                rest,
                Rect {
                    x: c.x - 48,
                    y: c.y - 48,
                    w: 96,
                    h: 96
                },
                "{l:?}"
            );
            let card = on_screen(plan(
                &m,
                RestMode::Mascot,
                Some(c),
                bx,
                l,
                Some((400.0, 300.0)),
            ));
            assert!(card.covers(rest), "cresce a partir do mascote: {l:?}");
            assert!(m.work.covers(card));
        }
    }

    #[test]
    fn panel_that_does_not_fit_is_pushed_back_on_screen() {
        let m = full_hd(1.0);
        // Logo acima do meio: cresce para baixo, mas 680 px não cabem.
        let c = Point { x: 900, y: 500 };
        let l = origin_for(RestMode::Mascot, c, m.work);
        let p = plan(
            &m,
            RestMode::Mascot,
            Some(c),
            (96.0, 96.0),
            l,
            Some((600.0, 680.0)),
        );
        assert!(m.work.covers(on_screen(p)), "{p:?}");
    }

    #[test]
    fn saved_position_outside_the_screen_comes_back() {
        let monitors = [full_hd(1.0)];
        let saved = Some(Point { x: 5000, y: -900 });
        let m = pick_monitor(&monitors, RestMode::Mascot, saved).unwrap();
        let c = mascot_center(&m, saved, (96.0, 96.0));
        assert_eq!(c, Point { x: 1872, y: 48 });
        let l = origin_for(RestMode::Mascot, c, m.work);
        let p = plan(
            &m,
            RestMode::Mascot,
            saved,
            (96.0, 96.0),
            l,
            Some((96.0, 96.0)),
        );
        assert!(m.work.covers(on_screen(p)));
    }

    #[test]
    fn mascot_monitor_is_the_one_holding_it_or_the_nearest() {
        let primary = full_hd(1.0);
        let left = monitor(-2560, 0, 2560, 1440, 1.5, false);
        let all = [primary, left];
        let pick = |p| pick_monitor(&all, RestMode::Mascot, p).unwrap();
        assert_eq!(pick(Some(Point { x: -100, y: 100 })), left);
        assert_eq!(pick(Some(Point { x: 100, y: 100 })), primary);
        assert_eq!(pick(Some(Point { x: -9000, y: 100 })), left);
        assert_eq!(pick(None), primary);
        // Fora do modo mascote, sempre o principal.
        assert_eq!(
            pick_monitor(&all, RestMode::Capsule, Some(Point { x: -100, y: 100 })),
            Some(primary)
        );
        // Monitor desplugado: a posição salva volta para o que sobrou.
        let gone = mascot_center(&primary, Some(Point { x: -1000, y: 500 }), (96.0, 96.0));
        assert_eq!(gone, Point { x: 48, y: 500 });
    }

    #[test]
    fn mascot_without_a_saved_position_starts_at_the_top_center() {
        for scale in [1.0, 1.5] {
            // Barra de tarefas no topo: o topo é o da área útil, não o do monitor.
            let mut m = monitor(1920, -200, 2560, 1440, scale, true);
            m.work.y += 48;
            m.work.h = 1440 - 48;
            let bx = (60.0, 60.0);
            let c = mascot_center(&m, None, bx);
            let l = origin_for(RestMode::Mascot, c, m.work);
            assert_eq!(l, TOP_CENTER);
            let rest = on_screen(plan(&m, RestMode::Mascot, None, bx, l, Some(bx)));
            assert_eq!(rest.y, m.work.y, "{scale}");
            assert_eq!(rest.x + rest.w / 2, m.work.x + m.work.w / 2, "{scale}");
            let panel = on_screen(plan(
                &m,
                RestMode::Mascot,
                None,
                bx,
                l,
                Some((472.0, 600.0)),
            ));
            assert_eq!(panel.y, rest.y);
            assert_eq!(panel.x + panel.w / 2, rest.x + rest.w / 2);
        }
    }

    #[test]
    fn dropped_window_gives_back_the_mascot_center() {
        let m = full_hd(1.25);
        let bx = (96.0, 96.0);
        let c = Point { x: 1500, y: 800 };
        for l in [
            layout(OriginX::Left, OriginY::Top),
            layout(OriginX::Right, OriginY::Bottom),
        ] {
            let p = plan(&m, RestMode::Mascot, Some(c), bx, l, Some(bx));
            assert_eq!(center_from_window(p.window, l, rest_box_px(&m, bx)), c);
        }
    }

    #[test]
    fn appearance_is_validated() {
        let with = |o| {
            Appearance {
                mascot_opacity: o,
                ..Appearance::default()
            }
            .validated()
            .mascot_opacity
        };
        assert_eq!(with(0.0), OPACITY_MIN);
        assert_eq!(with(7.0), OPACITY_MAX);
        assert_eq!(with(0.7), 0.7);
        assert_eq!(with(f64::NAN), OPACITY_DEFAULT);
        assert!(serde_json::from_str::<Shape>(r#""panel""#).is_ok());
        assert!(serde_json::from_str::<Shape>(r#""grande""#).is_err());
    }

    #[test]
    fn contract_names_are_lowercase() {
        assert_eq!(
            serde_json::to_value(Appearance::default()).unwrap(),
            serde_json::json!({
                "theme": "system",
                "rest_mode": "capsule",
                "mascot_opacity": 0.45,
                "hide_in_fullscreen": true
            })
        );
        assert_eq!(
            serde_json::to_value(TOP_CENTER).unwrap(),
            serde_json::json!({"origin_x": "center", "origin_y": "top"})
        );
        assert_eq!(serde_json::to_value(Reason::Voice).unwrap(), "voice");
    }

    #[test]
    fn visible_is_not_engaged() {
        assert!(!engaged(false, false), "cápsula em repouso não está em uso");
        assert!(engaged(true, false));
        assert!(engaged(false, true));
    }

    #[test]
    fn tap_rules() {
        assert_eq!(tap_action(true, true, true), Tap::CancelVoice);
        assert_eq!(tap_action(true, false, false), Tap::CancelVoice);
        assert_eq!(tap_action(false, true, false), Tap::Collapse);
        assert_eq!(tap_action(false, false, true), Tap::Collapse);
        assert_eq!(tap_action(false, false, false), Tap::OpenPanel);
    }

    #[test]
    fn blur_never_collapses_a_pending_confirmation() {
        for shape in [Shape::Panel, Shape::Confirm, Shape::Peek, Shape::Rest] {
            assert!(!blur_collapses(true, true, shape, false));
        }
        assert!(blur_collapses(true, false, Shape::Panel, false));
        // A espiada devolve o foco ao entrar: o aviso dessa devolução não a fecha.
        assert!(!blur_collapses(false, false, Shape::Peek, false));
        // Devolver o foco ao encolher para `active` não recolhe a voz.
        assert!(!blur_collapses(false, false, Shape::Active, false));
        assert!(!blur_collapses(false, false, Shape::Rest, false));
    }

    #[test]
    fn a_late_blur_does_not_close_a_panel_that_is_in_front_again() {
        assert!(!blur_collapses(true, false, Shape::Panel, true));
        assert!(!blur_collapses(false, false, Shape::Peek, true));
    }

    #[test]
    fn pending_confirmation_is_never_hidden_or_shrunk() {
        let hidden = Appearance {
            rest_mode: RestMode::Hidden,
            ..Appearance::default()
        };
        assert!(should_show(false, true, Shape::Rest, hidden, true));
        for shape in [Shape::Rest, Shape::Active, Shape::Peek, Shape::Panel] {
            assert!(!layout_allowed(shape, ID, None));
            assert!(!layout_allowed(shape, ID, ID));
            assert!(layout_allowed(shape, None, None));
        }
        assert!(layout_allowed(Shape::Confirm, ID, ID));
    }

    #[test]
    fn a_confirm_layout_only_applies_to_the_pending_request() {
        assert!(!layout_allowed(Shape::Confirm, ID, Some(6)), "do anterior");
        assert!(!layout_allowed(Shape::Confirm, ID, None));
        assert!(!layout_allowed(Shape::Confirm, None, ID), "já resolvido");
        assert!(
            layout_allowed(Shape::Confirm, None, None),
            "linha de resultado"
        );

        let mut s = state(RestMode::Capsule, None);
        lay(&mut s, Shape::Confirm, 472.0, 300.0, ID);
        provisional_confirm(&mut s, 8);
        // O layout do resultado do pedido 7 chega com o 8 já pendente.
        let (_, reply) = apply_layout(&mut s, Shape::Confirm, 472.0, 128.0, Some(8), ID);
        assert!(!reply.applied);
        assert_eq!(s.size, None, "o cartão 8 segue com a janela inteira");
        let (_, reply) = apply_layout(&mut s, Shape::Confirm, 472.0, 300.0, Some(8), Some(8));
        assert!(reply.applied);
        assert_eq!(s.size, Some((472.0, 300.0)));
    }

    #[test]
    fn the_reply_carries_the_largest_area_that_fits_the_monitor() {
        assert_eq!(max_area(&full_hd(1.0)), (WINDOW_W, WINDOW_H));
        // 1366x768 a 150%: área útil de 1366x696 px = 910x464 lógicos.
        let small = monitor(0, 0, 1366, 768, 1.5, true);
        assert_eq!(max_area(&small), (WINDOW_W, 464.0));
        let narrow = monitor(0, 0, 700, 1000, 1.75, true);
        assert_eq!(max_area(&narrow), (400.0, WINDOW_H));

        let mut s = state(RestMode::Capsule, None);
        s.monitors = vec![small];
        assert!(needs_relayout(&s), "a área máxima mudou");
        let (_, reply) = apply_layout(&mut s, Shape::Rest, 60.0, 60.0, None, None);
        assert_eq!((reply.max_width, reply.max_height), (WINDOW_W, 464.0));
        assert!(!needs_relayout(&s));
    }

    #[test]
    fn the_reply_serializes_flat() {
        let reply = LayoutReply {
            layout: TOP_CENTER,
            applied: true,
            max_width: 480.0,
            max_height: 464.0,
        };
        assert_eq!(
            serde_json::to_value(reply).unwrap(),
            serde_json::json!({
                "origin_x": "center", "origin_y": "top",
                "applied": true, "max_width": 480.0, "max_height": 464.0
            })
        );
    }

    #[test]
    fn every_passive_shape_returns_the_focus() {
        for shape in [Shape::Rest, Shape::Active, Shape::Peek] {
            assert!(releases_focus(shape, false), "{shape:?}");
            assert!(!releases_focus(shape, true));
        }
        assert!(!releases_focus(Shape::Panel, false));
        assert!(!releases_focus(Shape::Confirm, false));
        let mut s = state(RestMode::Capsule, None);
        assert!(apply_layout(&mut s, Shape::Peek, 372.0, 120.0, None, None).0);
        assert!(!apply_layout(&mut s, Shape::Panel, 440.0, 400.0, None, None).0);
    }

    #[test]
    fn a_confirmation_ending_in_the_background_closes_the_panel() {
        assert!(collapses_after_confirm(true, false, false));
        assert!(
            !collapses_after_confirm(true, false, true),
            "o usuário está aqui"
        );
        assert!(
            !collapses_after_confirm(true, true, false),
            "outro pedido na tela"
        );
        assert!(!collapses_after_confirm(false, false, false), "nada aberto");
    }

    const ID: Option<u64> = Some(7);

    /// Estado com a interface já carregada, numa tela 1920x1080.
    fn state(mode: RestMode, mascot: Option<Point>) -> Inner {
        let look = Appearance {
            rest_mode: mode,
            ..Appearance::default()
        };
        let mut s = Inner::new(1, look, mascot);
        s.monitors = vec![full_hd(1.0)];
        lay(&mut s, Shape::Rest, 60.0, 60.0, None);
        s
    }

    /// `island_layout` de uma interface em dia: um `confirm` leva o id pendente.
    fn lay(s: &mut Inner, shape: Shape, width: f64, height: f64, pending: Option<u64>) {
        let id = pending.filter(|_| shape == Shape::Confirm);
        apply_layout(s, shape, width, height, pending, id);
    }

    fn region_on_screen(f: &Frame) -> Rect {
        on_screen(f.plan)
    }

    #[test]
    fn a_late_panel_layout_does_not_cut_the_pending_card() {
        let mut s = state(RestMode::Capsule, None);
        provisional_confirm(&mut s, 7);
        lay(&mut s, Shape::Confirm, 472.0, 300.0, ID);
        let card = frame(&mut s, true).unwrap().plan.region;
        for shape in [Shape::Panel, Shape::Peek, Shape::Rest, Shape::Active] {
            lay(&mut s, shape, 380.0, 200.0, ID);
            assert_eq!(frame(&mut s, true).unwrap().plan.region, card, "{shape:?}");
            assert_eq!(s.shape, Shape::Confirm);
        }
    }

    #[test]
    fn the_confirm_clip_is_never_smaller_than_the_card() {
        let mut s = state(RestMode::Capsule, None);
        lay(&mut s, Shape::Confirm, 120.0, 40.0, ID);
        let r = frame(&mut s, true).unwrap().plan.region;
        assert_eq!((r.w, r.h), (CONFIRM_MIN.0 as i32, CONFIRM_MIN.1 as i32));
        lay(&mut s, Shape::Confirm, f64::NAN, f64::INFINITY, ID);
        let r = frame(&mut s, true).unwrap().plan.region;
        assert_eq!((r.w, r.h), (CONFIRM_MIN.0 as i32, CONFIRM_MIN.1 as i32));
        // Sem pendência (a linha com o resultado) vale o pedido.
        lay(&mut s, Shape::Confirm, 120.0, 40.0, None);
        let r = frame(&mut s, false).unwrap().plan.region;
        assert_eq!((r.w, r.h), (120, 40));
    }

    #[test]
    fn a_new_request_starts_with_the_whole_window_unless_already_measured() {
        let mut s = state(RestMode::Capsule, None);
        lay(&mut s, Shape::Confirm, 472.0, 300.0, ID);
        provisional_confirm(&mut s, 7);
        assert_eq!(s.size, Some((472.0, 300.0)), "a interface chegou antes");
        provisional_confirm(&mut s, 8);
        assert_eq!(s.size, None, "o recorte do cartão anterior não vale");
    }

    #[test]
    fn opening_the_panel_keeps_the_pending_card() {
        let mut s = state(RestMode::Capsule, None);
        lay(&mut s, Shape::Confirm, 472.0, 300.0, ID);
        provisional(&mut s, Reason::Text, true);
        assert_eq!(s.shape, Shape::Confirm);
        assert!(s.panel_open);
    }

    #[test]
    fn a_confirmation_ends_the_drag_and_brings_the_card_on_screen() {
        let mut s = state(RestMode::Mascot, Some(Point { x: 200, y: 200 }));
        let window = frame(&mut s, false).unwrap().plan.window;
        let stop = start_drag(&mut s, false, Some(window)).expect("começou");
        // Arrastado para fora da tela.
        s.drag.as_mut().unwrap().to = Point { x: -500, y: 2000 };
        assert!(
            !full_hd(1.0)
                .work
                .covers(region_on_screen(&frame(&mut s, false).unwrap()))
        );

        provisional_confirm(&mut s, 7);
        let f = frame(&mut s, true).unwrap();
        assert!(stop.load(Ordering::Relaxed), "o laço do mouse para");
        assert!(
            full_hd(1.0).work.covers(region_on_screen(&f)),
            "{:?}",
            f.plan
        );
        assert!(f.show);
        assert!(
            start_drag(&mut s, true, Some(window)).is_none(),
            "sem arrasto novo"
        );
        // O mouse solto depois não leva a janela junto.
        let (c, _) = finish_drag(&mut s, Some((-3000, 3000))).expect("grava onde parou");
        assert!(
            full_hd(1.0).work.covers(Rect {
                x: c.x,
                y: c.y,
                w: 1,
                h: 1
            }),
            "{c:?}"
        );
        assert_eq!(s.mascot, Some(c));
        assert!(s.drag.is_none());
    }

    #[test]
    fn a_click_without_movement_saves_nothing() {
        let mut s = state(RestMode::Mascot, Some(Point { x: 200, y: 200 }));
        let window = frame(&mut s, false).unwrap().plan.window;
        start_drag(&mut s, false, Some(window)).unwrap();
        assert!(
            start_drag(&mut s, false, Some(window)).is_none(),
            "um por vez"
        );
        assert_eq!(finish_drag(&mut s, None), None);
        assert_eq!(s.mascot, Some(Point { x: 200, y: 200 }));
        assert!(start_drag(&mut state(RestMode::Capsule, None), false, None).is_none());
    }

    #[test]
    fn dragging_across_scales_saves_where_the_mouse_left_it_with_every_origin() {
        let monitors = vec![
            monitor(0, 0, 1920, 1080, 1.0, true),
            monitor(1920, 0, 2560, 1440, 1.5, false),
        ];
        for start in [(200, 200), (1800, 200), (200, 900), (1800, 900), (960, 40)] {
            let start = Point {
                x: start.0,
                y: start.1,
            };
            let mut s = state(RestMode::Mascot, Some(start));
            s.monitors = monitors.clone();
            lay(&mut s, Shape::Rest, 60.0, 60.0, None);
            let window = frame(&mut s, false).unwrap().plan.window;
            start_drag(&mut s, false, Some(window)).unwrap();
            let delta = (3000 - start.x, 700 - start.y);
            s.drag.as_mut().unwrap().to = offset(start, delta);
            let f = frame(&mut s, false).unwrap();
            // Na outra escala, a janela já tem o tamanho de lá e o mascote segue sob o mouse.
            assert_eq!(f.plan.window.w, physical(WINDOW_W, 1.5), "{:?}", s.layout);
            let bx = rest_box_px(&monitors[1], s.rest_box);
            assert_eq!(
                center_from_window(f.plan.window, s.layout, bx),
                Point { x: 3000, y: 700 },
                "{:?}",
                s.layout
            );
            let (c, _) = finish_drag(&mut s, Some(delta)).unwrap();
            assert_eq!(c, Point { x: 3000, y: 700 }, "{:?}", s.layout);
        }
    }

    #[test]
    fn passive_shapes_do_not_take_activation() {
        for shape in [Shape::Rest, Shape::Active, Shape::Peek] {
            assert!(passive(shape, false, false), "{shape:?}");
            assert!(!passive(shape, true, false), "painel abrindo");
            assert!(!passive(shape, false, true), "confirmação");
        }
        assert!(!passive(Shape::Panel, false, false));
        assert!(!passive(Shape::Confirm, false, false));
    }

    #[test]
    fn extreme_saved_positions_do_not_overflow() {
        let left = monitor(0, 0, 1920, 1080, 1.0, true);
        let right = monitor(1920, 0, 1920, 1080, 1.0, false);
        let both = [left, right];
        let at = |x, y| pick_monitor(&both, RestMode::Mascot, Some(Point { x, y })).unwrap();
        assert_eq!(at(i32::MIN, i32::MIN), left);
        assert_eq!(at(i32::MAX, i32::MAX), right);
        let mut s = state(
            RestMode::Mascot,
            Some(Point {
                x: i32::MIN,
                y: i32::MAX,
            }),
        );
        assert!(
            full_hd(1.0)
                .work
                .covers(region_on_screen(&frame(&mut s, false).unwrap()))
        );
    }

    #[test]
    fn fullscreen_is_recomputed_when_the_island_changes_monitor() {
        let a = Rect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1080,
        };
        let b = Rect { x: 1920, ..a };
        let own = Foreground {
            hwnd: 1,
            rect: a,
            class: "Tauri Window".into(),
            maximized_captioned: false,
            own: true,
        };
        assert!(
            next_fullscreen(true, a, a, Some(&own)),
            "foco na ilha: mantém"
        );
        assert!(!next_fullscreen(true, a, b, Some(&own)), "outro monitor");
        let game = Foreground {
            own: false,
            rect: b,
            ..own
        };
        assert!(next_fullscreen(false, a, b, Some(&game)));
        assert!(!next_fullscreen(true, a, a, Some(&game)));
        assert!(!next_fullscreen(true, a, a, None));
    }

    #[test]
    fn rest_visibility_follows_mode_and_fullscreen() {
        let look = Appearance::default();
        assert!(!should_show(false, false, Shape::Rest, look, false));
        assert!(should_show(true, false, Shape::Rest, look, false));
        assert!(!should_show(true, false, Shape::Rest, look, true));
        assert!(should_show(true, false, Shape::Active, look, true));
        let stay = Appearance {
            hide_in_fullscreen: false,
            ..look
        };
        assert!(should_show(true, false, Shape::Rest, stay, true));
        let hidden = Appearance {
            rest_mode: RestMode::Hidden,
            ..look
        };
        assert!(!should_show(true, false, Shape::Rest, hidden, false));
        assert!(should_show(true, false, Shape::Active, hidden, false));
    }

    #[test]
    fn movements_are_followed_only_when_they_can_hide_the_island() {
        let look = Appearance::default();
        assert!(follows_fullscreen(look));
        assert!(!follows_fullscreen(Appearance {
            hide_in_fullscreen: false,
            ..look
        }));
        assert!(!follows_fullscreen(Appearance {
            rest_mode: RestMode::Hidden,
            ..look
        }));
    }

    #[test]
    fn only_third_party_apps_count_as_fullscreen() {
        let screen = full_hd(1.0).bounds;
        let app = Foreground {
            hwnd: 1,
            rect: screen,
            class: "Chrome_WidgetWin_1".into(),
            maximized_captioned: false,
            own: false,
        };
        assert!(app.is_fullscreen_on(screen));
        for class in ["Progman", "WorkerW", "Shell_TrayWnd"] {
            let shell = Foreground {
                class: class.into(),
                ..app.clone()
            };
            assert!(!shell.is_fullscreen_on(screen), "{class}");
        }
        let own = Foreground {
            own: true,
            ..app.clone()
        };
        assert!(!own.is_fullscreen_on(screen));
        // Maximizada com a barra de tarefas escondida: cobre o monitor, mas não é tela cheia.
        let maximized = Foreground {
            rect: Rect {
                x: -8,
                y: -8,
                w: 1936,
                h: 1096,
            },
            maximized_captioned: true,
            ..app.clone()
        };
        assert!(!maximized.is_fullscreen_on(screen));
        let window = Foreground {
            rect: Rect {
                x: 0,
                y: 0,
                w: 1920,
                h: 1032,
            },
            ..app.clone()
        };
        assert!(!window.is_fullscreen_on(screen));
        // Tela cheia em outro monitor não esconde a ilha.
        assert!(!app.is_fullscreen_on(Rect {
            x: 1920,
            y: 0,
            w: 1920,
            h: 1080
        }));
    }

    /// Numa janela Win32 de verdade (nunca mostrada), com um procedimento que faz o papel do tao.
    #[cfg(windows)]
    #[test]
    fn the_island_window_never_has_a_non_client_area_to_paint() {
        use std::sync::Mutex;
        use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, GWL_STYLE, GetWindowLongPtrW,
            RegisterClassW, SendMessageW, SetWindowLongPtrW, WINDOW_EX_STYLE, WM_NCACTIVATE,
            WM_NCPAINT, WNDCLASSW, WS_CAPTION, WS_SYSMENU,
        };
        use windows::core::w;

        static SEEN: Mutex<Vec<(u32, isize)>> = Mutex::new(Vec::new());
        unsafe extern "system" fn inner(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
            if m == WM_NCACTIVATE || m == WM_NCPAINT {
                SEEN.lock().unwrap().push((m, l.0));
            }
            unsafe { DefWindowProcW(h, m, w, l) }
        }

        // SAFETY: classe e janela próprias deste teste, usadas e destruídas na mesma thread.
        unsafe {
            let class = w!("SparkFramelessTest");
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(inner),
                lpszClassName: class,
                ..Default::default()
            });
            let win = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                class,
                WS_CAPTION | WS_SYSMENU,
                0,
                0,
                200,
                100,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let caption =
                || GetWindowLongPtrW(win, GWL_STYLE) as u32 & WS_CAPTION.0 == WS_CAPTION.0;
            assert!(caption());
            assert!(sys::remove_frame(win.0 as isize));
            assert!(!caption());
            // o tao regrava o estilo inteiro quando muda uma opção da janela
            let tao = (WS_CAPTION | WS_SYSMENU).0 as isize;
            SetWindowLongPtrW(win, GWL_STYLE, tao);
            assert!(!caption());
            let style = GetWindowLongPtrW(win, GWL_STYLE) as u32;
            assert_eq!(style & WS_SYSMENU.0, WS_SYSMENU.0, "o resto do estilo fica");

            SEEN.lock().unwrap().clear();
            SendMessageW(win, WM_NCPAINT, Some(WPARAM(1)), None);
            SendMessageW(win, WM_NCACTIVATE, Some(WPARAM(0)), None);
            SendMessageW(win, WM_NCACTIVATE, Some(WPARAM(1)), None);
            // o desenho não passa adiante; a ativação passa (o tao acompanha o foco), sem repintar
            assert_eq!(
                *SEEN.lock().unwrap(),
                [(WM_NCACTIVATE, -1), (WM_NCACTIVATE, -1)]
            );
            DestroyWindow(win).unwrap();
        }
    }
}
