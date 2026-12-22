//! Configurações do usuário em `%APPDATA%\com.spark.assistant\settings.json` (separado do
//! `config.json` do motor). Escrita atômica; arquivo ausente ou corrompido = valores padrão.

use crate::island::{Appearance, Point};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::Path;

/// `null` = acompanhar o dispositivo padrão do Windows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub output_device: Option<String>,
    pub input_device: Option<String>,
    /// Acordar o monitor quando o usuário chama o Spark (o som pode sair pelo monitor, que some do
    /// Windows quando dorme). Padrão: ligado; arquivos antigos sem o campo ficam ligados.
    pub wake_display: bool,
    /// Visão da tela: guardar os últimos segundos na memória e permitir o `ver_tela`. Padrão: desligado
    /// (quem só atualiza o Spark não passa a ter a tela capturada sem escolher).
    pub screen_vision: bool,
    /// Verificar atualizações sozinho (ao iniciar e a cada 24 h). Padrão: ligado.
    pub auto_update_check: bool,
    /// Instalar sem perguntar, só com o Spark ocioso e fora de uso. Padrão: desligado.
    pub auto_update_install: bool,
    /// Aparência da ilha. Valores inválidos viram o padrão sem descartar o resto do arquivo.
    #[serde(deserialize_with = "Appearance::lenient")]
    pub appearance: Appearance,
    /// Centro do mascote (px físicos), depois de arrastado.
    #[serde(deserialize_with = "Point::lenient")]
    pub mascot_position: Option<Point>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            output_device: None,
            input_device: None,
            wake_display: true,
            screen_vision: false,
            auto_update_check: true,
            auto_update_install: false,
            appearance: Appearance::default(),
            mascot_position: None,
        }
    }
}

impl Settings {
    /// Normaliza: string vazia/só espaços vira `None`.
    pub fn normalized(mut self) -> Self {
        for d in [&mut self.output_device, &mut self.input_device] {
            if d.as_deref().is_some_and(|s| s.trim().is_empty()) {
                *d = None;
            }
        }
        self
    }

    /// Copia as opções de atualização de `other`: o painel de áudio envia o objeto inteiro e não pode
    /// sobrescrever o que o painel de atualizações mudou por conta própria.
    pub fn keep_update_options(mut self, other: &Settings) -> Self {
        self.auto_update_check = other.auto_update_check;
        self.auto_update_install = other.auto_update_install;
        self
    }

    /// Idem para a aparência e a posição do mascote (`set_appearance` e o arrasto são os donos).
    pub fn keep_island(mut self, other: &Settings) -> Self {
        self.appearance = other.appearance;
        self.mascot_position = other.mascot_position;
        self
    }
}

/// Lê as configurações. Nunca falha: problemas viram um aviso no log e os valores padrão.
pub fn load(path: &Path) -> Settings {
    match std::fs::read_to_string(path) {
        Ok(text) => match serde_json::from_str::<Settings>(&text) {
            Ok(s) => s.normalized(),
            Err(e) => {
                log::warn!("settings.json inválido ({e}); usando o padrão do Windows");
                Settings::default()
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Settings::default(),
        Err(e) => {
            log::warn!("não foi possível ler settings.json: {e}");
            Settings::default()
        }
    }
}

/// Grava de forma atômica: escreve num temporário na mesma pasta, sincroniza e renomeia por cima.
pub fn save(path: &Path, settings: &Settings) -> Result<(), String> {
    let dir = path.parent().ok_or("caminho de configurações inválido")?;
    std::fs::create_dir_all(dir)
        .map_err(|e| format!("não foi possível criar a pasta de dados: {e}"))?;
    let json = serde_json::to_string_pretty(settings).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.tmp");
    let write = || -> std::io::Result<()> {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(json.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    };
    write().map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("não foi possível salvar as configurações: {e}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::island::RestMode;

    fn tmp(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("spark-settings-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.join("settings.json")
    }

    #[test]
    fn missing_file_is_default() {
        assert_eq!(load(&tmp("missing")), Settings::default());
    }

    #[test]
    fn corrupted_file_is_default() {
        let p = tmp("corrupt");
        std::fs::write(&p, "{ isto não é json").unwrap();
        assert_eq!(load(&p), Settings::default());
        std::fs::write(&p, "").unwrap();
        assert_eq!(load(&p), Settings::default());
        std::fs::write(&p, "[1,2]").unwrap();
        assert_eq!(load(&p), Settings::default());
    }

    #[test]
    fn partial_and_unknown_fields_are_tolerated() {
        let p = tmp("partial");
        std::fs::write(&p, r#"{"output_device":"wasapi:{x}","futuro":1}"#).unwrap();
        let s = load(&p);
        assert_eq!(s.output_device.as_deref(), Some("wasapi:{x}"));
        assert_eq!(s.input_device, None);
        assert!(s.wake_display, "arquivo antigo sem o campo: ligado");
    }

    #[test]
    fn old_file_keeps_update_defaults() {
        let p = tmp("old-update");
        std::fs::write(&p, r#"{"wake_display":false,"input_device":"x"}"#).unwrap();
        let s = load(&p);
        assert!(s.auto_update_check, "arquivo antigo: verificação ligada");
        assert!(
            !s.auto_update_install,
            "arquivo antigo: instalar sozinho desligado"
        );
    }

    #[test]
    fn update_options_roundtrip_and_are_kept_by_audio_saves() {
        let p = tmp("update-opts");
        let a = Settings {
            auto_update_check: false,
            auto_update_install: true,
            ..Settings::default()
        };
        save(&p, &a).unwrap();
        assert_eq!(load(&p), a);
        // Um envio do painel de áudio (valores antigos) não desfaz as opções de atualização.
        let from_audio = Settings {
            output_device: Some("o".into()),
            ..Settings::default()
        };
        let merged = from_audio.keep_update_options(&a);
        assert_eq!(merged.output_device.as_deref(), Some("o"));
        assert!(!merged.auto_update_check && merged.auto_update_install);
    }

    #[test]
    fn old_file_gets_the_default_look() {
        let p = tmp("old-look");
        std::fs::write(&p, r#"{"output_device":"o","wake_display":false}"#).unwrap();
        let s = load(&p);
        assert_eq!(s.appearance, Appearance::default());
        assert_eq!(s.mascot_position, None);
        assert_eq!(s.output_device.as_deref(), Some("o"));
    }

    #[test]
    fn invalid_look_does_not_discard_the_rest_of_the_file() {
        let p = tmp("bad-look");
        std::fs::write(
            &p,
            r#"{"output_device":"o","mascot_position":{"x":"a"},
                "appearance":{"rest_mode":"balão","mascot_opacity":9,"hide_in_fullscreen":false}}"#,
        )
        .unwrap();
        let s = load(&p);
        assert_eq!(s.output_device.as_deref(), Some("o"));
        assert_eq!(s.mascot_position, None);
        assert_eq!(s.appearance.rest_mode, RestMode::Capsule);
        assert_eq!(s.appearance.mascot_opacity, 1.0);
        assert!(!s.appearance.hide_in_fullscreen, "o campo bom vale");
        std::fs::write(&p, r#"{"appearance":7,"wake_display":false}"#).unwrap();
        let s = load(&p);
        assert_eq!(s.appearance, Appearance::default());
        assert!(!s.wake_display);
    }

    #[test]
    fn look_roundtrips_and_is_kept_by_audio_saves() {
        let p = tmp("look");
        let a = Settings {
            appearance: Appearance {
                rest_mode: RestMode::Mascot,
                mascot_opacity: 0.8,
                hide_in_fullscreen: false,
            },
            mascot_position: Some(Point { x: -40, y: 900 }),
            ..Settings::default()
        };
        save(&p, &a).unwrap();
        assert_eq!(load(&p), a);
        // O painel de áudio envia o objeto inteiro, com a aparência antiga ou sem ela.
        let from_audio: Settings = serde_json::from_str(r#"{"output_device":"o"}"#).unwrap();
        let merged = from_audio.keep_island(&a);
        assert_eq!(merged.output_device.as_deref(), Some("o"));
        assert_eq!(merged.appearance, a.appearance);
        assert_eq!(merged.mascot_position, a.mascot_position);
    }

    #[test]
    fn screen_vision_is_opt_in() {
        let p = tmp("vision");
        std::fs::write(&p, "{}").unwrap();
        assert!(!load(&p).screen_vision, "arquivo antigo: desligada");
        std::fs::write(&p, r#"{"screen_vision":true}"#).unwrap();
        assert!(load(&p).screen_vision);
    }

    #[test]
    fn wake_display_can_be_turned_off() {
        let p = tmp("wake");
        std::fs::write(&p, r#"{"wake_display":false}"#).unwrap();
        assert!(!load(&p).wake_display);
    }

    #[test]
    fn roundtrip_overwrites_atomically() {
        let p = tmp("roundtrip");
        let a = Settings {
            output_device: Some("a".into()),
            ..Settings::default()
        };
        save(&p, &a).unwrap();
        assert_eq!(load(&p), a);
        let b = Settings {
            input_device: Some("m".into()),
            wake_display: false,
            ..Settings::default()
        };
        save(&p, &b).unwrap();
        assert_eq!(load(&p), b);
        assert!(
            !p.with_extension("json.tmp").exists(),
            "sem temporário sobrando"
        );
        let raw = std::fs::read_to_string(&p).unwrap();
        assert!(
            raw.contains("\"output_device\": null"),
            "null explícito: {raw}"
        );
    }

    #[test]
    fn blank_ids_become_default() {
        let s = Settings {
            output_device: Some("  ".into()),
            input_device: Some("x".into()),
            ..Settings::default()
        }
        .normalized();
        assert_eq!(s.output_device, None);
        assert_eq!(s.input_device.as_deref(), Some("x"));
    }
}
