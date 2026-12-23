//! Cliente MCP stdio (`rmcp`) para o `spark-mcp`.
//!
//! Expõe as ferramentas do `spark-mcp` sob o prefixo canônico `mcp__spark__`, valida qualquer
//! chamada do modelo contra essa lista fechada e separa texto e imagens no resultado.

use crate::openrouter::history::ImageData;
use rmcp::model::{CallToolRequestParams, ContentBlock, JsonObject, ResourceContents};
use rmcp::service::{RoleClient, RunningService, ServiceError};
use serde_json::{Value, json};
use std::collections::HashSet;
use tokio::io::{AsyncRead, AsyncWrite};

pub(crate) const MCP_PREFIX: &str = "mcp__spark__";

/// Resultado convertido de uma execução de ferramenta MCP.
#[derive(Debug, Clone)]
pub(crate) struct ToolOutput {
    pub(crate) text: String,
    pub(crate) images: Vec<ImageData>,
}

/// Erro de execução MCP distinguindo falha fatal do transporte de erro recuperável da ferramenta.
#[derive(Debug)]
pub(crate) enum ToolExecError {
    Fatal(String),
    Tool(String),
}

pub(crate) struct McpClient {
    service: RunningService<RoleClient, ()>,
    /// Nomes reais no `spark-mcp` (sem o prefixo `mcp__spark__`).
    allowed: HashSet<String>,
    /// Definições no formato OpenAI (`type: "function"`) prontas para enviar ao OpenRouter.
    tool_defs: Vec<Value>,
}

impl McpClient {
    /// Faz o handshake MCP sobre `(read, write)` e lista as ferramentas oferecidas pelo servidor.
    pub(crate) async fn connect<R, W>(read: R, write: W) -> Result<Self, String>
    where
        R: AsyncRead + Send + Unpin + 'static,
        W: AsyncWrite + Send + Unpin + 'static,
    {
        let service = rmcp::serve_client((), (read, write))
            .await
            .map_err(|e| format!("falha ao conectar no spark-mcp: {e}"))?;

        let tools = service
            .list_all_tools()
            .await
            .map_err(|e| format!("falha ao listar ferramentas do spark-mcp: {e}"))?;

        let mut allowed = HashSet::with_capacity(tools.len());
        let mut tool_defs = Vec::with_capacity(tools.len());

        for tool in tools {
            let real_name = tool.name.into_owned();
            let prefixed = format!("{MCP_PREFIX}{real_name}");
            allowed.insert(real_name);

            let mut func = json!({
                "name": prefixed,
                "parameters": Value::Object((*tool.input_schema).clone()),
            });
            if let Some(desc) = tool.description
                && !desc.is_empty()
            {
                func["description"] = json!(desc.as_ref());
            }
            tool_defs.push(json!({
                "type": "function",
                "function": func,
            }));
        }

        Ok(Self {
            service,
            allowed,
            tool_defs,
        })
    }

    pub(crate) fn tool_defs(&self) -> &[Value] {
        &self.tool_defs
    }

    /// Confere se `prefixed_name` (`mcp__spark__<x>`) está na lista devolvida pelo `spark-mcp`
    /// e devolve o nome real `<x>` para a chamada MCP.
    pub(crate) fn resolve_allowed<'a>(&self, prefixed_name: &'a str) -> Option<&'a str> {
        let real = prefixed_name.strip_prefix(MCP_PREFIX)?;
        self.allowed.contains(real).then_some(real)
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.service.is_closed()
    }

    /// Executa uma ferramenta já validada no `spark-mcp`.
    /// Cancelar o future envia `notifications/cancelled` ao servidor (via `rmcp`).
    pub(crate) async fn call(
        &self,
        real_name: &str,
        arguments: JsonObject,
    ) -> Result<ToolOutput, ToolExecError> {
        let params = CallToolRequestParams::new(real_name.to_owned()).with_arguments(arguments);
        let result = self.service.call_tool(params).await.map_err(|e| match e {
            ServiceError::TransportClosed | ServiceError::TransportSend(_) => {
                ToolExecError::Fatal("O servidor de ferramentas encerrou inesperadamente.".into())
            }
            ServiceError::McpError(err) => ToolExecError::Tool(err.message.into_owned()),
            other => ToolExecError::Tool(other.to_string()),
        })?;

        let mut text_parts = Vec::new();
        let mut images = Vec::new();

        for block in result.content {
            match block {
                ContentBlock::Text(t) => {
                    if !t.text.is_empty() {
                        text_parts.push(t.text);
                    }
                }
                ContentBlock::Image(img) => {
                    images.push(ImageData {
                        mime_type: img.mime_type,
                        base64: img.data,
                    });
                }
                ContentBlock::Resource(res) => match res.resource {
                    ResourceContents::TextResourceContents { text, .. } if !text.is_empty() => {
                        text_parts.push(text);
                    }
                    _ => {}
                },
                _ => {}
            }
        }

        let mut text = text_parts.join("\n");
        if text.is_empty() {
            if !images.is_empty() {
                text = "Imagem capturada (enviada na mensagem seguinte).".into();
            } else if result.is_error == Some(true) {
                text = "A ferramenta retornou erro.".into();
            } else {
                text = "Ok.".into();
            }
        }

        Ok(ToolOutput { text, images })
    }
}
