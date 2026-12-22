//! Cliente do canal de confirmação com o núcleo do Spark (pipe nomeado, JSON por linha).
//!
//! Ações sensíveis só executam depois de o núcleo aprovar. É **fail-closed**: sem as variáveis de
//! ambiente, com o pipe indisponível, com erro ou depois de `TIMEOUT`, a ação NÃO é executada.
//! `alvo` e `descricao` nascem do alvo já classificado (nunca de texto livre do modelo) e passam por
//! [`sanitizar`] antes de sair daqui.

use crate::logic::Alvo;
use serde::{Deserialize, Serialize};
use std::time::Duration;

pub const ENV_PIPE: &str = "SPARK_CONFIRM_PIPE";
pub const ENV_TOKEN: &str = "SPARK_CONFIRM_TOKEN";
/// PID do núcleo do Spark: quem serve o pipe tem de ser esse processo.
pub const ENV_PID: &str = "SPARK_CONFIRM_PID";
/// Prazo total (conexão + decisão do usuário). O núcleo decide em até 30 s.
pub const TIMEOUT: Duration = Duration::from_secs(35);
/// Tamanho máximo (em caracteres) de `alvo` e `descricao`.
pub const MAX_TEXTO: usize = 300;
/// Limite da linha de resposta lida do núcleo.
/// (o `ver_tela` traz até 5 JPEGs em base64).
const MAX_RESPOSTA: u64 = 16 * 1024 * 1024;
const PREFIXO_PIPE: &str = r"\\.\pipe\";

pub const MSG_RECUSADO: &str =
    "O usuário recusou esta ação. Não tente novamente; diga em poucas palavras que não foi feito.";
pub const MSG_NAO_CONFIRMADO: &str = "A ação não foi confirmada e não foi executada.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Acao {
    AbrirUrl,
    AbrirApp,
    AbrirPasta,
    AbrirConfiguracoes,
    DefinirVolume,
    VerTela,
    Lembrar,
    Esquecer,
    BuscarConversas,
}

/// O que será confirmado: já sanitizado e limitado.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Confirmacao {
    pub acao: Acao,
    pub alvo: String,
    pub descricao: String,
    /// Argumentos crus recebidos na chamada MCP (o núcleo os casa com o `tool_use` do stdout).
    pub entrada: serde_json::Value,
}

impl Confirmacao {
    fn nova(acao: Acao, alvo: &str, descricao: &str, entrada: serde_json::Value) -> Self {
        Self {
            acao,
            alvo: sanitizar(alvo),
            descricao: sanitizar(descricao),
            entrada,
        }
    }

    /// Confirmação de um alvo de `abrir_app` já classificado.
    pub fn de_alvo(alvo: &Alvo, entrada: serde_json::Value) -> Self {
        match alvo {
            Alvo::Url(u) => {
                let host = url::Url::parse(u)
                    .ok()
                    .and_then(|p| p.host_str().map(str::to_owned))
                    .unwrap_or_default();
                Self::nova(
                    Acao::AbrirUrl,
                    &format!("{host} — {u}"),
                    &format!("Abrir o site {host}?"),
                    entrada,
                )
            }
            Alvo::App(e) => {
                let quem = crate::logic::nome_amigavel(e)
                    .map_or_else(|| format!("o programa {e}"), str::to_owned);
                Self::nova(Acao::AbrirApp, e, &format!("Abrir {quem}?"), entrada)
            }
            Alvo::Pasta(p) => {
                Self::nova(Acao::AbrirPasta, p, &format!("Abrir a pasta {p}?"), entrada)
            }
            Alvo::Configuracoes(c) => Self::nova(
                Acao::AbrirConfiguracoes,
                c,
                "Abrir as configurações do Windows?",
                entrada,
            ),
        }
    }

    /// Confirmação de `ver_tela` (`segundos` já limitado a 0–10).
    pub fn de_tela(segundos: u8, entrada: serde_json::Value) -> Self {
        let alvo = if segundos == 0 {
            "a tela agora".to_owned()
        } else {
            format!("a tela agora e os últimos {segundos} s antes da pergunta")
        };
        Self::nova(Acao::VerTela, &alvo, "Ver a sua tela?", entrada)
    }

    /// Pedido de `lembrar` ou `esquecer`. O núcleo tira da `entrada` o que mostra ao usuário.
    pub fn de_memoria(acao: Acao, entrada: serde_json::Value) -> Self {
        Self::nova(acao, "memória", "Mudar a memória?", entrada)
    }

    /// Pedido de `buscar_conversas`: idem.
    pub fn de_busca(entrada: serde_json::Value) -> Self {
        Self::nova(
            Acao::BuscarConversas,
            "histórico",
            "Procurar nas conversas antigas?",
            entrada,
        )
    }

    /// Confirmação de `definir_volume` (nível já limitado a 0–100).
    pub fn de_volume(nivel: Option<u8>, mudo: Option<bool>, entrada: serde_json::Value) -> Self {
        let mut partes = Vec::new();
        if let Some(n) = nivel {
            partes.push(format!("volume {n}%"));
        }
        match mudo {
            Some(true) => partes.push("silenciar".to_owned()),
            Some(false) => partes.push("reativar o som".to_owned()),
            None => {}
        }
        let alvo = partes.join(", ");
        let descricao = match (nivel, mudo) {
            (Some(n), None) => format!("Definir o volume para {n}%?"),
            (None, Some(true)) => "Silenciar o som?".to_owned(),
            (None, Some(false)) => "Reativar o som?".to_owned(),
            (Some(n), Some(true)) => format!("Definir o volume para {n}% e silenciar?"),
            (Some(n), Some(false)) => format!("Definir o volume para {n}% e reativar o som?"),
            (None, None) => "Alterar o volume?".to_owned(),
        };
        Self::nova(Acao::DefinirVolume, &alvo, &descricao, entrada)
    }
}

/// Remove caracteres de controle e de formatação bidirecional/invisíveis e limita o tamanho.
pub fn sanitizar(texto: &str) -> String {
    let limpo: String = texto
        .chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(*c,
                    '\u{200B}'..='\u{200F}'
                    | '\u{2028}'..='\u{202E}'
                    | '\u{2060}'..='\u{2069}'
                    | '\u{061C}'
                    | '\u{FEFF}')
        })
        .collect();
    let limpo = limpo.trim();
    if limpo.chars().count() <= MAX_TEXTO {
        limpo.to_owned()
    } else {
        let mut s: String = limpo.chars().take(MAX_TEXTO - 1).collect();
        s.push('…');
        s
    }
}

#[derive(Serialize)]
struct Pedido<'a> {
    token: &'a str,
    acao: Acao,
    alvo: &'a str,
    descricao: &'a str,
    entrada: &'a serde_json::Value,
}

#[derive(Deserialize)]
struct Resposta {
    aprovado: bool,
    #[serde(default)]
    motivo: Option<String>,
    #[serde(default)]
    imagens: Vec<Quadro>,
    #[serde(default)]
    texto: Option<String>,
    #[serde(default)]
    erro: Option<String>,
}

/// O que o núcleo devolve junto com a aprovação.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Aprovado {
    /// Só no `ver_tela`.
    pub imagens: Vec<Quadro>,
    /// Só na memória e no histórico: o resultado, para o modelo.
    pub texto: Option<String>,
}

/// Quadro da tela capturado pelo núcleo.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Quadro {
    pub rotulo: String,
    /// JPEG em base64.
    pub dados: String,
}

/// Linha JSON do pedido (com `\n`).
fn linha_pedido(token: &str, c: &Confirmacao) -> String {
    let mut l = serde_json::to_string(&Pedido {
        token,
        acao: c.acao,
        alvo: &c.alvo,
        descricao: &c.descricao,
        entrada: &c.entrada,
    })
    .unwrap_or_default();
    l.push('\n');
    l
}

/// Traduz a resposta do núcleo: `Ok` só se `aprovado` for `true`; o resto vira a mensagem ao modelo.
fn interpretar(resposta: &str) -> Result<Aprovado, String> {
    let r: Resposta =
        serde_json::from_str(resposta.trim()).map_err(|_| MSG_NAO_CONFIRMADO.to_owned())?;
    if let Some(e) = r.erro {
        return Err(e);
    }
    if r.aprovado {
        return Ok(Aprovado {
            imagens: r.imagens,
            texto: r.texto,
        });
    }
    Err(match r.motivo.as_deref() {
        Some("usuario") => MSG_RECUSADO,
        _ => MSG_NAO_CONFIRMADO,
    }
    .to_owned())
}

/// Pede permissão ao núcleo usando o ambiente do processo. Sem canal configurado, nega.
pub async fn pedir(c: &Confirmacao) -> Result<Aprovado, String> {
    let (Some(pipe), Some(token), Some(pid)) = (
        std::env::var(ENV_PIPE).ok().filter(|v| !v.is_empty()),
        std::env::var(ENV_TOKEN).ok().filter(|v| !v.is_empty()),
        std::env::var(ENV_PID)
            .ok()
            .and_then(|v| v.trim().parse::<u32>().ok()),
    ) else {
        return Err(format!(
            "{MSG_NAO_CONFIRMADO} (canal de confirmação indisponível)"
        ));
    };
    pedir_em(&pipe, &token, pid, c, TIMEOUT).await
}

/// O processo que serve o pipe é o esperado? (Outro processo do mesmo usuário pode criar instâncias
/// extras do mesmo nome; `FIRST_PIPE_INSTANCE` só protege a primeira.)
pub fn servidor_confere(esperado: u32, servidor: u32) -> bool {
    esperado != 0 && esperado == servidor
}

/// Como [`pedir`], com pipe, token e prazo explícitos (testável).
pub async fn pedir_em(
    pipe: &str,
    token: &str,
    pid_esperado: u32,
    c: &Confirmacao,
    prazo: Duration,
) -> Result<Aprovado, String> {
    if !pipe.starts_with(PREFIXO_PIPE) || pipe.len() <= PREFIXO_PIPE.len() {
        return Err(format!("{MSG_NAO_CONFIRMADO} (canal inválido)"));
    }
    let linha = linha_pedido(token, c);
    match tokio::time::timeout(prazo, trocar(pipe, pid_esperado, &linha)).await {
        Ok(Ok(resposta)) => interpretar(&resposta),
        Ok(Err(e)) => {
            eprintln!("spark-mcp: confirmação falhou: {e}");
            Err(MSG_NAO_CONFIRMADO.to_owned())
        }
        Err(_) => Err(MSG_NAO_CONFIRMADO.to_owned()),
    }
}

#[cfg(windows)]
async fn trocar(pipe: &str, pid_esperado: u32, linha: &str) -> Result<String, String> {
    use std::os::windows::io::AsRawHandle;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::windows::named_pipe::ClientOptions;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Pipes::GetNamedPipeServerProcessId;

    /// ERROR_PIPE_BUSY: todas as instâncias estão ocupadas; tenta de novo.
    const PIPE_OCUPADO: i32 = 231;
    let mut cliente = loop {
        match ClientOptions::new().open(pipe) {
            Ok(c) => break c,
            Err(e) if e.raw_os_error() == Some(PIPE_OCUPADO) => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(e) => return Err(format!("não abriu o pipe: {e}")),
        }
    };
    // Antes de enviar o token: confere QUEM está do outro lado.
    let mut pid_servidor = 0u32;
    // SAFETY: o handle pertence a `cliente`, vivo durante a chamada; `pid_servidor` é um u32 válido.
    unsafe {
        GetNamedPipeServerProcessId(HANDLE(cliente.as_raw_handle()), &mut pid_servidor)
            .map_err(|e| format!("não consegui identificar o servidor do pipe: {e}"))?;
    }
    if !servidor_confere(pid_esperado, pid_servidor) {
        return Err(format!(
            "o pipe é servido por outro processo (PID {pid_servidor}, esperado {pid_esperado})"
        ));
    }
    cliente
        .write_all(linha.as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    cliente.flush().await.map_err(|e| e.to_string())?;
    let mut leitor = BufReader::new(cliente.take(MAX_RESPOSTA));
    let mut resposta = String::new();
    leitor
        .read_line(&mut resposta)
        .await
        .map_err(|e| e.to_string())?;
    if resposta.is_empty() {
        return Err("o núcleo fechou o canal sem responder".into());
    }
    Ok(resposta)
}

#[cfg(not(windows))]
async fn trocar(_pipe: &str, _pid: u32, _linha: &str) -> Result<String, String> {
    let _ = MAX_RESPOSTA;
    Err("canal de confirmação só existe no Windows".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitiza_controle_e_bidi() {
        let sujo = "exemplo\u{202E}moc.\n.com\u{2066}\t\u{0}x\u{200B}";
        let l = sanitizar(sujo);
        assert_eq!(l, "exemplomoc..comx");
        assert!(!l.chars().any(|c| c.is_control()));
    }

    #[test]
    fn limita_o_tamanho() {
        let longo = "a".repeat(1000);
        let l = sanitizar(&longo);
        assert_eq!(l.chars().count(), MAX_TEXTO);
        assert!(l.ends_with('…'));
        assert_eq!(sanitizar("  curto  "), "curto");
    }

    #[test]
    fn url_mostra_host_e_url_completa() {
        let a = crate::logic::classificar("https://Exemplo.com/x?y=1", |_| false).unwrap();
        let c = Confirmacao::de_alvo(&a, Default::default());
        assert_eq!(c.acao, Acao::AbrirUrl);
        assert_eq!(c.alvo, "exemplo.com — https://exemplo.com/x?y=1");
        assert_eq!(c.descricao, "Abrir o site exemplo.com?");
    }

    #[test]
    fn url_idn_mostra_punycode() {
        let a = crate::logic::classificar("https://аpple.com/", |_| false).unwrap();
        let c = Confirmacao::de_alvo(&a, Default::default());
        assert!(c.descricao.contains("xn--"), "{}", c.descricao);
    }

    #[test]
    fn demais_alvos() {
        let c = Confirmacao::de_alvo(&Alvo::App("calc.exe"), Default::default());
        assert_eq!((c.acao, c.alvo.as_str()), (Acao::AbrirApp, "calc.exe"));
        assert_eq!(c.descricao, "Abrir a Calculadora?");
        let c = Confirmacao::de_alvo(&Alvo::App("taskmgr.exe"), Default::default());
        assert_eq!(c.descricao, "Abrir o Gerenciador de Tarefas?");
        let c = Confirmacao::de_alvo(&Alvo::App("desconhecido.exe"), Default::default());
        assert_eq!(c.descricao, "Abrir o programa desconhecido.exe?");
        let c = Confirmacao::de_alvo(&Alvo::Pasta("C:\\Users\\x".into()), Default::default());
        assert_eq!(c.acao, Acao::AbrirPasta);
        assert_eq!(c.descricao, "Abrir a pasta C:\\Users\\x?");
        let c = Confirmacao::de_alvo(
            &Alvo::Configuracoes("ms-settings:bluetooth".into()),
            Default::default(),
        );
        assert_eq!(c.acao, Acao::AbrirConfiguracoes);
        assert_eq!(c.alvo, "ms-settings:bluetooth");
    }

    #[test]
    fn volume() {
        let c = Confirmacao::de_volume(Some(30), None, Default::default());
        assert_eq!(c.descricao, "Definir o volume para 30%?");
        assert_eq!(
            Confirmacao::de_volume(None, Some(true), Default::default()).descricao,
            "Silenciar o som?"
        );
        assert_eq!(
            Confirmacao::de_volume(Some(0), Some(false), Default::default()).acao,
            Acao::DefinirVolume
        );
    }

    #[test]
    fn pedido_serializa_como_esperado() {
        let c = Confirmacao::de_volume(Some(10), None, Default::default());
        let l = linha_pedido("tok", &c);
        assert!(l.ends_with('\n'));
        let v: serde_json::Value = serde_json::from_str(l.trim()).unwrap();
        assert_eq!(v["token"], "tok");
        assert_eq!(v["acao"], "definir_volume");
        assert_eq!(v["alvo"], "volume 10%");
        assert!(v.get("entrada").is_some(), "{v}");
    }

    #[test]
    fn interpreta_respostas() {
        assert!(interpretar(r#"{"aprovado":true}"#).is_ok());
        assert_eq!(
            interpretar(r#"{"aprovado":false,"motivo":"usuario"}"#),
            Err(MSG_RECUSADO.to_owned())
        );
        for m in ["tempo", "cancelado", "sem_turno", "invalido"] {
            assert_eq!(
                interpretar(&format!(r#"{{"aprovado":false,"motivo":"{m}"}}"#)),
                Err(MSG_NAO_CONFIRMADO.to_owned())
            );
        }
        // `ver_tela`: imagens na aprovação; `erro` nunca vira aprovação
        let q = interpretar(r#"{"aprovado":true,"imagens":[{"rotulo":"r","dados":"ZA=="}]}"#);
        assert_eq!(q.unwrap().imagens[0].dados, "ZA==");
        assert_eq!(
            interpretar(r#"{"aprovado":true,"erro":"desligada"}"#),
            Err("desligada".to_owned())
        );
        let m = interpretar(r#"{"aprovado":true,"texto":"Guardado."}"#).unwrap();
        assert_eq!(m.texto.as_deref(), Some("Guardado."));
        // lixo ou resposta sem `aprovado` nunca aprova
        assert!(interpretar("").is_err());
        assert!(interpretar("{}").is_err());
        assert!(interpretar(r#"{"aprovado":"true"}"#).is_err());
    }

    #[tokio::test]
    async fn sem_ambiente_nega() {
        // Os testes não definem as variáveis; `pedir` precisa falhar fechado.
        if std::env::var(ENV_PIPE).is_ok() {
            return;
        }
        let c = Confirmacao::de_volume(Some(10), None, Default::default());
        assert!(pedir(&c).await.is_err());
    }

    #[tokio::test]
    async fn pipe_invalido_nega() {
        let c = Confirmacao::de_volume(Some(10), None, Default::default());
        assert!(
            pedir_em("C:\\arquivo", "t", 1, &c, Duration::from_secs(1))
                .await
                .is_err()
        );
        assert!(
            pedir_em(
                r"\\.\pipe\spark-inexistente-xyz",
                "t",
                std::process::id(),
                &c,
                Duration::from_secs(1)
            )
            .await
            .is_err()
        );
    }

    #[cfg(windows)]
    async fn servidor_falso(
        nome: String,
        resposta: &'static str,
    ) -> tokio::task::JoinHandle<String> {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::windows::named_pipe::ServerOptions;
        let srv = ServerOptions::new()
            .first_pipe_instance(true)
            .create(&nome)
            .unwrap();
        tokio::spawn(async move {
            srv.connect().await.unwrap();
            let mut r = BufReader::new(srv);
            let mut linha = String::new();
            r.read_line(&mut linha).await.unwrap();
            r.get_mut().write_all(resposta.as_bytes()).await.unwrap();
            r.get_mut().flush().await.unwrap();
            linha
        })
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn pipe_real_aprova_e_recusa() {
        let c = Confirmacao::de_volume(Some(10), None, Default::default());
        let nome = format!(r"\\.\pipe\spark-confirm-teste-{}", std::process::id());
        let h = servidor_falso(nome.clone(), "{\"aprovado\":true}\n").await;
        assert!(
            pedir_em(&nome, "tk", std::process::id(), &c, Duration::from_secs(5))
                .await
                .is_ok()
        );
        let recebido = h.await.unwrap();
        assert!(recebido.contains("\"token\":\"tk\""), "{recebido}");

        let nome = format!(r"\\.\pipe\spark-confirm-teste2-{}", std::process::id());
        let _h = servidor_falso(
            nome.clone(),
            "{\"aprovado\":false,\"motivo\":\"usuario\"}\n",
        )
        .await;
        assert_eq!(
            pedir_em(&nome, "tk", std::process::id(), &c, Duration::from_secs(5)).await,
            Err(MSG_RECUSADO.to_owned())
        );
    }

    #[test]
    fn comparacao_de_pid() {
        assert!(servidor_confere(42, 42));
        assert!(!servidor_confere(42, 43));
        assert!(!servidor_confere(0, 0), "PID ausente/zero nunca confere");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn servidor_de_outro_pid_falha_fechado_sem_receber_o_token() {
        let c = Confirmacao::de_volume(Some(10), None, Default::default());
        let nome = format!(r"\\.\pipe\spark-confirm-teste4-{}", std::process::id());
        let h = servidor_falso(nome.clone(), "{\"aprovado\":true}\n").await;
        // O servidor falso roda neste processo; o cliente espera OUTRO PID.
        let r = pedir_em(
            &nome,
            "segredo",
            std::process::id() + 1,
            &c,
            Duration::from_millis(500),
        )
        .await;
        assert_eq!(
            r,
            Err(MSG_NAO_CONFIRMADO.to_owned()),
            "mesmo com resposta aprovada"
        );
        // o token não foi enviado: o servidor só vê o fim da conexão (a tarefa pode até falhar
        // ao escrever a resposta num pipe já fechado)
        if let Ok(Ok(linha)) = tokio::time::timeout(Duration::from_secs(2), h).await {
            assert!(!linha.contains("segredo"), "{linha}");
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn servidor_mudo_estoura_o_prazo() {
        use tokio::net::windows::named_pipe::ServerOptions;
        let nome = format!(r"\\.\pipe\spark-confirm-teste3-{}", std::process::id());
        let srv = ServerOptions::new()
            .first_pipe_instance(true)
            .create(&nome)
            .unwrap();
        let c = Confirmacao::de_volume(Some(10), None, Default::default());
        let r = pedir_em(
            &nome,
            "tk",
            std::process::id(),
            &c,
            Duration::from_millis(300),
        )
        .await;
        assert_eq!(r, Err(MSG_NAO_CONFIRMADO.to_owned()));
        drop(srv);
    }
}
