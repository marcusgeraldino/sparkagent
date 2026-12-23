//! Configurações do usuário em `%APPDATA%\com.spark.assistant\settings.json` (separado do
//! `config.json` do motor). Escrita atômica; arquivo ausente ou corrompido = valores padrão.

use crate::island::{Appearance, Point};
use serde::{Deserialize, Serialize};
use spark_engine::Provider;
use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EngineSettings {
    pub provider: Provider,
    pub models: BTreeMap<Provider, String>,
}

impl Default for EngineSettings {
    fn default() -> Self {
        Self {
            provider: Provider::Claude,
            models: BTreeMap::new(),
        }
    }
}

pub fn valid_model(model: &str) -> bool {
    !model.trim_start().starts_with('-')
        && !model.chars().any(char::is_control)
        && model.chars().count() <= 200
}

impl EngineSettings {
    fn lenient<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(d)?;
        let mut choice = Self::default();
        if let Some(provider) = value["provider"].as_str().and_then(Provider::from_id) {
            choice.provider = provider;
        }
        for provider in Provider::ALL {
            if let Some(model) = value["models"][provider.id()]
                .as_str()
                .filter(|s| valid_model(s))
            {
                choice.models.insert(provider, model.trim().into());
            }
        }
        Ok(choice)
    }

    pub fn model(&self, provider: Provider, claude_model: &str) -> String {
        self.models.get(&provider).cloned().unwrap_or_else(|| {
            if provider == Provider::Claude && valid_model(claude_model) {
                claude_model.to_owned()
            } else {
                provider.default_model().to_owned()
            }
        })
    }
}

/// `null` = acompanhar o dispositivo padrão do Windows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    #[serde(deserialize_with = "EngineSettings::lenient")]
    pub engine: EngineSettings,
    pub output_device: Option<String>,
    pub input_device: Option<String>,
    /// Voz do Spark (id em `spark_models::VOICES`); `null` ou desconhecida = a padrão.
    pub voice: Option<String>,
    /// Atalho global ("control+Space"); `null` ou inválido = Ctrl+Espaço (ver `shortcut.rs`).
    pub hotkey: Option<String>,
    /// Acordar o monitor quando o usuário chama o Spark (o som pode sair pelo monitor, que some do
    /// Windows quando dorme). Padrão: ligado; arquivos antigos sem o campo ficam ligados.
    pub wake_display: bool,
    /// Visão da tela: guardar os últimos segundos na memória e permitir o `ver_tela`. Padrão: desligado
    /// (quem só atualiza o Spark não passa a ter a tela capturada sem escolher).
    pub screen_vision: bool,
    /// Memória entre conversas (`memory.rs`). Padrão: ligada; desligar não apaga os fatos.
    pub memory: bool,
    /// Histórico das conversas (`history.rs`). Padrão: desligado; desligar não apaga o que já foi guardado.
    pub history: bool,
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
            engine: EngineSettings::default(),
            output_device: None,
            input_device: None,
            voice: None,
            hotkey: None,
            wake_display: true,
            screen_vision: false,
            memory: true,
            history: false,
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

    /// Id do modelo da voz em uso.
    pub fn voice_id(&self) -> &'static str {
        self.voice
            .as_deref()
            .and_then(spark_models::voice)
            .map_or(spark_models::DEFAULT_VOICE, |v| v.id)
    }
}

/// Campo presente no JSON (mesmo `null`) vira `Some`; ausente fica `None`.
fn present<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(d).map(Some)
}

/// O que `set_settings` recebe: só o que muda. O motor, as opções de atualização, a voz, o atalho, a aparência e a posição
/// do mascote têm comandos próprios e são ignoradas aqui, mesmo se vierem.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct SettingsPatch {
    /// `Some(None)` = `null` = padrão do Windows.
    #[serde(deserialize_with = "present")]
    pub output_device: Option<Option<String>>,
    #[serde(deserialize_with = "present")]
    pub input_device: Option<Option<String>>,
    pub wake_display: Option<bool>,
    pub screen_vision: Option<bool>,
    pub memory: Option<bool>,
    pub history: Option<bool>,
}

impl SettingsPatch {
    /// Id vazio/só espaços vira `null` (padrão do Windows).
    pub fn normalized(mut self) -> Self {
        for d in [&mut self.output_device, &mut self.input_device]
            .into_iter()
            .flatten()
        {
            if d.as_deref().is_some_and(|s| s.trim().is_empty()) {
                *d = None;
            }
        }
        self
    }

    pub fn apply(&self, current: &Settings) -> Settings {
        let mut new = current.clone();
        if let Some(d) = &self.output_device {
            new.output_device = d.clone();
        }
        if let Some(d) = &self.input_device {
            new.input_device = d.clone();
        }
        new.wake_display = self.wake_display.unwrap_or(new.wake_display);
        new.screen_vision = self.screen_vision.unwrap_or(new.screen_vision);
        new.memory = self.memory.unwrap_or(new.memory);
        new.history = self.history.unwrap_or(new.history);
        new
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

pub fn save(path: &Path, settings: &Settings) -> Result<(), String> {
    let json = serde_json::to_string_pretty(settings).map_err(|e| e.to_string())?;
    write_atomic(path, &json).map_err(|e| format!("não foi possível salvar as configurações: {e}"))
}

/// Grava de forma atômica: escreve num temporário na mesma pasta, sincroniza e renomeia por cima.
pub fn write_atomic(path: &Path, json: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    let write = || -> std::io::Result<()> {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(json.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    };
    write().inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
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

    fn patch(json: &str) -> SettingsPatch {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn a_partial_patch_changes_only_what_it_carries() {
        let current = Settings {
            output_device: Some("o".into()),
            input_device: Some("m".into()),
            wake_display: false,
            screen_vision: true,
            ..Settings::default()
        };
        assert_eq!(patch("{}").apply(&current), current);
        let s = patch(r#"{"screen_vision":false}"#).apply(&current);
        assert!(!s.screen_vision && !s.wake_display);
        assert_eq!(s.output_device.as_deref(), Some("o"));
        // `null` e vazio em dispositivo = padrão do Windows; o outro fica.
        for json in [r#"{"output_device":null}"#, r#"{"output_device":"  "}"#] {
            let s = patch(json).normalized().apply(&current);
            assert_eq!(s.output_device, None, "{json}");
            assert_eq!(s.input_device.as_deref(), Some("m"));
            assert!(s.screen_vision);
        }
    }

    #[test]
    fn engine_roundtrip_and_patch() {
        let p = tmp("engine");
        let mut s = Settings::default();
        assert_eq!(s.engine.model(Provider::Claude, "sonnet"), "sonnet");
        s.engine.provider = Provider::Codex;
        s.engine.models.insert(Provider::Codex, "luna".into());
        s.engine.models.insert(Provider::Claude, String::new());
        save(&p, &s).unwrap();
        assert_eq!(load(&p), s);
        assert_eq!(s.engine.model(Provider::Claude, "sonnet"), "");
        assert_eq!(patch(r#"{"engine":{"provider":"claude"}}"#).apply(&s), s);
    }

    #[test]
    fn engine_ignores_only_invalid_values() {
        for raw in ["null", "42", r#"{"provider":"x","models":false}"#] {
            let s: Settings = serde_json::from_value(serde_json::json!({
                "wake_display": false, "engine": serde_json::from_str::<serde_json::Value>(raw).unwrap()
            })).unwrap();
            assert!(!s.wake_display);
            assert_eq!(s.engine, EngineSettings::default());
        }
        let s: Settings = serde_json::from_str(
            r#"{"engine":{"provider":4,"models":{
            "codex":"luna","claude":false,"opencode":"-x","outro":"x"}}}"#,
        )
        .unwrap();
        assert_eq!(s.engine.provider, Provider::Claude);
        assert_eq!(
            s.engine.models,
            BTreeMap::from([(Provider::Codex, "luna".into())])
        );
        assert!(valid_model(&"é".repeat(200)));
        for bad in [" --help", "-x", "a\nb", "abc\0", &"a".repeat(201)] {
            assert!(!valid_model(bad));
        }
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
        // Um envio do painel de áudio (mesmo com valores antigos) não desfaz as opções de atualização.
        let merged = patch(r#"{"output_device":"o","auto_update_check":true}"#).apply(&a);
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
                "appearance":{"theme":"roxo","rest_mode":"balão","mascot_opacity":9,"hide_in_fullscreen":false}}"#,
        )
        .unwrap();
        let s = load(&p);
        assert_eq!(s.output_device.as_deref(), Some("o"));
        assert_eq!(s.mascot_position, None);
        assert_eq!(s.appearance.theme, crate::island::Theme::System);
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
                theme: crate::island::Theme::Light,
                rest_mode: RestMode::Mascot,
                mascot_opacity: 0.8,
                hide_in_fullscreen: false,
            },
            mascot_position: Some(Point { x: -40, y: 900 }),
            ..Settings::default()
        };
        save(&p, &a).unwrap();
        assert_eq!(load(&p), a);
        // O painel de áudio não mexe na aparência, mesmo mandando uma antiga.
        let merged = patch(r#"{"output_device":"o","appearance":{"rest_mode":"line"}}"#).apply(&a);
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
    fn memory_is_on_until_turned_off() {
        let p = tmp("memory");
        std::fs::write(&p, "{}").unwrap();
        let s = load(&p);
        assert!(s.memory, "arquivo antigo: ligada");
        assert!(!s.history, "histórico: só se o usuário ligar");
        assert!(patch(r#"{"history":true}"#).apply(&s).history);
        let s = patch(r#"{"memory":false}"#).apply(&s);
        assert!(!s.memory && !patch("{}").apply(&s).memory);
    }

    #[test]
    fn unknown_or_missing_voice_is_the_default() {
        let p = tmp("voice");
        for json in [
            "{}",
            r#"{"voice":null}"#,
            r#"{"voice":"vad"}"#,
            r#"{"voice":"../x"}"#,
            r#"{"voice":"tts-pt-dii"}"#, // retirada
        ] {
            std::fs::write(&p, json).unwrap();
            assert_eq!(load(&p).voice_id(), spark_models::DEFAULT_VOICE, "{json}");
        }
        std::fs::write(&p, r#"{"voice":"tts-pt-jeff"}"#).unwrap();
        let s = load(&p);
        assert_eq!(s.voice_id(), "tts-pt-jeff");
        // O painel de áudio não muda a voz: ela tem comando próprio, que baixa antes.
        let merged = patch(r#"{"wake_display":false,"voice":"tts-pt"}"#).apply(&s);
        assert_eq!(merged.voice_id(), "tts-pt-jeff");
    }

    #[test]
    fn hotkey_roundtrips_and_is_kept_by_audio_saves() {
        let p = tmp("hotkey");
        std::fs::write(&p, "{}").unwrap();
        assert_eq!(load(&p).hotkey, None, "arquivo antigo: o padrão");
        let a = Settings {
            hotkey: Some("alt+KeyS".into()),
            ..Settings::default()
        };
        save(&p, &a).unwrap();
        assert_eq!(load(&p), a);
        let merged = patch(r#"{"wake_display":false,"hotkey":"F9"}"#).apply(&a);
        assert_eq!(merged.hotkey, a.hotkey);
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
