//! Erros do provedor em frases curtas, sem cabeçalhos nem URLs.

use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Kind {
    Quota,
    Key,
    Model,
    Other,
}

/// Pelo que o OpenCode 2.x informa de forma estruturada (no aviso de nova tentativa, `type` e `status`; na
/// resposta do `session/prompt`, `data.errorName` e `data.status`) e, sem isso, pelo texto.
pub(super) fn classify(error: &Value) -> Kind {
    let field = |a: &str, b: &str| {
        let v = &error[a];
        if v.is_null() { &error["data"][b] } else { v }
    };
    let name = field("type", "errorName").as_str().unwrap_or_default();
    let status = field("status", "status").as_u64();
    if name == "provider.quota" || name == "provider.rate-limit" || name.ends_with("-limit") {
        Kind::Quota
    } else if name == "provider.auth" {
        Kind::Key
    } else if matches!(status, Some(402 | 429)) {
        Kind::Quota
    } else if status == Some(401) {
        Kind::Key
    } else {
        kind(error["message"].as_str().unwrap_or_default())
    }
}

pub(super) fn kind(error: &str) -> Kind {
    let e = error.to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| e.contains(w));
    if has(&[
        "usage limit",
        "rate limit",
        "quota",
        "resource_exhausted",
        "insufficient",
        "credits",
        "too many requests",
    ]) {
        Kind::Quota
    } else if has(&[
        "api key",
        "api_key",
        "apikey",
        "unauthorized",
        "authentication",
        "user not found",
        "invalid x-api-key",
    ]) {
        Kind::Key
    } else if has(&[
        "model not found",
        "modelnotfound",
        "model_not_found",
        "unknown model",
        "invalid model",
        "is not a valid model",
        "does not exist",
        "is not found for api version",
    ]) {
        Kind::Model
    } else {
        Kind::Other
    }
}

/// Não adianta o CLI tentar de novo.
pub(super) fn is_fatal(kind: Kind) -> bool {
    kind != Kind::Other
}

pub(super) fn no_model(cli: &str) -> String {
    format!("O modelo escolhido não existe no {cli}. Escolha outro nas configurações.")
}

pub(super) fn friendly(cli: &str, error: &str) -> String {
    friendly_kind(cli, kind(error))
}

pub(super) fn friendly_kind(cli: &str, kind: Kind) -> String {
    match kind {
        Kind::Quota => {
            format!("A cota do modelo no {cli} acabou. Tente mais tarde ou escolha outro modelo.")
        }
        Kind::Key => format!(
            "A chave ou o login do provedor no {cli} é inválido. Refaça o login e tente de novo."
        ),
        Kind::Model => no_model(cli),
        // O texto do provedor pode repetir o pedido ou a chave: frase fixa.
        Kind::Other => {
            format!("O {cli} não conseguiu responder. Tente de novo ou escolha outro modelo.")
        }
    }
}

/// `message="stream error" … agent=<o nosso> … error.error="AI_APICallError: …"` no log do OpenCode.
pub(super) fn stream_error(line: &str, agent: &str) -> Option<String> {
    if !line.contains("message=\"stream error\"") || !line.contains(&format!(" agent={agent} ")) {
        return None;
    }
    let (_, rest) = line.split_once("error.error=\"")?;
    Some(rest.strip_suffix('"').unwrap_or(rest).to_owned())
}
