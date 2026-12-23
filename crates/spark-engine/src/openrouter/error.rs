//! Classificação de erros HTTP, de rede e de stream do OpenRouter em mensagens claras em português.
//! Nenhuma mensagem pode expor a chave de API.

use reqwest::StatusCode;
use serde_json::Value;

const MAX_SNIPPET: usize = 180;

/// Remove a chave (se algum servidor a ecoou), caracteres de controle e limita o tamanho.
pub(crate) fn sanitize_detail(raw: &str, api_key: &str) -> String {
    let masked = if !api_key.is_empty() && raw.contains(api_key) {
        raw.replace(api_key, "[chave oculta]")
    } else {
        raw.to_owned()
    };
    let clean: String = masked
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    if trimmed.chars().count() <= MAX_SNIPPET {
        trimmed
    } else {
        let mut s: String = trimmed.chars().take(MAX_SNIPPET - 1).collect();
        s.push('…');
        s
    }
}

/// Erro de transporte (`reqwest`) antes de obter resposta HTTP ou durante a leitura do corpo.
pub(crate) fn from_reqwest(err: &reqwest::Error) -> String {
    if err.is_timeout() {
        "Tempo esgotado na comunicação com o OpenRouter.".into()
    } else if err.is_redirect() {
        "Redirecionamento inesperado bloqueado por segurança.".into()
    } else if err.is_connect() {
        "Sem conexão com a internet ou não foi possível alcançar o OpenRouter.".into()
    } else if err.is_body() || err.is_decode() {
        "A resposta do OpenRouter foi interrompida antes do fim.".into()
    } else {
        "Falha de comunicação com o OpenRouter.".into()
    }
}

/// Classifica uma resposta HTTP não-2xx do OpenRouter.
pub(crate) fn from_http(
    status: StatusCode,
    retry_after: Option<&str>,
    body: &str,
    api_key: &str,
) -> String {
    if status.is_redirection() {
        return "Redirecionamento inesperado bloqueado por segurança.".into();
    }
    if let Ok(v) = serde_json::from_str::<Value>(body)
        && let Some(err) = v.get("error")
    {
        return from_error_object(err, Some(status.as_u16()), retry_after, api_key);
    }
    classify(status.as_u16(), "", retry_after, api_key)
}

/// Classifica um objeto `error` JSON (`{"code": ..., "message": ..., "metadata": ...}`),
/// vindo tanto de resposta HTTP quanto de erro no meio de um stream 200.
pub(crate) fn from_error_object(
    err: &Value,
    http_status: Option<u16>,
    retry_after: Option<&str>,
    api_key: &str,
) -> String {
    let code = err
        .get("code")
        .and_then(|c| {
            c.as_u64()
                .and_then(|n| u16::try_from(n).ok())
                .or_else(|| c.as_str().and_then(|s| s.parse::<u16>().ok()))
        })
        .or(http_status)
        .unwrap_or(0);

    let raw_msg = err
        .get("message")
        .and_then(Value::as_str)
        .or_else(|| err.as_str())
        .unwrap_or("");

    // O OpenRouter às vezes detalha o motivo real em `metadata.raw` (ex.: falta de suporte a tools).
    let meta_raw = err
        .pointer("/metadata/raw")
        .and_then(Value::as_str)
        .unwrap_or("");
    let combined = if meta_raw.is_empty() {
        raw_msg.to_owned()
    } else if raw_msg.is_empty() {
        meta_raw.to_owned()
    } else {
        format!("{raw_msg} ({meta_raw})")
    };

    classify(code, &combined, retry_after, api_key)
}

fn classify(code: u16, raw_message: &str, retry_after: Option<&str>, api_key: &str) -> String {
    let lower = raw_message.to_ascii_lowercase();

    if code == 401
        || lower.contains("invalid api key")
        || lower.contains("user not found")
        || lower.contains("unauthorized")
        || lower.contains("no auth credentials")
    {
        return "Chave da API do OpenRouter inválida ou revogada.".into();
    }

    if code == 402
        || lower.contains("insufficient credits")
        || lower.contains("more credits")
        || lower.contains("payment required")
    {
        return "Sem créditos suficientes na conta do OpenRouter.".into();
    }

    if code == 429 || lower.contains("rate limit") || lower.contains("too many requests") {
        return match parse_retry_after_secs(retry_after) {
            Some(1) => "Limite de uso do OpenRouter atingido. Tente novamente em 1 segundo.".into(),
            Some(secs) => {
                format!("Limite de uso do OpenRouter atingido. Tente novamente em {secs} segundos.")
            }
            None => "Limite de uso do OpenRouter atingido. Tente novamente em instantes.".into(),
        };
    }

    if mentions_unsupported_tools(&lower) {
        return "Este modelo não suporta ferramentas no OpenRouter. Escolha outro modelo.".into();
    }

    if mentions_unsupported_images(&lower) {
        return "Este modelo não suporta imagens no OpenRouter. Escolha um modelo com visão."
            .into();
    }

    if code == 404
        || lower.contains("is not a valid model")
        || lower.contains("model not found")
        || lower.contains("no endpoints found")
        || lower.contains("does not exist")
    {
        return "Modelo inexistente ou indisponível no OpenRouter.".into();
    }

    if code == 403 {
        return "Chave do OpenRouter sem permissão ou limite de gastos atingido.".into();
    }

    if code == 408 || code == 504 || lower.contains("timeout") || lower.contains("timed out") {
        return "O OpenRouter demorou demais para responder (tempo esgotado).".into();
    }

    if matches!(code, 500 | 502 | 503) {
        return "O serviço do OpenRouter está temporariamente indisponível. Tente novamente em instantes.".into();
    }

    let detail = sanitize_detail(raw_message, api_key);
    if detail.is_empty() {
        if code > 0 {
            format!("Erro do OpenRouter (código {code}).")
        } else {
            "Erro inesperado do OpenRouter.".into()
        }
    } else {
        format!("Erro do OpenRouter: {detail}")
    }
}

fn mentions_unsupported_tools(lower: &str) -> bool {
    let mentions_tools = lower.contains("tool") || lower.contains("function call");
    mentions_tools && mentions_unsupported(lower)
}

fn mentions_unsupported_images(lower: &str) -> bool {
    let mentions_image =
        lower.contains("image") || lower.contains("vision") || lower.contains("multimodal");
    mentions_image && mentions_unsupported(lower)
}

fn mentions_unsupported(lower: &str) -> bool {
    lower.contains("not support")
        || lower.contains("unsupported")
        || lower.contains("doesn't support")
        || lower.contains("does not support")
        || lower.contains("no endpoints found that support")
}

fn parse_retry_after_secs(header: Option<&str>) -> Option<u64> {
    let raw = header?.trim();
    raw.parse::<u64>().ok().filter(|&s| s > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn maps_common_statuses_without_leaking_key() {
        let key = "sk-or-v1-segredo-123";
        let m401 = from_http(
            StatusCode::UNAUTHORIZED,
            None,
            r#"{"error":{"code":401,"message":"Invalid key sk-or-v1-segredo-123"}}"#,
            key,
        );
        assert!(m401.contains("inválida"), "{m401}");
        assert!(!m401.contains(key));

        let m402 = from_http(
            StatusCode::PAYMENT_REQUIRED,
            None,
            r#"{"error":{"code":402,"message":"Insufficient credits"}}"#,
            key,
        );
        assert!(m402.contains("créditos"), "{m402}");

        let m429 = from_http(
            StatusCode::TOO_MANY_REQUESTS,
            Some("15"),
            r#"{"error":{"code":429,"message":"Rate limit"}}"#,
            key,
        );
        assert!(m429.contains("15 segundos"), "{m429}");

        let m_tools = from_http(
            StatusCode::NOT_FOUND,
            None,
            r#"{"error":{"code":404,"message":"No endpoints found that support tool use"}}"#,
            key,
        );
        assert!(m_tools.contains("não suporta ferramentas"), "{m_tools}");

        let m_model = from_http(
            StatusCode::BAD_REQUEST,
            None,
            r#"{"error":{"code":400,"message":"foo/bar is not a valid model ID"}}"#,
            key,
        );
        assert!(m_model.contains("Modelo inexistente"), "{m_model}");
    }

    #[test]
    fn sanitizes_echoed_key_on_unknown_error() {
        let key = "sk-or-secret-xyz";
        let msg = from_error_object(
            &json!({"code": 418, "message": "Falha para sk-or-secret-xyz"}),
            Some(418),
            None,
            key,
        );
        assert!(!msg.contains(key), "{msg}");
        assert!(msg.contains("[chave oculta]"), "{msg}");
    }
}
