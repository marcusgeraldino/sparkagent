//! Dispositivos de áudio: listagem com ids estáveis e rótulos únicos, dispositivo padrão do sistema e
//! notificação de mudança do padrão.
//!
//! * **id** = id do endpoint do cpal/WASAPI (`wasapi:{0.0.1.00000000}.{guid}`): único e estável entre
//!   execuções, ao contrário do nome (dois "Dispositivo de áudio USB" têm o mesmo nome).
//! * **rótulo** = nome amigável; nomes repetidos ganham um número (`… (1)`, `… (2)`), em ordem de id.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait};
use cpal::{Device, Host};

/// Um dispositivo de áudio para exibir/escolher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioDevice {
    pub id: String,
    pub label: String,
    /// É o padrão do Windows (papel "multimídia/console") agora.
    pub is_default: bool,
}

/// Saídas e entradas disponíveis.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AudioDevices {
    pub outputs: Vec<AudioDevice>,
    pub inputs: Vec<AudioDevice>,
}

pub(crate) fn device_name(d: &Device) -> String {
    d.description()
        .map(|x| x.name().to_string())
        .or_else(|_| d.id().map(|i| i.to_string()))
        .unwrap_or_else(|_| "?".into())
}

pub(crate) fn device_id(d: &Device) -> Option<String> {
    d.id().ok().map(|i| i.to_string())
}

/// Rótulos únicos para `(id, nome)`: nomes repetidos recebem ` (n)` na ordem dos ids. A saída segue a
/// ordem de entrada.
pub(crate) fn unique_labels(items: &[(String, String)]) -> Vec<String> {
    items
        .iter()
        .map(|(id, name)| {
            let mut same: Vec<&str> = items
                .iter()
                .filter(|(_, n)| n == name)
                .map(|(i, _)| i.as_str())
                .collect();
            if same.len() < 2 {
                return name.clone();
            }
            same.sort_unstable();
            let n = same.iter().position(|i| *i == id).unwrap_or(0) + 1;
            format!("{name} ({n})")
        })
        .collect()
}

/// Decisão de reabrir um fluxo que segue o padrão do sistema: só quando nada foi escolhido
/// (`selected == None`) e o padrão atual difere do dispositivo aberto. Sem padrão conhecido, mantém.
pub(crate) fn follow_default_changed(
    selected: Option<&str>,
    open_id: &str,
    current_default: Option<&str>,
) -> bool {
    selected.is_none_or(|s| s.trim().is_empty()) && current_default.is_some_and(|d| d != open_id)
}

fn list(host: &Host, input: bool) -> Vec<AudioDevice> {
    let devs: Vec<Device> = if input {
        host.input_devices()
            .map(|d| d.collect())
            .unwrap_or_default()
    } else {
        host.output_devices()
            .map(|d| d.collect())
            .unwrap_or_default()
    };
    let default = default_id_in(host, input);
    let items: Vec<(String, String)> = devs
        .iter()
        .filter_map(|d| Some((device_id(d)?, device_name(d))))
        .collect();
    let labels = unique_labels(&items);
    items
        .into_iter()
        .zip(labels)
        .map(|((id, _), label)| AudioDevice {
            is_default: default.as_deref() == Some(id.as_str()),
            id,
            label,
        })
        .collect()
}

/// Lista saídas e entradas. Barato o bastante para chamar ao abrir a tela de configurações.
pub fn audio_devices() -> AudioDevices {
    let host = cpal::default_host();
    AudioDevices {
        outputs: list(&host, false),
        inputs: list(&host, true),
    }
}

/// Existe um dispositivo com este id (na direção pedida)?
pub fn device_exists(input: bool, id: &str) -> bool {
    let host = cpal::default_host();
    list(&host, input).iter().any(|d| d.id == id)
}

/// Rótulo (único) do dispositivo com este id, se existir.
pub fn device_label(input: bool, id: &str) -> Option<String> {
    let host = cpal::default_host();
    list(&host, input)
        .into_iter()
        .find(|d| d.id == id)
        .map(|d| d.label)
}

fn default_id_in(host: &Host, input: bool) -> Option<String> {
    let d = if input {
        host.default_input_device()
    } else {
        host.default_output_device()
    };
    d.as_ref().and_then(device_id)
}

/// Id do dispositivo padrão atual do sistema.
pub fn default_id(input: bool) -> Option<String> {
    default_id_in(&cpal::default_host(), input)
}

/// Nomes (entrada, saída) — diagnóstico.
pub fn list_devices() -> (Vec<String>, Vec<String>) {
    let d = audio_devices();
    (
        d.inputs.into_iter().map(|d| d.label).collect(),
        d.outputs.into_iter().map(|d| d.label).collect(),
    )
}

// ------------------------------------------------------------------ mudança do padrão

static OUT_GEN: AtomicU64 = AtomicU64::new(0);
static IN_GEN: AtomicU64 = AtomicU64::new(0);

/// Contador que sobe a cada notificação do sistema que pode ter mudado o dispositivo padrão (troca do
/// padrão, dispositivo plugado/removido/ativado). Inicia o observador na primeira chamada. Fora do
/// Windows fica em 0: só vale a checagem periódica.
pub fn change_generation(input: bool) -> u64 {
    #[cfg(windows)]
    watcher::ensure_started();
    if input { &IN_GEN } else { &OUT_GEN }.load(Ordering::Relaxed)
}

/// Decide quando conferir o dispositivo padrão: ao receber uma notificação ou, no máximo, a cada
/// `poll` (rede de segurança caso a notificação falhe).
pub(crate) struct DefaultWatch {
    input: bool,
    seen: u64,
    last: Instant,
    poll: Duration,
}

impl DefaultWatch {
    pub(crate) fn new(input: bool, poll: Duration) -> Self {
        Self {
            input,
            seen: change_generation(input),
            last: Instant::now(),
            poll,
        }
    }

    /// `true` se vale conferir agora (e rearma). `force`: confere sempre (ex.: antes de falar).
    pub(crate) fn due(&mut self, force: bool) -> bool {
        let gen_now = change_generation(self.input);
        let changed = gen_now != self.seen;
        if force || changed || self.last.elapsed() >= self.poll {
            self.seen = gen_now;
            self.last = Instant::now();
            true
        } else {
            false
        }
    }
}

#[cfg(windows)]
mod watcher {
    use super::{IN_GEN, OUT_GEN};
    use std::sync::Once;
    use std::sync::atomic::Ordering;
    use windows::Win32::Foundation::PROPERTYKEY;
    use windows::Win32::Media::Audio::{
        DEVICE_STATE, EDataFlow, ERole, IMMNotificationClient, IMMNotificationClient_Impl,
        MMDeviceEnumerator, eCapture, eConsole, eMultimedia, eRender,
    };
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
    };
    use windows::core::PCWSTR;

    #[windows::core::implement(IMMNotificationClient)]
    struct Notifier;

    fn bump(flow: Option<EDataFlow>) {
        // Só contadores atômicos: o callback roda numa thread do sistema.
        if flow != Some(eCapture) {
            OUT_GEN.fetch_add(1, Ordering::Relaxed);
        }
        if flow != Some(eRender) {
            IN_GEN.fetch_add(1, Ordering::Relaxed);
        }
    }

    impl IMMNotificationClient_Impl for Notifier_Impl {
        fn OnDeviceStateChanged(&self, _: &PCWSTR, _: DEVICE_STATE) -> windows::core::Result<()> {
            bump(None);
            Ok(())
        }
        fn OnDeviceAdded(&self, _: &PCWSTR) -> windows::core::Result<()> {
            bump(None);
            Ok(())
        }
        fn OnDeviceRemoved(&self, _: &PCWSTR) -> windows::core::Result<()> {
            bump(None);
            Ok(())
        }
        fn OnDefaultDeviceChanged(
            &self,
            flow: EDataFlow,
            role: ERole,
            _: &PCWSTR,
        ) -> windows::core::Result<()> {
            // Console e multimídia: os papéis que o cpal/WASAPI usa como "padrão". O de comunicação
            // (eCommunications) não afeta aplicativos comuns.
            if role == eConsole || role == eMultimedia {
                bump(Some(flow));
            }
            Ok(())
        }
        fn OnPropertyValueChanged(&self, _: &PCWSTR, _: &PROPERTYKEY) -> windows::core::Result<()> {
            Ok(())
        }
    }

    pub(super) fn ensure_started() {
        static START: Once = Once::new();
        START.call_once(|| {
            let spawned = std::thread::Builder::new()
                .name("spark-voice-devwatch".into())
                .spawn(|| {
                    // SAFETY: COM inicializado nesta thread (MTA) e mantida viva para sempre, junto
                    // com o enumerador e o cliente registrados.
                    unsafe {
                        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                        let enumerator: windows::core::Result<
                            windows::Win32::Media::Audio::IMMDeviceEnumerator,
                        > = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL);
                        let Ok(enumerator) = enumerator else {
                            log::warn!("áudio: sem enumerador de dispositivos; só checagem periódica");
                            return;
                        };
                        let client: IMMNotificationClient = Notifier.into();
                        if let Err(e) = enumerator.RegisterEndpointNotificationCallback(&client) {
                            log::warn!("áudio: sem notificação de dispositivos ({e}); só checagem periódica");
                            return;
                        }
                        log::debug!("áudio: observando mudanças de dispositivo");
                        loop {
                            std::thread::park();
                        }
                    }
                });
            if let Err(e) = spawned {
                log::warn!("áudio: thread de observação não iniciou: {e}");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items(v: &[(&str, &str)]) -> Vec<(String, String)> {
        v.iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect()
    }

    #[test]
    fn unique_names_stay_untouched() {
        let l = unique_labels(&items(&[("a", "Alto-falantes"), ("b", "HDMI")]));
        assert_eq!(l, ["Alto-falantes", "HDMI"]);
    }

    #[test]
    fn duplicate_names_get_distinct_stable_numbers() {
        // ordem de enumeração varia; o número depende só do id
        let a = unique_labels(&items(&[("z", "USB"), ("m", "Outro"), ("c", "USB")]));
        assert_eq!(a, ["USB (2)", "Outro", "USB (1)"]);
        let b = unique_labels(&items(&[("c", "USB"), ("z", "USB"), ("m", "Outro")]));
        assert_eq!(b, ["USB (1)", "USB (2)", "Outro"]);
        let mut all = a.clone();
        all.sort();
        all.dedup();
        assert_eq!(all.len(), 3, "rótulos distintos");
    }

    #[test]
    fn follow_default_only_when_nothing_chosen() {
        assert!(follow_default_changed(None, "A", Some("B")));
        assert!(follow_default_changed(Some("  "), "A", Some("B")));
        assert!(
            !follow_default_changed(None, "A", Some("A")),
            "igual: não reabre"
        );
        assert!(
            !follow_default_changed(None, "A", None),
            "sem padrão: mantém"
        );
        assert!(
            !follow_default_changed(Some("X"), "X", Some("B")),
            "dispositivo escolhido ignora o padrão"
        );
    }

    #[test]
    fn watch_is_due_on_poll_force_or_notification() {
        let mut w = DefaultWatch::new(false, Duration::from_millis(40));
        assert!(!w.due(false));
        assert!(w.due(true));
        std::thread::sleep(Duration::from_millis(50));
        assert!(w.due(false), "passou o intervalo");
        assert!(!w.due(false));
        OUT_GEN.fetch_add(1, Ordering::Relaxed); // notificação
        assert!(w.due(false));
        assert!(!w.due(false));
    }
}
