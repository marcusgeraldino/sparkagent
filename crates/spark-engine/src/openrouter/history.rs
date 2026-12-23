//! Histórico da conversa por turnos completos.
//!
//! Guardar por turno (em vez de lista plana de mensagens) garante que descartar histórico antigo
//! nunca separa um `assistant` com `tool_calls` das suas mensagens `role: "tool"`.
//! Imagens retornadas por ferramentas ficam vivas apenas durante o turno em que foram vistas.

use serde_json::{Value, json};
use std::collections::VecDeque;

/// Limite de turnos completos mantidos na memória da sessão.
pub(crate) const MAX_TURNS: usize = 20;
/// Orçamento aproximado de texto do histórico (~30 mil tokens).
pub(crate) const MAX_HISTORY_CHARS: usize = 120_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ToolCallMsg {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) arguments: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ImageData {
    pub(crate) mime_type: String,
    pub(crate) base64: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Message {
    UserText(String),
    UserImages {
        intro: String,
        images: Vec<ImageData>,
    },
    Assistant {
        content: Option<String>,
        tool_calls: Vec<ToolCallMsg>,
    },
    Tool {
        tool_call_id: String,
        content: String,
    },
}

impl Message {
    pub(crate) fn assistant_text(text: String) -> Self {
        Self::Assistant {
            content: Some(text),
            tool_calls: Vec::new(),
        }
    }

    pub(crate) fn assistant_tool_calls(text: String, tool_calls: Vec<ToolCallMsg>) -> Self {
        Self::Assistant {
            content: (!text.is_empty()).then_some(text),
            tool_calls,
        }
    }

    pub(crate) fn tool(tool_call_id: String, content: String) -> Self {
        Self::Tool {
            tool_call_id,
            content,
        }
    }

    pub(crate) fn to_json(&self) -> Value {
        match self {
            Message::UserText(text) => json!({
                "role": "user",
                "content": text,
            }),
            Message::UserImages { intro, images } => {
                let mut parts = Vec::with_capacity(images.len() + 1);
                parts.push(json!({ "type": "text", "text": intro }));
                for img in images {
                    let data_uri = format!("data:{};base64,{}", img.mime_type, img.base64);
                    parts.push(json!({
                        "type": "image_url",
                        "image_url": { "url": data_uri },
                    }));
                }
                json!({
                    "role": "user",
                    "content": parts,
                })
            }
            Message::Assistant {
                content,
                tool_calls,
            } => {
                if tool_calls.is_empty() {
                    json!({
                        "role": "assistant",
                        "content": content.as_deref().unwrap_or(""),
                    })
                } else {
                    let calls: Vec<Value> = tool_calls
                        .iter()
                        .map(|tc| {
                            json!({
                                "id": tc.id,
                                "type": "function",
                                "function": {
                                    "name": tc.name,
                                    "arguments": tc.arguments,
                                },
                            })
                        })
                        .collect();
                    let mut obj = json!({
                        "role": "assistant",
                        "tool_calls": calls,
                    });
                    if let Some(c) = content {
                        obj["content"] = json!(c);
                    }
                    obj
                }
            }
            Message::Tool {
                tool_call_id,
                content,
            } => json!({
                "role": "tool",
                "tool_call_id": tool_call_id,
                "content": content,
            }),
        }
    }

    fn char_len(&self) -> usize {
        match self {
            Message::UserText(t) => t.len(),
            Message::UserImages { intro, images } => {
                intro.len() + images.iter().map(|i| i.base64.len()).sum::<usize>()
            }
            Message::Assistant {
                content,
                tool_calls,
            } => {
                content.as_ref().map_or(0, String::len)
                    + tool_calls
                        .iter()
                        .map(|tc| tc.name.len() + tc.arguments.len())
                        .sum::<usize>()
            }
            Message::Tool { content, .. } => content.len(),
        }
    }
}

#[derive(Debug, Default, Clone)]
pub(crate) struct Turn {
    pub(crate) messages: Vec<Message>,
}

impl Turn {
    pub(crate) fn new(user_text: String) -> Self {
        Self {
            messages: vec![Message::UserText(user_text)],
        }
    }

    pub(crate) fn push(&mut self, msg: Message) {
        self.messages.push(msg);
    }

    /// Substitui qualquer imagem por um texto curto ao encerrar o turno, liberando a memória.
    pub(crate) fn strip_images(&mut self) {
        for msg in &mut self.messages {
            if let Message::UserImages { images, .. } = msg {
                let count = images.len();
                let placeholder = if count <= 1 {
                    "[imagem vista neste turno omitida do histórico]".to_owned()
                } else {
                    format!("[{count} imagens vistas neste turno omitidas do histórico]")
                };
                *msg = Message::UserText(placeholder);
            }
        }
    }

    fn char_len(&self) -> usize {
        self.messages.iter().map(Message::char_len).sum()
    }
}

#[derive(Debug, Default)]
pub(crate) struct History {
    turns: VecDeque<Turn>,
    total_chars: usize,
}

impl History {
    pub(crate) fn push_turn(&mut self, mut turn: Turn) {
        turn.strip_images();
        self.push_turn_with_limits(turn, MAX_TURNS, MAX_HISTORY_CHARS);
    }

    fn push_turn_with_limits(&mut self, turn: Turn, max_turns: usize, max_chars: usize) {
        self.total_chars += turn.char_len();
        self.turns.push_back(turn);

        // Descarta sempre turnos inteiros para preservar a integridade tool_calls -> tool.
        while self.turns.len() > max_turns || (self.turns.len() > 1 && self.total_chars > max_chars)
        {
            if let Some(old) = self.turns.pop_front() {
                self.total_chars = self.total_chars.saturating_sub(old.char_len());
            }
        }
    }

    /// Monta o vetor `messages` pronto para o `POST /chat/completions`.
    pub(crate) fn build_messages(&self, system_prompt: &str, active_turn: &Turn) -> Vec<Value> {
        let mut out = Vec::new();
        if !system_prompt.trim().is_empty() {
            out.push(json!({
                "role": "system",
                "content": system_prompt,
            }));
        }
        for turn in &self.turns {
            for msg in &turn.messages {
                out.push(msg.to_json());
            }
        }
        for msg in &active_turn.messages {
            out.push(msg.to_json());
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_images_replaces_data_uri_with_short_text() {
        let mut turn = Turn::new("o que tem na tela?".into());
        turn.push(Message::UserImages {
            intro: "Imagens:".into(),
            images: vec![ImageData {
                mime_type: "image/jpeg".into(),
                base64: "AAAA".repeat(1000),
            }],
        });
        assert!(
            turn.messages[1]
                .to_json()
                .to_string()
                .contains("data:image/jpeg;base64,")
        );

        let mut hist = History::default();
        hist.push_turn(turn);
        let built = hist.build_messages("", &Turn::new("próxima".into()));
        let serialized = serde_json::to_string(&built).unwrap();
        assert!(!serialized.contains("data:image/jpeg"));
        assert!(serialized.contains("imagem vista neste turno omitida"));
    }

    #[test]
    fn pruning_discards_whole_turns_preserving_tool_pairs() {
        let mut hist = History::default();
        let mut t1 = Turn::new("turno 1".into());
        t1.push(Message::assistant_tool_calls(
            String::new(),
            vec![ToolCallMsg {
                id: "c1".into(),
                name: "mcp__spark__obter_volume".into(),
                arguments: "{}".into(),
            }],
        ));
        t1.push(Message::tool("c1".into(), "Volume: 50%".into()));
        t1.push(Message::assistant_text("Está em 50%.".into()));

        let mut t2 = Turn::new("turno 2".into());
        t2.push(Message::assistant_text("Resposta 2".into()));

        let mut t3 = Turn::new("turno 3".into());
        t3.push(Message::assistant_text("Resposta 3".into()));

        hist.push_turn_with_limits(t1, 2, 100_000);
        hist.push_turn_with_limits(t2, 2, 100_000);
        hist.push_turn_with_limits(t3, 2, 100_000);

        let msgs = hist.build_messages("sys", &Turn::new("agora".into()));
        let raw = serde_json::to_string(&msgs).unwrap();
        // O turno 1 inteiro (incluindo tool_calls e tool result) foi descartado junto.
        assert!(!raw.contains("turno 1"));
        assert!(!raw.contains("c1"));
        assert!(raw.contains("turno 2"));
        assert!(raw.contains("turno 3"));
        assert_eq!(msgs[0]["role"], "system");
        assert_eq!(msgs[1]["role"], "user");
    }
}
