//! Parser PURO (sem IO) das linhas `stream-json` emitidas pelo `claude`.

use serde_json::Value;

use crate::{Event, TurnResult};

/// Interpreta uma linha. Linhas vazias, inválidas ou desconhecidas viram `Other`.
pub fn parse_line(line: &str) -> Event {
    let line = line.trim();
    if line.is_empty() {
        return Event::Other;
    }
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return Event::Other;
    };
    match v.get("type").and_then(Value::as_str) {
        Some("system") => {
            if v.get("subtype").and_then(Value::as_str) == Some("init") {
                Event::Init
            } else {
                Event::Other
            }
        }
        Some("stream_event") => parse_stream_event(v.get("event")),
        Some("result") => Event::Result(parse_result(&v)),
        Some("assistant") => parse_assistant(&v),
        _ => Event::Other,
    }
}

fn parse_stream_event(event: Option<&Value>) -> Event {
    let Some(ev) = event else {
        return Event::Other;
    };
    match ev.get("type").and_then(Value::as_str) {
        Some("content_block_delta") => {
            let delta = ev.get("delta");
            let is_text =
                delta.and_then(|d| d.get("type")).and_then(Value::as_str) == Some("text_delta");
            match delta.and_then(|d| d.get("text")).and_then(Value::as_str) {
                Some(t) if is_text && !t.is_empty() => Event::Delta(t.to_owned()),
                _ => Event::Other,
            }
        }
        Some("content_block_start") => {
            let block = ev.get("content_block");
            let is_tool =
                block.and_then(|b| b.get("type")).and_then(Value::as_str) == Some("tool_use");
            match block.and_then(|b| b.get("name")).and_then(Value::as_str) {
                Some(name) if is_tool => Event::ToolStart(name.to_owned()),
                _ => Event::Other,
            }
        }
        _ => Event::Other,
    }
}

fn parse_assistant(v: &Value) -> Event {
    let calls: Vec<(String, Value)> = v
        .pointer("/message/content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_use"))
        .filter_map(|b| {
            let name = b.get("name").and_then(Value::as_str)?;
            let input = b.get("input").cloned().unwrap_or(Value::Null);
            Some((name.to_owned(), input))
        })
        .collect();
    if calls.is_empty() {
        Event::Other
    } else {
        Event::ToolCalls(calls)
    }
}

fn parse_result(v: &Value) -> TurnResult {
    let subtype = v.get("subtype").and_then(Value::as_str).unwrap_or("");
    let is_error = v.get("is_error").and_then(Value::as_bool).unwrap_or(false);
    let ok = !is_error && subtype == "success";
    let result = v.get("result").and_then(Value::as_str).unwrap_or("").trim();
    let text = if ok || !result.is_empty() {
        result.to_owned()
    } else if subtype.is_empty() {
        "O Claude retornou um erro".to_owned()
    } else {
        format!("O Claude retornou um erro ({subtype})")
    };
    TurnResult {
        ok,
        text,
        duration_ms: v.get("duration_ms").and_then(Value::as_u64),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_delta() {
        let l = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Olá"}}}"#;
        assert_eq!(parse_line(l), Event::Delta("Olá".into()));
    }

    #[test]
    fn non_text_delta_ignored() {
        let l = r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"input_json_delta","partial_json":"{"}}}"#;
        assert_eq!(parse_line(l), Event::Other);
        let l = r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":""}}}"#;
        assert_eq!(parse_line(l), Event::Other);
    }

    #[test]
    fn tool_use_start() {
        let l = r#"{"type":"stream_event","event":{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"t1","name":"mcp__spark__abrir_app","input":{}}}}"#;
        assert_eq!(
            parse_line(l),
            Event::ToolStart("mcp__spark__abrir_app".into())
        );
        let l = r#"{"type":"stream_event","event":{"type":"content_block_start","content_block":{"type":"text","text":""}}}"#;
        assert_eq!(parse_line(l), Event::Other);
    }

    #[test]
    fn assistant_tool_calls_with_full_input() {
        let l = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"ok"},{"type":"tool_use","id":"t1","name":"mcp__spark__abrir_app","input":{"alvo":"https://exemplo.com"}},{"type":"tool_use","id":"t2","name":"WebFetch","input":{"url":"u"}}]}}"#;
        assert_eq!(
            parse_line(l),
            Event::ToolCalls(vec![
                (
                    "mcp__spark__abrir_app".into(),
                    serde_json::json!({"alvo":"https://exemplo.com"})
                ),
                ("WebFetch".into(), serde_json::json!({"url":"u"})),
            ])
        );
        let l = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"oi"}]}}"#;
        assert_eq!(parse_line(l), Event::Other);
    }

    #[test]
    fn result_success() {
        let l = r#"{"type":"result","subtype":"success","is_error":false,"result":"Pronto.","duration_ms":812}"#;
        assert_eq!(
            parse_line(l),
            Event::Result(TurnResult {
                ok: true,
                text: "Pronto.".into(),
                duration_ms: Some(812)
            })
        );
    }

    #[test]
    fn result_error() {
        let l = r#"{"type":"result","subtype":"error_during_execution","is_error":true,"duration_ms":5}"#;
        match parse_line(l) {
            Event::Result(r) => {
                assert!(!r.ok);
                assert!(r.text.contains("error_during_execution"));
            }
            other => panic!("inesperado: {other:?}"),
        }
        let l = r#"{"type":"result","subtype":"success","is_error":true,"result":"Not logged in"}"#;
        match parse_line(l) {
            Event::Result(r) => {
                assert!(!r.ok);
                assert_eq!(r.text, "Not logged in");
                assert_eq!(r.duration_ms, None);
            }
            other => panic!("inesperado: {other:?}"),
        }
    }

    #[test]
    fn init() {
        assert_eq!(
            parse_line(r#"{"type":"system","subtype":"init","model":"x"}"#),
            Event::Init
        );
        assert_eq!(
            parse_line(r#"{"type":"system","subtype":"hook_started"}"#),
            Event::Other
        );
    }

    #[test]
    fn invalid_and_unknown_lines() {
        for l in [
            "",
            "   ",
            "não é json",
            "{",
            "[1,2]",
            "null",
            r#"{"type":42}"#,
            r#"{"type":"assistant"}"#,
            r#"{"type":"stream_event"}"#,
            r#"{"type":"stream_event","event":{"type":"ping"}}"#,
        ] {
            assert_eq!(parse_line(l), Event::Other, "linha: {l:?}");
        }
    }
}
