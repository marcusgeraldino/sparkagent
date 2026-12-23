//! Credencial genérica do usuário neste computador. Só o núcleo lê o segredo.

use spark_engine::Secret;

const TARGET: &str = "Spark/openrouter";

pub fn read() -> Result<Option<Secret>, String> {
    platform::read(TARGET)
}

pub fn save(key: Option<&Secret>) -> Result<(), String> {
    platform::save(TARGET, key)
}

#[cfg(windows)]
mod platform {
    use super::*;
    use windows::Win32::Foundation::ERROR_NOT_FOUND;
    use windows::Win32::Security::Credentials::{
        CRED_MAX_CREDENTIAL_BLOB_SIZE, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW,
        CredDeleteW, CredFree, CredReadW, CredWriteW,
    };
    use windows::core::{Error, HSTRING, PWSTR};

    fn failure(e: Error) -> String {
        format!(
            "Falha no Gerenciador de Credenciais do Windows ({}).",
            e.code().0
        )
    }

    fn decode(bytes: Vec<u8>) -> Result<Option<Secret>, String> {
        // A edição pelo Windows pode gravar UTF-16LE. Mesmo em UTF-8 válido
        // os NULs tornariam a credencial imprópria para o cabeçalho HTTP.
        let key = String::from_utf8(bytes)
            .ok()
            .filter(|s| !s.chars().any(char::is_control))
            .ok_or_else(|| "Chave inválida no Gerenciador de Credenciais.".to_owned())?;
        Ok((!key.is_empty()).then_some(Secret(key)))
    }

    pub fn read(target: &str) -> Result<Option<Secret>, String> {
        let mut raw = std::ptr::null_mut();
        // O Windows mantém o blob válido até CredFree. Copiamos antes de liberar.
        unsafe {
            match CredReadW(&HSTRING::from(target), CRED_TYPE_GENERIC, None, &mut raw) {
                Err(e) if e.code() == ERROR_NOT_FOUND.to_hresult() => return Ok(None),
                Err(e) => return Err(failure(e)),
                Ok(()) => {}
            }
            let c = &*raw;
            let bytes = if c.CredentialBlobSize == 0 {
                Vec::new()
            } else {
                std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize).to_vec()
            };
            CredFree(raw.cast());
            decode(bytes)
        }
    }

    pub fn save(target: &str, key: Option<&Secret>) -> Result<(), String> {
        let Some(key) = key else {
            // Apagar uma chave que já não existe também é sucesso.
            return match unsafe { CredDeleteW(&HSTRING::from(target), CRED_TYPE_GENERIC, None) } {
                Err(e) if e.code() == ERROR_NOT_FOUND.to_hresult() => Ok(()),
                other => other.map_err(failure),
            };
        };
        if key.0.is_empty() || key.0.len() > CRED_MAX_CREDENTIAL_BLOB_SIZE as usize {
            return Err("Tamanho inválido para a chave.".into());
        }
        let mut name: Vec<_> = target.encode_utf16().chain([0]).collect();
        let cred = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: PWSTR(name.as_mut_ptr()),
            CredentialBlobSize: key.0.len() as u32,
            CredentialBlob: key.0.as_ptr().cast_mut(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            ..Default::default()
        };
        // CredWriteW só lê os buffers, que continuam vivos durante a chamada.
        unsafe { CredWriteW(&cred, 0) }.map_err(failure)
    }

    #[test]
    fn rejects_utf16_and_control_characters() {
        let utf16 = "teste".encode_utf16().flat_map(u16::to_le_bytes).collect();
        for bytes in [utf16, b"teste\n".to_vec(), vec![0xff]] {
            assert_eq!(
                decode(bytes).unwrap_err(),
                "Chave inválida no Gerenciador de Credenciais."
            );
        }
        assert_eq!(decode(Vec::new()).unwrap(), None);
    }

    #[test]
    fn roundtrip_and_delete_private_target() {
        struct TestTarget(String);
        impl Drop for TestTarget {
            fn drop(&mut self) {
                let _ = save(&self.0, None);
            }
        }
        let target = TestTarget(format!(
            "Spark/teste-{}",
            crate::confirm::random_hex(12).unwrap()
        ));
        let name = &target.0;
        assert_eq!(read(name).unwrap(), None);
        for key in ["teste", "substituição"] {
            let secret = Secret(key.into());
            save(name, Some(&secret)).unwrap();
            assert_eq!(read(name).unwrap(), Some(secret));
        }
        save(name, None).unwrap();
        assert_eq!(read(name).unwrap(), None);
        save(name, None).unwrap();
    }
}

#[cfg(not(windows))]
mod platform {
    use super::*;

    pub fn read(_: &str) -> Result<Option<Secret>, String> {
        Ok(None)
    }

    pub fn save(_: &str, _: Option<&Secret>) -> Result<(), String> {
        Err("O Gerenciador de Credenciais requer Windows.".into())
    }
}
