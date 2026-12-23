//! Decodificador SSE por bytes e acumulador de respostas em stream do OpenRouter.
//!
//! Opera em `Vec<u8>` antes de validar UTF-8 para suportar fragmentos cortados no meio de
//! caracteres multibyte e no meio de linhas `data:`.

use serde_json::Value;
use std::collections::BTreeMap;

/// Limite defensivo por linha SSE (evita crescimento sem teto se o servidor nunca mandar `\n`).
const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;
/// Capacidade retida no buffer entre linhas normais.
const MAX_RETAINED_BUF: usize = 64 * 1024;

#[derive(Debug, Default)]
pub(crate) struct SseDecoder {
    buf: Vec<u8>,
}

impl SseDecoder {
    /// Alimenta bytes crus da rede e retorna todas as linhas `data:` completas encontradas.
    /// Comentários (`:`) e linhas vazias são ignorados.
    pub(crate) fn push(&mut self, chunk: &[u8]) -> Result<Vec<String>, String> {
        if self.buf.len().saturating_add(chunk.len()) > MAX_LINE_BYTES {
            self.buf.clear();
            return Err("Resposta do OpenRouter excedeu o tamanho máximo de linha.".into());
        }
        self.buf.extend_from_slice(chunk);

        let mut events = Vec::new();
        let mut cursor = 0;
        while let Some(rel) = self.buf[cursor..].iter().position(|&b| b == b'\n') {
            let line_end = cursor + rel;
            let mut raw = &self.buf[cursor..line_end];
            if let Some(stripped) = raw.strip_suffix(b"\r") {
                raw = stripped;
            }
            if let Some(data) = parse_sse_line(raw) {
                events.push(data);
            }
            cursor = line_end + 1;
        }

        if cursor > 0 {
            self.buf.drain(..cursor);
            if self.buf.is_empty() && self.buf.capacity() > MAX_RETAINED_BUF {
                self.buf.shrink_to(MAX_RETAINED_BUF);
            }
        }
        Ok(events)
    }

    /// Consome eventual linha final restante quando o stream fecha sem `\n`.
    pub(crate) fn finish(&mut self) -> Option<String> {
        if self.buf.is_empty() {
            return None;
        }
        let mut raw = self.buf.as_slice();
        if let Some(stripped) = raw.strip_suffix(b"\r") {
            raw = stripped;
        }
        let data = parse_sse_line(raw);
        self.buf.clear();
        data
    }
}

fn parse_sse_line(raw: &[u8]) -> Option<String> {
    if raw.is_empty() || raw[0] == b':' {
        return None;
    }
    let line = String::from_utf8_lossy(raw);
    let rest = line.strip_prefix("data:")?;
    // A especificação SSE remove um espaço opcional logo após `data:`.
    let payload = rest.strip_prefix(' ').unwrap_or(rest).trim();
    if payload.is_empty() {
        None
    } else {
        Some(payload.to_owned())
    }
}

/// Chamada de ferramenta acumulada por `index` durante o stream OpenAI/OpenRouter.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct PartialToolCall {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) arguments: String,
}

#[derive(Debug, Default)]
pub(crate) struct StreamAccumulator {
    pub(crate) text: String,
    pub(crate) tool_calls: BTreeMap<usize, PartialToolCall>,
    pub(crate) used_web_search: bool,
    /// Evita emitir `WebSearch` mais de uma vez na mesma resposta.
    pub(crate) web_search_emitted: bool,
    /// Indica se o pedaço final com `usage` foi recebido.
    pub(crate) saw_usage: bool,
    pub(crate) finish_reason: Option<String>,
}

#[derive(Debug, PartialEq)]
pub(crate) enum ChunkOutcome {
    Continue { delta_text: Option<String> },
    Done,
    Error(Value),
}

impl StreamAccumulator {
    /// Processa um payload JSON de uma linha `data:`.
    /// Não para no primeiro `finish_reason`: o último pedaço traz `usage` e repete `finish_reason`.
    pub(crate) fn feed(&mut self, data: &str) -> ChunkOutcome {
        if data == "[DONE]" {
            return ChunkOutcome::Done;
        }
        let Ok(v) = serde_json::from_str::<Value>(data) else {
            return ChunkOutcome::Continue { delta_text: None };
        };

        if let Some(err) = v.get("error").filter(|e| !e.is_null()) {
            return ChunkOutcome::Error(err.clone());
        }

        if let Some(usage) = v.get("usage").filter(|u| !u.is_null()) {
            self.saw_usage = true;
            if has_web_search_usage(usage) {
                self.used_web_search = true;
            }
        }
        if has_url_citation(v.get("annotations")) {
            self.used_web_search = true;
        }

        let mut delta_text = None;
        if let Some(choice) = v.pointer("/choices/0") {
            if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str)
                && !reason.is_empty()
            {
                self.finish_reason = Some(reason.to_owned());
            }

            if has_url_citation(choice.pointer("/delta/annotations"))
                || has_url_citation(choice.pointer("/message/annotations"))
                || has_url_citation(choice.get("annotations"))
            {
                self.used_web_search = true;
            }

            if let Some(delta) = choice.get("delta") {
                if let Some(content) = delta.get("content").and_then(Value::as_str)
                    && !content.is_empty()
                {
                    self.text.push_str(content);
                    delta_text = Some(content.to_owned());
                }

                if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
                    for tc in calls {
                        let idx = tc.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                        let entry = self.tool_calls.entry(idx).or_default();
                        if let Some(id) = tc.get("id").and_then(Value::as_str)
                            && !id.is_empty()
                        {
                            entry.id = id.to_owned();
                        }
                        if let Some(name) = tc.pointer("/function/name").and_then(Value::as_str)
                            && !name.is_empty()
                        {
                            entry.name.push_str(name);
                        }
                        if let Some(args) =
                            tc.pointer("/function/arguments").and_then(Value::as_str)
                            && !args.is_empty()
                        {
                            entry.arguments.push_str(args);
                        }
                    }
                }
            }
        }

        ChunkOutcome::Continue { delta_text }
    }
}

fn has_url_citation(annotations: Option<&Value>) -> bool {
    let Some(arr) = annotations.and_then(Value::as_array) else {
        return false;
    };
    arr.iter().any(|item| {
        item.get("type").and_then(Value::as_str) == Some("url_citation")
            || item.get("url_citation").is_some_and(|u| !u.is_null())
    })
}

fn has_web_search_usage(usage: &Value) -> bool {
    for field in ["server_tool_use_details", "server_tool_use"] {
        if let Some(details) = usage.get(field)
            && value_has_active_usage(details)
        {
            return true;
        }
    }
    false
}

/// Considera uso ativo apenas se houver contagem > 0, booleano true ou detalhe não vazio.
fn value_has_active_usage(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x > 0.0),
        Value::String(s) => !s.trim().is_empty(),
        Value::Array(arr) => arr.iter().any(value_has_active_usage),
        Value::Object(map) => map.values().any(value_has_active_usage),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_split_utf8_and_split_lines() {
        let mut dec = SseDecoder::default();
        let full = ": OPENROUTER PROCESSING\n\ndata: {\"choices\":[{\"delta\":{\"content\":\"Olá, ação! 🚀\"}}]}\r\ndata: [DONE]\n";
        let bytes = full.as_bytes();
        // Corta propositalmente no meio de caracteres UTF-8 multibyte (á, ç, ã, 🚀) e no meio das linhas.
        let mut out = Vec::new();
        for piece in bytes.chunks(3) {
            out.extend(dec.push(piece).unwrap());
        }
        if let Some(last) = dec.finish() {
            out.push(last);
        }
        assert_eq!(out.len(), 2);
        assert!(out[0].contains("Olá, ação! 🚀"));
        assert_eq!(out[1], "[DONE]");
    }

    #[test]
    fn merges_parallel_tool_calls_by_index() {
        let mut acc = StreamAccumulator::default();
        let chunks = [
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_a","function":{"name":"mcp__spark__obter_volume","arguments":""}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":1,"id":"call_b","function":{"name":"mcp__spark__abrir_app","arguments":"{\"alvo\":"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{}"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":1,"function":{"arguments":"\"calculadora\"}"}}]}}]}"#,
            r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#,
            r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}],"usage":{"server_tool_use_details":{"web_search_requests":1}}}"#,
        ];
        for c in chunks {
            assert!(matches!(acc.feed(c), ChunkOutcome::Continue { .. }));
        }
        assert_eq!(acc.feed("[DONE]"), ChunkOutcome::Done);
        assert!(acc.used_web_search);
        assert_eq!(acc.tool_calls.len(), 2);
        assert_eq!(acc.tool_calls[&0].id, "call_a");
        assert_eq!(acc.tool_calls[&0].name, "mcp__spark__obter_volume");
        assert_eq!(acc.tool_calls[&0].arguments, "{}");
        assert_eq!(acc.tool_calls[&1].id, "call_b");
        assert_eq!(acc.tool_calls[&1].name, "mcp__spark__abrir_app");
        assert_eq!(acc.tool_calls[&1].arguments, r#"{"alvo":"calculadora"}"#);
    }

    #[test]
    fn zero_usage_does_not_mark_web_search() {
        let mut acc = StreamAccumulator::default();
        acc.feed(r#"{"choices":[{"delta":{"content":"oi"}}],"usage":{"server_tool_use_details":{"web_search_requests":0}}}"#);
        assert!(!acc.used_web_search);
    }

    #[test]
    fn detects_url_citation_annotation() {
        let mut acc = StreamAccumulator::default();
        acc.feed(r#"{"choices":[{"delta":{"content":"notícia","annotations":[{"type":"url_citation","url_citation":{"url":"https://exemplo.com"}}]}}]}"#);
        assert!(acc.used_web_search);
    }

    #[test]
    fn detects_mid_stream_error() {
        let mut acc = StreamAccumulator::default();
        let outcome = acc.feed(r#"{"error":{"code":503,"message":"Provider overloaded"}}"#);
        assert!(matches!(outcome, ChunkOutcome::Error(_)));
    }
}
