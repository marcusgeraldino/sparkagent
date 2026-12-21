//! Lógica pura (sem dependência do Windows): apelidos, validação de alvo e clamp.

/// Remove acentos comuns do PT-BR e converte para minúsculas.
pub fn normalizar(texto: &str) -> String {
    texto
        .trim()
        .chars()
        .flat_map(|c| c.to_lowercase())
        .map(|c| match c {
            'á' | 'à' | 'â' | 'ã' | 'ä' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'í' | 'ì' | 'î' | 'ï' => 'i',
            'ó' | 'ò' | 'ô' | 'õ' | 'ö' => 'o',
            'ú' | 'ù' | 'û' | 'ü' => 'u',
            'ç' => 'c',
            outro => outro,
        })
        .collect()
}

/// Destino de um apelido conhecido.
#[derive(Debug, Clone, PartialEq)]
pub enum Alvo {
    /// Executável fixo da tabela de apps conhecidos.
    App(&'static str),
    /// URL http/https com host, já normalizada.
    Url(String),
    /// URI `ms-settings:`.
    Configuracoes(String),
    /// Pasta existente em disco local.
    Pasta(String),
}

enum Destino {
    App(&'static str),
    Url(&'static str),
    Config(&'static str),
}

/// Apelidos (já normalizados) → destino. Única fonte de executáveis permitidos.
const APELIDOS: &[(&str, Destino)] = &[
    ("calculadora", Destino::App("calc.exe")),
    ("calc", Destino::App("calc.exe")),
    ("bloco de notas", Destino::App("notepad.exe")),
    ("notepad", Destino::App("notepad.exe")),
    ("explorador", Destino::App("explorer.exe")),
    ("explorador de arquivos", Destino::App("explorer.exe")),
    ("arquivos", Destino::App("explorer.exe")),
    ("explorer", Destino::App("explorer.exe")),
    ("navegador", Destino::Url("https://www.google.com/")),
    ("browser", Destino::Url("https://www.google.com/")),
    ("configuracoes", Destino::Config("ms-settings:")),
    ("configuracao", Destino::Config("ms-settings:")),
    ("ajustes", Destino::Config("ms-settings:")),
    ("settings", Destino::Config("ms-settings:")),
    ("paint", Destino::App("mspaint.exe")),
    ("terminal", Destino::App("wt.exe")),
    ("gerenciador de tarefas", Destino::App("taskmgr.exe")),
];

const MSG_POLITICA: &str = "Só abro: apps conhecidos (calculadora, bloco de notas, explorador, navegador, \
configurações, paint, terminal, gerenciador de tarefas), URLs http/https, ms-settings: e pastas \
existentes do disco local. Arquivos, executáveis, scripts, atalhos, caminhos de rede e outros \
protocolos não são permitidos.";

/// Classifica o alvo pela lista de permissões. `eh_pasta` diz se um caminho é pasta existente.
pub fn classificar(alvo: &str, eh_pasta: impl Fn(&str) -> bool) -> Result<Alvo, String> {
    let alvo = alvo.trim();
    if alvo.is_empty() {
        return Err("O alvo está vazio. Diga o que abrir (app conhecido, URL ou pasta).".into());
    }
    if alvo.chars().any(char::is_control) {
        return Err("Alvo rejeitado: contém caracteres de controle ou quebra de linha.".into());
    }

    let chave = normalizar(alvo);
    if let Some((_, d)) = APELIDOS.iter().find(|(a, _)| *a == chave) {
        return Ok(match d {
            Destino::App(e) => Alvo::App(e),
            Destino::Url(u) => Alvo::Url((*u).to_string()),
            Destino::Config(c) => Alvo::Configuracoes((*c).to_string()),
        });
    }

    if chave.starts_with("ms-settings:") {
        let ok = chave
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '-' | '_' | '.'));
        return if ok {
            Ok(Alvo::Configuracoes(chave))
        } else {
            Err("URI ms-settings: inválida.".into())
        };
    }

    // Esquema de URI (mais de 1 letra, para não confundir com "C:").
    if let Some(pos) = alvo.find(':') {
        let esquema = &alvo[..pos];
        let parece_esquema = esquema.len() > 1
            && esquema.starts_with(|c: char| c.is_ascii_alphabetic())
            && esquema
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
        if parece_esquema {
            let esq = esquema.to_ascii_lowercase();
            if esq != "http" && esq != "https" {
                return Err(format!("Protocolo '{esq}:' não permitido. {MSG_POLITICA}"));
            }
            let u = url::Url::parse(alvo).map_err(|e| format!("URL inválida: {e}."))?;
            if u.host_str().is_none_or(str::is_empty) {
                return Err("URL inválida: sem host.".into());
            }
            return Ok(Alvo::Url(u.to_string()));
        }
    }

    // Caminho: UNC / dispositivo / relativo são rejeitados.
    if alvo.starts_with("\\\\") || alvo.starts_with("//") {
        return Err("Caminhos de rede (UNC) e de dispositivo não são permitidos.".into());
    }
    let b = alvo.as_bytes();
    let absoluto =
        b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/');
    if !absoluto || alvo.contains('"') {
        return Err(format!("Alvo não reconhecido. {MSG_POLITICA}"));
    }
    if eh_pasta(alvo) {
        Ok(Alvo::Pasta(alvo.to_string()))
    } else {
        Err(format!(
            "'{alvo}' não é uma pasta existente. {MSG_POLITICA}"
        ))
    }
}

/// Nome em português, com artigo, de um executável da tabela de apps conhecidos.
pub fn nome_amigavel(exe: &str) -> Option<&'static str> {
    Some(match exe {
        "calc.exe" => "a Calculadora",
        "notepad.exe" => "o Bloco de Notas",
        "explorer.exe" => "o Explorador de Arquivos",
        "mspaint.exe" => "o Paint",
        "wt.exe" => "o Terminal",
        "taskmgr.exe" => "o Gerenciador de Tarefas",
        _ => return None,
    })
}

/// Texto curto para a resposta ao modelo.
pub fn descrever_alvo(alvo: &Alvo) -> String {
    match alvo {
        Alvo::App(e) => format!("'{e}'"),
        Alvo::Url(a) | Alvo::Configuracoes(a) | Alvo::Pasta(a) => format!("'{a}'"),
    }
}

/// Argumento entre aspas seguindo as regras de CommandLineToArgvW.
fn entre_aspas(arg: &str) -> String {
    let mut s = String::from("\"");
    let mut barras = 0usize;
    for c in arg.chars() {
        match c {
            '\\' => barras += 1,
            '"' => {
                s.push_str(&"\\".repeat(barras + 1)); // barras pendentes + escape da aspa
                barras = 0;
            }
            _ => barras = 0,
        }
        s.push(c);
    }
    s.push_str(&"\\".repeat(barras)); // dobra barras finais antes da aspa de fechamento
    s.push('"');
    s
}

/// Executável (nome da tabela) e argumento (já entre aspas) a iniciar para o alvo.
/// URLs/pastas/ms-settings vão para o explorer.exe, que delega ao shell em execução
/// (o app aberto não é filho do spark-mcp).
pub fn comando(alvo: &Alvo) -> (&'static str, Option<String>) {
    match alvo {
        Alvo::App(exe) => (exe, None),
        Alvo::Url(a) | Alvo::Configuracoes(a) | Alvo::Pasta(a) => {
            ("explorer.exe", Some(entre_aspas(a)))
        }
    }
}

/// Mensagem amigável para falhas de áudio conhecidas (HRESULT).
pub fn mensagem_audio(hresult: u32, detalhe: &str) -> String {
    if hresult == 0x8007_0490 {
        "Nenhuma saída de áudio ativa no momento.".to_string()
    } else {
        format!("Erro de áudio do Windows: {detalhe}")
    }
}

/// Limita o nível de volume a 0..=100.
pub fn clamp_nivel(nivel: i64) -> u8 {
    nivel.clamp(0, 100) as u8
}

/// Converte 0..=100 para escalar 0.0..=1.0.
pub fn nivel_para_escalar(nivel: u8) -> f32 {
    f32::from(nivel.min(100)) / 100.0
}

/// Converte escalar 0.0..=1.0 para 0..=100 (arredondado).
pub fn escalar_para_nivel(escalar: f32) -> u8 {
    (escalar.clamp(0.0, 1.0) * 100.0).round() as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normaliza_acentos_e_caixa() {
        assert_eq!(normalizar("  Configurações "), "configuracoes");
        assert_eq!(normalizar("CALCULADORA"), "calculadora");
    }

    fn nenhuma(_: &str) -> bool {
        false
    }
    fn todas(_: &str) -> bool {
        true
    }

    #[test]
    fn apelidos_resolvem() {
        assert_eq!(
            classificar("Calculadora", nenhuma),
            Ok(Alvo::App("calc.exe"))
        );
        assert_eq!(
            classificar("Bloco de Notas", nenhuma),
            Ok(Alvo::App("notepad.exe"))
        );
        assert_eq!(
            classificar(" paint ", nenhuma),
            Ok(Alvo::App("mspaint.exe"))
        );
        assert_eq!(classificar("terminal", nenhuma), Ok(Alvo::App("wt.exe")));
        assert_eq!(
            classificar("configurações", nenhuma),
            Ok(Alvo::Configuracoes("ms-settings:".into()))
        );
    }

    #[test]
    fn navegador_abre_pagina_valida() {
        match classificar("Navegador", nenhuma).unwrap() {
            Alvo::Url(u) => assert!(url::Url::parse(&u).unwrap().host_str().is_some(), "{u}"),
            outro => panic!("{outro:?}"),
        }
    }

    #[test]
    fn urls_http_aceitas() {
        let r = classificar("https://exemplo.com/a?x=1&y=2#f", nenhuma).unwrap();
        assert_eq!(r, Alvo::Url("https://exemplo.com/a?x=1&y=2#f".into()));
        assert!(matches!(
            classificar("HTTP://exemplo.com", nenhuma),
            Ok(Alvo::Url(_))
        ));
    }

    #[test]
    fn ms_settings_aceito() {
        assert_eq!(
            classificar("ms-settings:bluetooth", nenhuma),
            Ok(Alvo::Configuracoes("ms-settings:bluetooth".into()))
        );
        assert!(classificar("ms-settings:a&calc", nenhuma).is_err());
    }

    #[test]
    fn pasta_existente_aceita_e_inexistente_rejeitada() {
        assert_eq!(
            classificar("C:\\Users", todas),
            Ok(Alvo::Pasta("C:\\Users".into()))
        );
        assert!(classificar("C:\\Users", nenhuma).is_err());
    }

    #[test]
    fn rejeita_vetores() {
        let ruins = [
            "",
            "   ",
            "a\nb",
            "C:\\Windows\\System32\\calc.exe", // exe por caminho absoluto (não é pasta)
            "calc.exe",
            "cmd /c calc",
            "powershell",
            "script.ps1",
            "atalho.lnk",
            "\\\\servidor\\share\\x",
            "\\\\?\\C:\\Windows",
            "//servidor/share",
            "javascript:alert(1)",
            "file:///C:/Windows/System32/calc.exe",
            "file://servidor/x.exe",
            "ftp://exemplo.com/a",
            "vbscript:msgbox(1)",
            "https://",
            "relativo\\pasta",
            "C:\\a\"b",
        ];
        for r in ruins {
            assert!(classificar(r, nenhuma).is_err(), "deveria rejeitar {r:?}");
        }
        // mesmo que "exista", UNC e esquemas continuam rejeitados
        for r in ["\\\\srv\\x", "file:///C:/", "javascript:1"] {
            assert!(classificar(r, todas).is_err(), "{r:?}");
        }
    }

    #[test]
    fn comandos() {
        assert_eq!(comando(&Alvo::App("calc.exe")), ("calc.exe", None));
        assert_eq!(
            comando(&Alvo::Url("https://a.com/?x=1&y=2".into())),
            ("explorer.exe", Some("\"https://a.com/?x=1&y=2\"".into()))
        );
        assert_eq!(
            comando(&Alvo::Pasta("C:\\Users\\".into())),
            ("explorer.exe", Some("\"C:\\Users\\\\\"".into()))
        );
    }

    #[test]
    fn audio_sem_saida() {
        assert_eq!(
            mensagem_audio(0x8007_0490, "x"),
            "Nenhuma saída de áudio ativa no momento."
        );
        assert!(mensagem_audio(0x8000_4005, "falha").contains("falha"));
    }

    #[test]
    fn clamp_e_conversoes() {
        assert_eq!(clamp_nivel(-5), 0);
        assert_eq!(clamp_nivel(250), 100);
        assert_eq!(clamp_nivel(42), 42);
        assert_eq!(nivel_para_escalar(50), 0.5);
        assert_eq!(escalar_para_nivel(0.337), 34);
        assert_eq!(escalar_para_nivel(2.0), 100);
    }
}
