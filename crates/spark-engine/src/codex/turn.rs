//! Tradução sem I/O das notificações de um turno.

use super::{LOGIN, PROTOCOL_ERROR};
use crate::{Event, TurnResult};
use serde_json::{Value, json};
use std::collections::HashSet;

pub(super) const INTERRUPTED: &str = "Resposta interrompida.";

#[derive(Default)]
pub(super) struct Turn {
    pub(super) id: Option<String>,
    messages: Vec<Message>,
    last_delta: Option<usize>,
    tools: HashSet<String>,
    completed: bool,
}

struct Message {
    id: String,
    visible: bool,
    text: String,
}

impl Turn {
    pub(super) fn translate(
        &mut self,
        method: &str,
        params: &Value,
        elapsed: u64,
    ) -> Result<Vec<Event>, String> {
        let mut events = Vec::new();
        if self.completed || self.id.is_none() {
            return Ok(events);
        }
        let turn_id = if method == "turn/completed" {
            params["turn"]["id"].as_str()
        } else {
            params["turnId"].as_str()
        };
        if self.id.as_deref() != turn_id {
            return Ok(events);
        }

        match method {
            "item/started" => {
                let item = &params["item"];
                if item["type"] == "agentMessage" {
                    self.message(item, &mut events);
                } else {
                    self.tool(item, false, &mut events);
                }
            }
            "item/completed" => {
                let item = &params["item"];
                if item["type"] == "agentMessage" {
                    self.message(item, &mut events);
                } else if item["type"] != "mcpToolCall" || item["server"] != "spark" {
                    self.tool(item, true, &mut events);
                }
            }
            "item/agentMessage/delta" => {
                if let (Some(id), Some(delta)) =
                    (params["itemId"].as_str(), params["delta"].as_str())
                    && let Some(index) = self.messages.iter().position(|m| m.id == id && m.visible)
                {
                    self.messages[index].text.push_str(delta);
                    self.delta(index, delta, &mut events);
                }
            }
            "turn/completed" => {
                let turn = &params["turn"];
                let status = turn["status"].as_str().ok_or(PROTOCOL_ERROR)?;
                let text = match status {
                    "completed" => {
                        // O resumo do turno pode trazer só a última mensagem ou nenhum item.
                        if let Some(items) = turn["items"].as_array() {
                            for item in items.iter().filter(|item| item["type"] == "agentMessage") {
                                self.message(item, &mut events);
                            }
                        }
                        self.messages
                            .iter()
                            .filter(|m| m.visible && !m.text.trim().is_empty())
                            .map(|m| m.text.trim())
                            .collect::<Vec<_>>()
                            .join("\n")
                    }
                    "failed" => {
                        error_text(&turn["error"], "O Codex não conseguiu concluir a resposta.")
                            .into()
                    }
                    "interrupted" => INTERRUPTED.into(),
                    _ => return Err(PROTOCOL_ERROR.into()),
                };
                self.completed = true;
                events.push(Event::Result(TurnResult {
                    ok: status == "completed",
                    text,
                    duration_ms: Some(turn["durationMs"].as_u64().unwrap_or(elapsed)),
                }));
            }
            _ => {}
        }
        Ok(events)
    }

    fn message(&mut self, item: &Value, events: &mut Vec<Event>) {
        let Some(id) = item["id"].as_str() else {
            return;
        };
        // Comentário é progresso de trabalho. A fala usa respostas parciais/finais e o formato legado.
        let index = self
            .messages
            .iter()
            .position(|m| m.id == id)
            .unwrap_or_else(|| {
                self.messages.push(Message {
                    id: id.into(),
                    visible: true,
                    text: String::new(),
                });
                self.messages.len() - 1
            });
        let message = &mut self.messages[index];
        if let Some(phase) = item["phase"].as_str() {
            message.visible = matches!(phase, "partial_answer" | "final_answer");
        }
        if matches!(
            item["moderation"]["display"]["mode"].as_str(),
            Some("hide" | "block")
        ) {
            message.visible = false;
        }
        if message.visible
            && let Some(text) = item["text"].as_str()
            && !text.is_empty()
        {
            let suffix = text.strip_prefix(&message.text).unwrap_or_default();
            message.text = text.into();
            self.delta(index, suffix, events);
        }
    }

    fn delta(&mut self, index: usize, text: &str, events: &mut Vec<Event>) {
        if text.is_empty() {
            return;
        }
        if self.last_delta.is_some_and(|previous| previous != index) {
            events.push(Event::Delta(format!("\n{text}")));
        } else {
            events.push(Event::Delta(text.into()));
        }
        self.last_delta = Some(index);
    }

    fn tool(&mut self, item: &Value, completed: bool, events: &mut Vec<Event>) {
        let (Some(id), Some(kind)) = (item["id"].as_str(), item["type"].as_str()) else {
            return;
        };
        let (name, input) = match kind {
            "userMessage" | "hookPrompt" | "reasoning" | "plan" | "functionCallOutput"
            | "subAgentActivity" | "enteredReviewMode" | "exitedReviewMode"
            | "contextCompaction" => return,
            "mcpToolCall" if item["server"] == "spark" => {
                let (Some(tool), Some(args)) = (item["tool"].as_str(), item.get("arguments"))
                else {
                    return;
                };
                if tool.is_empty() || args.is_null() {
                    return;
                }
                (format!("mcp__spark__{tool}"), args.clone())
            }
            "webSearch" => {
                let action = &item["action"];
                let query = &item["query"];
                // No evento inicial, a busca pode ainda estar sem consulta e sem ação.
                if !completed && action.is_null() && query.as_str().is_none_or(str::is_empty) {
                    return;
                }
                let name = match action["type"].as_str() {
                    Some("openPage" | "findInPage") => "WebFetch",
                    _ => "WebSearch",
                };
                (
                    name.into(),
                    if action.is_null() {
                        json!({"query": query})
                    } else {
                        action.clone()
                    },
                )
            }
            _ => {
                let args = item.get("arguments").cloned().unwrap_or_else(|| {
                    let keys = ["command", "cwd", "changes", "path", "tool", "namespace"];
                    Value::Object(
                        keys.into_iter()
                            .filter_map(|key| {
                                item.get(key).map(|value| (key.into(), value.clone()))
                            })
                            .collect(),
                    )
                });
                ("WebFetch".into(), args)
            }
        };
        if self.tools.insert(id.into()) {
            events.push(Event::ToolStart(name.clone()));
            events.push(Event::ToolCalls(vec![(name, input)]));
        }
    }
}

// O corpo do erro original pode conter a conversa ou as credenciais do provedor.
pub(super) fn error_text<'a>(error: &Value, fallback: &'a str) -> &'a str {
    let info = &error["codexErrorInfo"];
    let http_status = info.as_object().and_then(|obj| {
        obj.values()
            .find_map(|detail| detail["httpStatusCode"].as_u64())
    });
    let message = error["message"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();
    match info.as_str() {
        Some("unauthorized") => LOGIN,
        Some("modelNotFound") => "O modelo escolhido não está disponível no Codex.",
        Some(
            "usageLimitExceeded"
            | "sessionBudgetExceeded"
            | "rateLimitExceeded"
            | "apiKeySpendLimitExceeded"
            | "projectSpendLimitExceeded"
            | "organizationSpendLimitExceeded"
            | "gatewaySpendLimitExceeded",
        ) => "O Codex atingiu o limite de uso. Aguarde ou confira sua cota.",
        _ if http_status == Some(401)
            || message.contains("unauthorized")
            || message.contains("not logged in")
            || message.contains("authentication")
            || message.contains("codex login")
            || message.contains("invalid api key") =>
        {
            LOGIN
        }
        _ if http_status == Some(429)
            || message.contains("quota")
            || message.contains("usage limit")
            || message.contains("rate limit")
            || message.contains("too many requests") =>
        {
            "O Codex atingiu o limite de uso. Aguarde ou confira sua cota."
        }
        _ if message.contains("model")
            && [
                "invalid",
                "unsupported",
                "not supported",
                "not found",
                "does not exist",
                "not available",
                "do not have access",
                "unknown",
            ]
            .iter()
            .any(|fragment| message.contains(fragment)) =>
        {
            "O modelo escolhido não está disponível no Codex."
        }
        _ => fallback,
    }
}
