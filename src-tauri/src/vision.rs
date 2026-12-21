//! Visão da tela: guarda, SÓ NA MEMÓRIA, os últimos segundos da tela e entrega quadros ao `ver_tela`.
//!
//! * Uma thread de baixa prioridade captura ~1 quadro/s do monitor em uso (o da janela em primeiro plano;
//!   com o Spark em foco, vale o último). Quadros iguais ao anterior não são recodificados.
//! * No início de cada turno o histórico é CONGELADO: "o que acabou de aparecer?" se refere ao momento da
//!   pergunta, e a espera pelo modelo ou pela confirmação não pode empurrar isso para fora da janela.
//! * Nada vai para o disco nem para o log. Os quadros só saem daqui por [`frames`], chamada pelo canal de
//!   confirmação depois de a ação ser aprovada. Desligar a opção apaga tudo na hora.
//! * O overlay do Spark é excluído das capturas (`set_content_protected`), senão taparia o centro da tela.

use base64::Engine as _;
use serde::Serialize;
use std::collections::VecDeque;
use std::hash::{Hash, Hasher};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};

/// Janela máxima de histórico.
pub const MAX_SECONDS: u8 = 10;
const INTERVAL: Duration = Duration::from_secs(1);
/// Quadros do passado por chamada (além do atual): cada imagem custa tokens.
const MAX_PAST: usize = 4;
/// Maior lado da imagem enviada (limite em que o modelo não reduz de novo).
const MAX_SIDE: i32 = 1568;
const JPEG_QUALITY: u8 = 80;

pub const MSG_OFF: &str = "A visão da tela está desligada. Diga ao usuário que ele pode ligá-la em \
Configurações, na seção Visão.";
const MSG_FAILED: &str = "Não consegui capturar a tela agora. Diga isso em uma frase.";

/// Quadro entregue ao `spark-mcp`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Quadro {
    pub rotulo: String,
    /// JPEG em base64.
    pub dados: String,
}

#[derive(Clone)]
struct Frame {
    first: Instant,
    /// Última vez em que a tela ainda estava assim.
    last: Instant,
    hash: u64,
    jpeg: Arc<Vec<u8>>,
}

struct Frozen {
    turn_id: u64,
    asked: Instant,
    frames: Vec<Frame>,
}

#[derive(Default)]
struct Buffer {
    enabled: bool,
    frames: VecDeque<Frame>,
    frozen: Option<Frozen>,
}

impl Buffer {
    fn set_enabled(&mut self, on: bool) {
        self.enabled = on;
        if !on {
            self.frames.clear();
            self.frozen = None;
        }
    }

    fn prune(&mut self, now: Instant) {
        let max = Duration::from_secs(MAX_SECONDS.into());
        self.frames
            .retain(|f| now.saturating_duration_since(f.last) <= max);
    }

    /// A tela continua igual ao último quadro? Se sim, só estende a validade dele.
    fn extend_same(&mut self, hash: u64, now: Instant) -> bool {
        match self.frames.back_mut() {
            Some(f) if f.hash == hash => {
                f.last = now;
                true
            }
            _ => false,
        }
    }

    fn push(&mut self, hash: u64, jpeg: Arc<Vec<u8>>, now: Instant) {
        // Pode ter sido desligado enquanto o quadro era capturado.
        if self.enabled {
            self.frames.push_back(Frame {
                first: now,
                last: now,
                hash,
                jpeg,
            });
            self.prune(now);
        }
    }

    fn freeze(&mut self, turn_id: u64, now: Instant) {
        self.prune(now);
        self.frozen = self.enabled.then(|| Frozen {
            turn_id,
            asked: now,
            frames: self.frames.iter().cloned().collect(),
        });
    }

    fn unfreeze(&mut self, turn_id: u64) {
        if self.frozen.as_ref().is_some_and(|f| f.turn_id == turn_id) {
            self.frozen = None;
        }
    }

    /// Quadros distintos dos `seconds` antes da pergunta, do mais antigo ao mais novo, com a idade (s) em
    /// relação à pergunta. Acima de [`MAX_PAST`], amostra por igual mantendo as pontas.
    fn past(&self, seconds: u8, current: u64) -> Vec<(u64, Arc<Vec<u8>>)> {
        let Some(z) = &self.frozen else {
            return Vec::new();
        };
        let window = Duration::from_secs(seconds.min(MAX_SECONDS).into());
        let mut all: Vec<&Frame> = z
            .frames
            .iter()
            .filter(|f| z.asked.saturating_duration_since(f.last) <= window)
            .collect();
        // O quadro mais novo igual à tela de agora já vai como "agora".
        if all.last().is_some_and(|f| f.hash == current) {
            all.pop();
        }
        let n = all.len();
        let pick: Vec<usize> = if n <= MAX_PAST {
            (0..n).collect()
        } else {
            (0..MAX_PAST)
                .map(|i| i * (n - 1) / (MAX_PAST - 1))
                .collect()
        };
        pick.into_iter()
            .map(|i| {
                let f = all[i];
                let age = z.asked.saturating_duration_since(f.first).min(window);
                (age.as_secs_f32().round() as u64, f.jpeg.clone())
            })
            .collect()
    }
}

static BUFFER: Mutex<Buffer> = Mutex::new(Buffer {
    enabled: false,
    frames: VecDeque::new(),
    frozen: None,
});
/// Acorda a thread de captura quando a opção muda.
static TX: OnceLock<Sender<()>> = OnceLock::new();

fn buffer() -> MutexGuard<'static, Buffer> {
    BUFFER.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn enabled() -> bool {
    buffer().enabled
}

/// Início do turno: guarda os segundos que antecederam a pergunta.
pub fn freeze(turn_id: u64) {
    buffer().freeze(turn_id, Instant::now());
}

/// Fim do turno: solta o histórico congelado (se ainda for o dele).
pub fn unfreeze(turn_id: u64) {
    buffer().unfreeze(turn_id);
}

/// Liga/desliga (vale na hora; desligar apaga os quadros).
pub fn apply(app: &AppHandle, on: bool) {
    buffer().set_enabled(on);
    if let Some(w) = app.get_webview_window(crate::OVERLAY)
        && let Err(e) = w.set_content_protected(on)
    {
        log::warn!("visão: não foi possível excluir o overlay das capturas: {e}");
    }
    if let Some(tx) = TX.get() {
        let _ = tx.send(());
    }
}

pub fn setup(app: &AppHandle, on: bool) {
    let (tx, rx) = channel::<()>();
    if TX.set(tx).is_err() {
        return;
    }
    apply(app, on);
    let spawned = std::thread::Builder::new()
        .name("spark-visao".into())
        .spawn(move || {
            sys::low_priority();
            let mut failing = false;
            loop {
                if !enabled() {
                    // Desligado: dorme até a opção mudar (custo zero).
                    if rx.recv().is_err() {
                        return;
                    }
                    continue;
                }
                let t0 = Instant::now();
                let ok = tick().is_some();
                if ok == failing {
                    failing = !ok;
                    log::info!(
                        "visão: captura {}",
                        if ok {
                            "ativa"
                        } else {
                            "indisponível (tela bloqueada?)"
                        }
                    );
                }
                match rx.recv_timeout(INTERVAL.saturating_sub(t0.elapsed())) {
                    Err(RecvTimeoutError::Disconnected) => return,
                    Ok(()) | Err(RecvTimeoutError::Timeout) => {}
                }
            }
        });
    if let Err(e) = spawned {
        log::warn!("visão: não foi possível iniciar a captura: {e}");
    }
}

/// Um passo da captura contínua.
fn tick() -> Option<()> {
    let raw = sys::capture(MAX_SIDE)?;
    let hash = raw.hash();
    let now = Instant::now();
    {
        let mut b = buffer();
        if b.extend_same(hash, now) {
            b.prune(now);
            return Some(());
        }
    }
    let jpeg = Arc::new(raw.jpeg()?);
    buffer().push(hash, jpeg, now);
    Some(())
}

/// Quadros para o modelo: até [`MAX_PAST`] do passado (se `seconds` > 0) e a tela de agora. Bloqueante.
pub fn frames(seconds: u8) -> Result<Vec<Quadro>, String> {
    if !enabled() {
        return Err(MSG_OFF.into());
    }
    let raw = sys::capture(MAX_SIDE).ok_or(MSG_FAILED)?;
    let now_jpeg = raw.jpeg().ok_or(MSG_FAILED)?;
    let past = {
        let b = buffer();
        if !b.enabled {
            return Err(MSG_OFF.into());
        }
        b.past(seconds, raw.hash())
    };
    let quadro = |rotulo: String, jpeg: &[u8]| Quadro {
        rotulo,
        dados: base64::engine::general_purpose::STANDARD.encode(jpeg),
    };
    let mut out: Vec<Quadro> = past
        .iter()
        .map(|(age, j)| quadro(format!("Tela {age} s antes da pergunta:"), j))
        .collect();
    let label = if raw.is_black() {
        "Tela agora (imagem toda preta: pode ser um jogo em tela cheia exclusiva ou o monitor apagado):"
    } else {
        "Tela agora:"
    };
    out.push(quadro(label.into(), &now_jpeg));
    log::info!("visão: {} quadro(s) entregue(s) ao assistente", out.len());
    Ok(out)
}

/// Imagem BGRA, de cima para baixo.
struct Raw {
    w: u16,
    h: u16,
    bgra: Vec<u8>,
}

impl Raw {
    fn hash(&self) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (self.w, self.h).hash(&mut h);
        self.bgra.hash(&mut h);
        h.finish()
    }

    fn is_black(&self) -> bool {
        self.bgra
            .as_chunks::<4>()
            .0
            .iter()
            .all(|p| p[0] < 8 && p[1] < 8 && p[2] < 8)
    }

    fn jpeg(&self) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        jpeg_encoder::Encoder::new(&mut out, JPEG_QUALITY)
            .encode(&self.bgra, self.w, self.h, jpeg_encoder::ColorType::Bgra)
            .ok()?;
        Some(out)
    }
}

/// Tamanho final mantendo a proporção, sem ampliar.
fn fit(w: i32, h: i32, max: i32) -> (i32, i32) {
    let side = w.max(h);
    if side <= max {
        return (w, h);
    }
    let s = |v: i32| ((i64::from(v) * i64::from(max) / i64::from(side)) as i32).max(1);
    (s(w), s(h))
}

#[cfg(windows)]
mod sys {
    use super::{Raw, fit};
    use std::sync::atomic::{AtomicIsize, Ordering};
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
        DeleteDC, DeleteObject, GdiFlush, GetDC, GetMonitorInfoW, HALFTONE, HGDIOBJ, HMONITOR,
        MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint,
        MonitorFromWindow, ReleaseDC, SRCCOPY, SelectObject, SetBrushOrgEx, SetStretchBltMode,
        StretchBlt,
    };
    use windows::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_LOWEST,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

    /// Último monitor com uma janela (que não a do Spark) em primeiro plano.
    static LAST_MONITOR: AtomicIsize = AtomicIsize::new(0);

    pub fn low_priority() {
        // SAFETY: pseudo-handle da thread atual; sem ponteiros.
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST) };
    }

    pub fn monitor_info() -> Option<MONITORINFO> {
        // SAFETY: chamadas sem transferência de posse; `info` é válido e com `cbSize` preenchido.
        unsafe {
            let fg = GetForegroundWindow();
            if !fg.is_invalid() {
                let mut pid = 0u32;
                GetWindowThreadProcessId(fg, Some(&mut pid));
                if pid != std::process::id() {
                    let m = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
                    LAST_MONITOR.store(m.0 as isize, Ordering::Relaxed);
                }
            }
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let last = HMONITOR(LAST_MONITOR.load(Ordering::Relaxed) as *mut _);
            if !last.is_invalid() && GetMonitorInfoW(last, &mut info).as_bool() {
                return Some(info);
            }
            let primary = MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY);
            GetMonitorInfoW(primary, &mut info)
                .as_bool()
                .then_some(info)
        }
    }

    /// Captura o monitor em uso, já reduzido para caber em `max`.
    pub fn capture(max: i32) -> Option<Raw> {
        let r = monitor_info()?.rcMonitor;
        let (sw, sh) = (r.right - r.left, r.bottom - r.top);
        if sw <= 0 || sh <= 0 {
            return None;
        }
        let (w, h) = fit(sw, sh, max);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // de cima para baixo
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: todo objeto GDI criado é liberado abaixo em qualquer caminho; `bits` aponta para
        // w*h*4 bytes do DIB, lidos depois do GdiFlush e antes do DeleteObject.
        unsafe {
            let screen = GetDC(None);
            if screen.is_invalid() {
                return None;
            }
            let mem = CreateCompatibleDC(Some(screen));
            let mut bits = std::ptr::null_mut();
            let mut out = None;
            if let Ok(bmp) =
                CreateDIBSection(Some(screen), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
            {
                let old = SelectObject(mem, HGDIOBJ(bmp.0));
                SetStretchBltMode(mem, HALFTONE);
                let _ = SetBrushOrgEx(mem, 0, 0, None);
                let ok = StretchBlt(
                    mem,
                    0,
                    0,
                    w,
                    h,
                    Some(screen),
                    r.left,
                    r.top,
                    sw,
                    sh,
                    SRCCOPY,
                )
                .as_bool();
                let _ = GdiFlush();
                if ok && !bits.is_null() {
                    let len = w as usize * h as usize * 4;
                    out = Some(Raw {
                        w: w as u16,
                        h: h as u16,
                        bgra: std::slice::from_raw_parts(bits.cast::<u8>(), len).to_vec(),
                    });
                }
                SelectObject(mem, old);
                let _ = DeleteObject(HGDIOBJ(bmp.0));
            }
            let _ = DeleteDC(mem);
            ReleaseDC(None, screen);
            out
        }
    }
}

#[cfg(not(windows))]
mod sys {
    pub fn low_priority() {}
    pub fn capture(_max: i32) -> Option<super::Raw> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    fn jpg(n: u8) -> Arc<Vec<u8>> {
        Arc::new(vec![n])
    }

    /// Um quadro distinto por segundo, de t0 a t0+n.
    fn filled(t0: Instant, n: u64) -> Buffer {
        let mut b = Buffer::default();
        b.set_enabled(true);
        for i in 0..=n {
            b.push(i, jpg(i as u8), t0 + s(i));
        }
        b
    }

    #[test]
    fn guarda_so_os_ultimos_dez_segundos() {
        let b = filled(Instant::now(), 30);
        assert_eq!(b.frames.len(), 11);
        assert_eq!(b.frames.front().unwrap().hash, 20);
    }

    #[test]
    fn tela_parada_nao_acumula_e_continua_valida() {
        let t0 = Instant::now();
        let mut b = filled(t0, 0);
        for i in 1..=60 {
            assert!(b.extend_same(0, t0 + s(i)));
            b.prune(t0 + s(i));
        }
        assert_eq!(b.frames.len(), 1);
        assert!(!b.extend_same(9, t0 + s(61)));
    }

    #[test]
    fn congelado_sobrevive_a_espera_e_respeita_a_janela() {
        let t0 = Instant::now();
        let mut b = filled(t0, 10);
        b.freeze(7, t0 + s(10));
        for i in 11..60 {
            b.push(i, jpg(i as u8), t0 + s(i)); // o tempo passa esperando a confirmação
        }
        let p = b.past(3, 999);
        assert_eq!(p.iter().map(|x| x.0).collect::<Vec<_>>(), [3, 2, 1, 0]);
        let p = b.past(10, 999);
        assert_eq!(p.len(), MAX_PAST);
        assert_eq!((p[0].0, p[MAX_PAST - 1].0), (10, 0), "mantém as pontas");
        assert_eq!(b.past(200, 999)[0].0, 10, "limitado a 10 s");
    }

    #[test]
    fn quadro_igual_ao_atual_nao_se_repete() {
        let t0 = Instant::now();
        let mut b = filled(t0, 0);
        b.freeze(1, t0);
        assert!(b.past(10, 0).is_empty());
        assert_eq!(b.past(10, 1).len(), 1);
    }

    #[test]
    fn descongela_so_o_proprio_turno() {
        let t0 = Instant::now();
        let mut b = filled(t0, 2);
        b.freeze(2, t0 + s(2));
        b.unfreeze(1); // fim tardio do turno anterior
        assert!(b.frozen.is_some());
        b.unfreeze(2);
        assert!(b.past(10, 999).is_empty());
    }

    #[test]
    fn desligar_apaga_tudo_e_descarta_captura_em_andamento() {
        let t0 = Instant::now();
        let mut b = filled(t0, 5);
        b.freeze(1, t0 + s(5));
        b.set_enabled(false);
        b.push(99, jpg(1), t0 + s(6));
        b.freeze(2, t0 + s(6));
        assert!(b.frames.is_empty() && b.frozen.is_none());
    }

    #[test]
    fn ajuste_de_tamanho() {
        assert_eq!(fit(2560, 1440, 1568), (1568, 882));
        assert_eq!(fit(1080, 1920, 1568), (882, 1568));
        assert_eq!(fit(1280, 720, 1568), (1280, 720));
    }

    #[test]
    fn codifica_jpeg_e_detecta_preto() {
        let mut r = Raw {
            w: 16,
            h: 8,
            bgra: vec![0; 16 * 8 * 4],
        };
        assert!(r.is_black());
        r.bgra[5] = 200;
        assert!(!r.is_black());
        assert!(r.jpeg().unwrap().starts_with(&[0xFF, 0xD8]));
    }

    /// Orientação, cores e posição: compara a captura com `GetPixel` em pontos da tela (nada sai daqui).
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn captura_confere_com_a_tela() {
        use windows::Win32::Graphics::Gdi::{GetDC, GetPixel, ReleaseDC};
        let (r, m) = (
            sys::capture(MAX_SIDE).unwrap(),
            sys::monitor_info().unwrap(),
        );
        let (w, h) = (i32::from(r.w), i32::from(r.h));
        let (sw, sh) = (
            m.rcMonitor.right - m.rcMonitor.left,
            m.rcMonitor.bottom - m.rcMonitor.top,
        );
        let mut ok = 0;
        // SAFETY: DC da tela obtido e liberado aqui.
        let dc = unsafe { GetDC(None) };
        for i in 0..400 {
            let (x, y) = ((i % 20) * w / 20 + 5, (i / 20) * h / 20 + 5);
            let p = &r.bgra[((y * w + x) * 4) as usize..][..3];
            let (px, py) = (m.rcMonitor.left + x * sw / w, m.rcMonitor.top + y * sh / h);
            let c = unsafe { GetPixel(dc, px, py) }.0.to_le_bytes(); // R, G, B
            let near = |a: u8, b: u8| a.abs_diff(b) < 24;
            ok += i32::from(near(p[2], c[0]) && near(p[1], c[1]) && near(p[0], c[2]));
        }
        unsafe { ReleaseDC(None, dc) };
        println!("captura: {ok}/400 pontos iguais, {sw}x{sh} -> {w}x{h}");
        assert!(ok > 340);
    }

    /// Mede a captura real: `cargo test --release -p spark -- --ignored --nocapture mede_captura`
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn mede_captura() {
        for _ in 0..5 {
            let t = Instant::now();
            let r = sys::capture(MAX_SIDE).expect("captura");
            let cap = t.elapsed();
            let t = Instant::now();
            let _ = r.hash();
            let hash = t.elapsed();
            let t = Instant::now();
            let j = r.jpeg().unwrap();
            println!(
                "{}x{} captura {cap:?} hash {hash:?} jpeg {:?} {} KB preto={}",
                r.w,
                r.h,
                t.elapsed(),
                j.len() / 1024,
                r.is_black()
            );
            std::thread::sleep(Duration::from_millis(300));
        }
    }
}
