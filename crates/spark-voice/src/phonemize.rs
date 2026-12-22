//! Texto → fonemas (espeak-ng, via piper-phonemize), para as vozes Piper.
//!
//! O sherpa-onnx 2 não traz mais o espeak-ng: a síntese recebe os fonemas prontos. Os dados
//! (`espeak-ng-data/`) são os que já vêm com o modelo de voz.

use std::ffi::CString;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use piper_phonemize_sys as sys;

use crate::VoiceError;

/// O espeak-ng guarda tudo em variáveis globais: uma chamada por vez. O valor é o resultado da única
/// inicialização (`None` = ainda não houve). A primeira pasta de dados vale para o processo inteiro.
static ESPEAK: Mutex<Option<bool>> = Mutex::new(None);

fn lock() -> MutexGuard<'static, Option<bool>> {
    ESPEAK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Carrega os dados do espeak-ng. Chamadas seguintes só repetem o resultado da primeira que chegou à
/// biblioteca: ela não tenta de novo e devolveria sucesso mesmo depois de falhar (`std::call_once`).
pub(crate) fn init(data_dir: &Path) -> Result<(), VoiceError> {
    let mut state = lock();
    let fail = || VoiceError::ModelLoad(format!("espeak-ng: {}", data_dir.display()));
    if let Some(ok) = *state {
        return if ok { Ok(()) } else { Err(fail()) };
    }
    // Sem `phontab` o espeak-ng pode encerrar o processo em vez de devolver erro.
    if !data_dir.join("phontab").is_file() {
        return Err(fail());
    }
    let dir = c_path(data_dir).ok_or_else(fail)?;
    // SAFETY: `dir` é uma string C válida durante a chamada e o lock garante acesso exclusivo.
    let ok = unsafe { sys::PiperPhonemizeInitialize(dir.as_ptr()) } >= 0;
    *state = Some(ok);
    if ok { Ok(()) } else { Err(fail()) }
}

/// Fonemas de `text` (code points Unicode), uma lista por frase. Vazio se não houver o que falar,
/// se a voz não existir ou se [`init`] não tiver dado certo.
pub(crate) fn phonemize(text: &str, voice: &str) -> Vec<Vec<i32>> {
    let state = lock();
    // NUL no meio do texto viraria fim de string em C.
    let (Ok(text), Ok(voice)) = (CString::new(text.replace('\0', " ")), CString::new(voice)) else {
        return Vec::new();
    };
    if *state != Some(true) {
        return Vec::new();
    }
    // SAFETY: strings C válidas; o lock garante acesso exclusivo; o resultado só é lido enquanto existe
    // e é liberado uma única vez, no fim.
    unsafe {
        let r = sys::PiperPhonemizeText(text.as_ptr(), voice.as_ptr());
        if r.is_null() {
            return Vec::new();
        }
        let out = (0..sys::PiperPhonemizeResultGetNumSentences(r))
            .filter_map(|i| {
                let n = usize::try_from(sys::PiperPhonemizeResultGetNumPhonemes(r, i)).ok()?;
                let p = sys::PiperPhonemizeResultGetPhonemes(r, i);
                (n > 0 && !p.is_null()).then(|| std::slice::from_raw_parts(p, n).to_vec())
            })
            .collect();
        sys::PiperPhonemizeDestroyResult(r.cast_mut());
        out
    }
}

/// Caminho só com ASCII. O espeak-ng confere a pasta na página de código do sistema e abre os arquivos em
/// UTF-8: com um acento (usuário "João"), nenhuma das duas formas serve e ele não acha os dados.
/// No Windows, o nome curto (8.3) resolve; `None` se o disco não tiver nomes curtos.
fn c_path(path: &Path) -> Option<CString> {
    let text = path.to_str()?;
    if text.is_ascii() || cfg!(not(windows)) {
        return CString::new(text).ok();
    }
    CString::new(short_path(path)?).ok()
}

#[cfg(windows)]
fn short_path(path: &Path) -> Option<String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::GetShortPathNameW;
    use windows::core::PCWSTR;

    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut buf = vec![0u16; 1024];
    // SAFETY: `wide` termina em NUL e `buf` é um buffer válido durante a chamada.
    let n = unsafe { GetShortPathNameW(PCWSTR(wide.as_ptr()), Some(&mut buf)) } as usize;
    // 0 = erro; maior que o buffer = não coube (`get` devolve `None`).
    let short = String::from_utf16(buf.get(..n)?).ok()?;
    (!short.is_empty() && short.is_ascii()).then_some(short)
}

#[cfg(not(windows))]
fn short_path(_: &Path) -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_paths_are_unchanged() {
        let c = c_path(Path::new("C:/Users/Ana Maria/x")).unwrap();
        assert_eq!(c.to_bytes(), b"C:/Users/Ana Maria/x");
    }

    #[test]
    fn missing_data_is_an_error_and_not_a_crash() {
        assert!(init(Path::new("nao/existe/João")).is_err());
        assert!(phonemize("olá", "pt-br").is_empty());
    }

    #[test]
    fn a_failed_start_keeps_failing() {
        let dir = std::env::temp_dir().join(format!("spark-espeak-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("phontab"), []).unwrap(); // dados incompletos
        let tries = [init(&dir).is_err(), init(&dir).is_err()];
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(tries, [true, true]);
    }
}
