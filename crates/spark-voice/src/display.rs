//! Manter/acordar a tela (Windows). Com o som saindo pelo monitor (HDMI/DisplayPort), o monitor em
//! descanso faz o Windows REMOVER o endpoint de áudio: sem tela acordada não há saída.
//!
//! `SetThreadExecutionState` vale para a THREAD que chama (e some quando ela termina): quem segura a
//! tela precisa ser uma thread própria e duradoura.

/// Segura (`true`) ou libera (`false`) a tela acesa, na thread que chama.
pub fn keep_display_awake(on: bool) {
    #[cfg(windows)]
    {
        use windows::Win32::System::Power::{
            ES_CONTINUOUS, ES_DISPLAY_REQUIRED, SetThreadExecutionState,
        };
        // SAFETY: função Win32 sem ponteiros.
        unsafe {
            SetThreadExecutionState(if on {
                ES_CONTINUOUS | ES_DISPLAY_REQUIRED
            } else {
                ES_CONTINUOUS
            });
        }
    }
    #[cfg(not(windows))]
    let _ = on;
}

/// Movimento de mouse relativo nulo: conta como entrada do usuário (liga uma tela já apagada) sem mexer
/// no cursor. Devolve se o sistema aceitou o evento.
pub fn nudge_input() -> bool {
    #[cfg(windows)]
    {
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_MOVE, MOUSEINPUT, SendInput,
        };
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: 0,
                    dwFlags: MOUSEEVENTF_MOVE,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        // SAFETY: um INPUT válido na pilha e o tamanho correto.
        unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) == 1 }
    }
    #[cfg(not(windows))]
    false
}

/// Diagnóstico: apaga os monitores (`SC_MONITORPOWER`), como o descanso do Windows.
#[doc(hidden)]
pub fn turn_monitors_off() {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{
            HWND_BROADCAST, SC_MONITORPOWER, SendNotifyMessageW, WM_SYSCOMMAND,
        };
        // SAFETY: mensagem de broadcast sem ponteiros.
        unsafe {
            let _ = SendNotifyMessageW(
                HWND_BROADCAST,
                WM_SYSCOMMAND,
                WPARAM(SC_MONITORPOWER as usize),
                LPARAM(2),
            );
        }
    }
}
