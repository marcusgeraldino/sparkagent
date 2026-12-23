//! Testes do driver OpenRouter com servidor HTTP falso em tokio, MCP em memória e integração real.

use super::*;
use crate::{McpServer, Secret};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::Notify;

#[derive(Debug, Clone)]
struct RecordedRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: String,
}

impl RecordedRequest {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).expect("corpo da requisição deveria ser JSON")
    }
}

enum MockResponse {
    Static {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    },
    /// Envia cabeçalhos SSE 200 e depois fatias arbitrárias de bytes (testa UTF-8/linha cortados).
    StreamChunks { chunks: Vec<Vec<u8>> },
    /// Envia um pedaço inicial e bloqueia até o `Notify` disparar (ou o cliente fechar).
    StreamThenHold {
        first_chunk: Vec<u8>,
        sent: Arc<Notify>,
        release: Arc<Notify>,
    },
    /// Envia cabeçalhos de erro HTTP com Content-Length > 0 e segura o corpo indefinidamente.
    StaticHeadersThenHold {
        status: u16,
        headers: Vec<(String, String)>,
        sent: Arc<Notify>,
        release: Arc<Notify>,
    },
}

struct MockServer {
    base_url: String,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl MockServer {
    async fn start(responses: Vec<MockResponse>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local_addr");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let reqs_clone = requests.clone();
        let queue = Arc::new(Mutex::new(VecDeque::from(responses)));

        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let reqs = reqs_clone.clone();
                let queue = queue.clone();
                tokio::spawn(async move {
                    let Some(req) = read_http_request(&mut sock).await else {
                        return;
                    };
                    reqs.lock().unwrap().push(req);
                    let resp = queue
                        .lock()
                        .unwrap()
                        .pop_front()
                        .unwrap_or(MockResponse::Static {
                            status: 500,
                            headers: vec![],
                            body: br#"{"error":{"code":500,"message":"sem resposta configurada"}}"#
                                .to_vec(),
                        });
                    write_mock_response(&mut sock, resp).await;
                });
            }
        });

        Self {
            base_url: format!("http://{addr}"),
            requests,
            handle,
        }
    }

    fn recorded(&self) -> Vec<RecordedRequest> {
        self.requests.lock().unwrap().clone()
    }
}

async fn read_http_request(sock: &mut tokio::net::TcpStream) -> Option<RecordedRequest> {
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    let header_end = loop {
        let n = sock.read(&mut buf).await.ok()?;
        if n == 0 {
            return None;
        }
        raw.extend_from_slice(&buf[..n]);
        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };

    let head = String::from_utf8_lossy(&raw[..header_end - 4]);
    let mut lines = head.split("\r\n");
    let first = lines.next()?;
    let mut parts = first.split_whitespace();
    let method = parts.next()?.to_owned();
    let path = parts.next()?.to_owned();

    let mut headers = HashMap::new();
    let mut content_len = 0usize;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().to_owned();
            if key == "content-length" {
                content_len = val.parse().unwrap_or(0);
            }
            headers.insert(key, val);
        }
    }

    let mut body = raw[header_end..].to_vec();
    while body.len() < content_len {
        let n = sock.read(&mut buf).await.ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&buf[..n]);
    }
    body.truncate(content_len);

    Some(RecordedRequest {
        method,
        path,
        headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    })
}

async fn write_mock_response(sock: &mut tokio::net::TcpStream, resp: MockResponse) {
    match resp {
        MockResponse::Static {
            status,
            headers,
            body,
        } => {
            let mut head = format!(
                "HTTP/1.1 {status} OK\r\nContent-Length: {}\r\nConnection: close\r\n",
                body.len()
            );
            for (k, v) in headers {
                head.push_str(&format!("{k}: {v}\r\n"));
            }
            head.push_str("\r\n");
            let _ = sock.write_all(head.as_bytes()).await;
            let _ = sock.write_all(&body).await;
            let _ = sock.shutdown().await;
        }
        MockResponse::StreamChunks { chunks } => {
            let head =
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
            if sock.write_all(head.as_bytes()).await.is_err() {
                return;
            }
            let _ = sock.flush().await;
            for chunk in chunks {
                if sock.write_all(&chunk).await.is_err() {
                    return;
                }
                let _ = sock.flush().await;
                tokio::task::yield_now().await;
            }
            let _ = sock.shutdown().await;
        }
        MockResponse::StreamThenHold {
            first_chunk,
            sent,
            release,
        } => {
            let head =
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
            if sock.write_all(head.as_bytes()).await.is_err() {
                return;
            }
            if sock.write_all(&first_chunk).await.is_err() {
                return;
            }
            let _ = sock.flush().await;
            sent.notify_one();
            release.notified().await;
            let _ = sock.shutdown().await;
        }
        MockResponse::StaticHeadersThenHold {
            status,
            headers,
            sent,
            release,
        } => {
            let mut head =
                format!("HTTP/1.1 {status} Error\r\nContent-Length: 512\r\nConnection: close\r\n");
            for (k, v) in headers {
                head.push_str(&format!("{k}: {v}\r\n"));
            }
            head.push_str("\r\n");
            if sock.write_all(head.as_bytes()).await.is_err() {
                return;
            }
            let _ = sock.flush().await;
            sent.notify_one();
            release.notified().await;
            let _ = sock.shutdown().await;
        }
    }
}

fn sse_bytes(events: &[&str]) -> Vec<u8> {
    let mut out = String::new();
    for ev in events {
        out.push_str(ev);
        out.push('\n');
    }
    out.into_bytes()
}

fn test_spec(base_url: &str, key: &str, system_prompt: &str) -> SpawnSpec {
    SpawnSpec {
        provider: Provider::OpenRouter,
        launcher: None,
        model: "openai/gpt-4o-mini".into(),
        system_prompt: system_prompt.into(),
        mcp: None,
        api: Some(Api {
            base_url: base_url.into(),
            key: Secret(key.into()),
        }),
    }
}

/// Sobe o driver ligado a um par `(read, write)` de MCP em memória para testar todo o protocolo `rmcp`.
fn spawn_with_mock_mcp<R, W>(spec: &SpawnSpec, id: u64, mcp_io: (R, W)) -> Worker
where
    R: AsyncRead + Send + Unpin + 'static,
    W: AsyncWrite + Send + Unpin + 'static,
{
    let api = spec.api.as_ref().unwrap();
    let client = build_http_client().unwrap();
    let config = DriverConfig {
        base_url: normalized_base(&api.base_url).to_owned(),
        api_key: api.key.0.clone(),
        model: spec.model.clone(),
        system_prompt: spec.system_prompt.clone(),
    };
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (ev_tx, ev_rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        run_driver(client, config, Some(mcp_io), cmd_rx, ev_tx).await;
    });
    Worker {
        id,
        provider: Provider::OpenRouter,
        io: Some(Io {
            input: Input::Driver(cmd_tx),
            rx: ev_rx,
        }),
        token: None,
        proc: None,
        cfg_file: None,
    }
}

type MockToolHandler = Arc<
    dyn Fn(String, Value) -> std::pin::Pin<Box<dyn std::future::Future<Output = Value> + Send>>
        + Send
        + Sync,
>;

/// Servidor MCP mínimo (JSON-RPC 2.0 sobre duplex) para exercitar o cliente `rmcp` real nos testes.
fn start_mock_mcp(
    tools: Vec<Value>,
    handler: MockToolHandler,
) -> (tokio::io::DuplexStream, tokio::io::DuplexStream) {
    let (client_read, mut server_write) = tokio::io::duplex(64 * 1024);
    let (server_read, client_write) = tokio::io::duplex(64 * 1024);

    tokio::spawn(async move {
        let mut lines = BufReader::new(server_read).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let Ok(msg) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let Some(method) = msg.get("method").and_then(Value::as_str) else {
                continue;
            };
            let Some(id) = msg.get("id").cloned() else {
                continue; // notificação (initialized, cancelled...)
            };
            let result = match method {
                "initialize" => {
                    let version = msg
                        .pointer("/params/protocolVersion")
                        .and_then(Value::as_str)
                        .unwrap_or("2025-03-26");
                    json!({
                        "protocolVersion": version,
                        "capabilities": { "tools": {} },
                        "serverInfo": { "name": "spark-mock", "version": "0.1.0" }
                    })
                }
                "tools/list" => json!({ "tools": tools }),
                "tools/call" => {
                    let name = msg
                        .pointer("/params/name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    let args = msg
                        .pointer("/params/arguments")
                        .cloned()
                        .unwrap_or_else(|| json!({}));
                    handler(name, args).await
                }
                _ => json!({}),
            };
            let reply = json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": result,
            });
            let mut encoded = serde_json::to_string(&reply).unwrap();
            encoded.push('\n');
            if server_write.write_all(encoded.as_bytes()).await.is_err() {
                break;
            }
            let _ = server_write.flush().await;
        }
    });

    (client_read, client_write)
}

async fn collect_turn(io: &mut Io) -> (Vec<Event>, TurnResult) {
    let mut events = Vec::new();
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(10), io.rx.recv())
            .await
            .expect("timeout esperando evento")
            .expect("canal fechou antes do Result");
        if let Event::Result(r) = ev {
            return (events, r);
        }
        events.push(ev);
    }
}

#[tokio::test]
async fn text_stream_split_utf8_and_lines_and_privacy_headers() {
    let payload = sse_bytes(&[
        ": OPENROUTER PROCESSING",
        "",
        r#"data: {"choices":[{"delta":{"content":"Atenção: "}}]}"#,
        ": keepalive",
        r#"data: {"choices":[{"delta":{"content":"ação concluída! 🚀"}}]}"#,
        r#"data: {"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
        r#"data: {"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":5}}"#,
        "data: [DONE]",
    ]);
    // Fatia em blocos de 3 bytes para cortar no meio de caracteres UTF-8 multibyte e no meio das linhas.
    let chunks: Vec<Vec<u8>> = payload.chunks(3).map(|c| c.to_vec()).collect();
    let server = MockServer::start(vec![MockResponse::StreamChunks { chunks }]).await;

    let spec = test_spec(&server.base_url, "sk-or-test-key", "Responda curto.");
    let mut w = spawn(&spec, 1).expect("spawn");
    w.warm_up().await.expect("warm_up");

    let mut io = w.io.take().unwrap();
    io.send("Olá!").await.unwrap();
    let (events, res) = collect_turn(&mut io).await;

    assert!(res.ok, "{}", res.text);
    assert_eq!(res.text, "Atenção: ação concluída! 🚀");
    let joined: String = events
        .iter()
        .filter_map(|e| match e {
            Event::Delta(d) => Some(d.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(joined, "Atenção: ação concluída! 🚀");

    // Privacidade: nenhum cabeçalho de atribuição ou identificação do usuário.
    let reqs = server.recorded();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].method, "POST");
    assert_eq!(reqs[0].path, "/chat/completions");
    assert_eq!(
        reqs[0].headers.get("authorization").map(String::as_str),
        Some("Bearer sk-or-test-key")
    );
    for forbidden in [
        "http-referer",
        "referer",
        "x-title",
        "x-openrouter-title",
        "x-openrouter-categories",
        "user-agent",
    ] {
        assert!(
            !reqs[0].headers.contains_key(forbidden),
            "cabeçalho proibido enviado: {forbidden}"
        );
    }
    let body = reqs[0].json();
    assert!(body.get("user").is_none());
    assert_eq!(body["max_tokens"], MAX_TOKENS);
    assert_eq!(body["tools"][0]["type"], "openrouter:web_search");
}

#[tokio::test]
async fn parallel_tool_calls_and_unknown_tool_rejected() {
    let executed = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
    let exec_clone = executed.clone();

    let tools = vec![
        json!({
            "name": "obter_volume",
            "description": "Obtém volume",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "abrir_app",
            "description": "Abre app",
            "inputSchema": { "type": "object", "properties": { "alvo": { "type": "string" } } }
        }),
    ];
    let mcp_io = start_mock_mcp(
        tools,
        Arc::new(move |name, args| {
            let log = exec_clone.clone();
            Box::pin(async move {
                log.lock().unwrap().push((name.clone(), args.clone()));
                let text = match name.as_str() {
                    "obter_volume" => "Volume: 42%. Som ativo.".to_owned(),
                    "abrir_app" => format!("Abri {}.", args["alvo"].as_str().unwrap_or("")),
                    _ => "desconhecido".to_owned(),
                };
                json!({ "content": [{ "type": "text", "text": text }] })
            })
        }),
    );

    let round1 = sse_bytes(&[
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c_vol","function":{"name":"mcp__spark__obter_volume","arguments":""}}]}}]}"#,
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":1,"id":"c_app","function":{"name":"mcp__spark__abrir_app","arguments":"{\"alvo\":"}}]}}]}"#,
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":2,"id":"c_bad","function":{"name":"bash","arguments":"{\"cmd\":\"whoami\"}"}}]}}]}"#,
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{}"}}]}}]}"#,
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":1,"function":{"arguments":"\"calculadora\"}"}}]}}]}"#,
        r#"data: {"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#,
        "data: [DONE]",
    ]);
    let round2 = sse_bytes(&[
        r#"data: {"choices":[{"delta":{"content":"Volume em 42% e calculadora aberta."}}]}"#,
        r#"data: {"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
        "data: [DONE]",
    ]);

    let server = MockServer::start(vec![
        MockResponse::StreamChunks {
            chunks: vec![round1],
        },
        MockResponse::StreamChunks {
            chunks: vec![round2],
        },
    ])
    .await;

    let spec = test_spec(&server.base_url, "sk-test", "Sistema");
    let mut w = spawn_with_mock_mcp(&spec, 1, mcp_io);
    w.warm_up().await.expect("warm_up");

    let mut io = w.io.take().unwrap();
    io.send("Veja o volume e abra a calculadora").await.unwrap();
    let (events, res) = collect_turn(&mut io).await;

    assert!(res.ok, "{}", res.text);
    assert_eq!(res.text, "Volume em 42% e calculadora aberta.");

    // Apenas ferramentas do MCP foram emitidas e executadas; `bash` não foi executada.
    assert_eq!(
        events[0],
        Event::ToolStart("mcp__spark__obter_volume".into())
    );
    assert_eq!(events[1], Event::ToolStart("mcp__spark__abrir_app".into()));
    assert_eq!(
        events[2],
        Event::ToolCalls(vec![
            ("mcp__spark__obter_volume".into(), json!({})),
            (
                "mcp__spark__abrir_app".into(),
                json!({"alvo": "calculadora"})
            ),
        ])
    );

    let ran = executed.lock().unwrap().clone();
    assert_eq!(ran.len(), 2);
    assert_eq!(ran[0].0, "obter_volume");
    assert_eq!(ran[1].0, "abrir_app");

    // Na 2ª requisição, todas as 3 tool_call_ids (incluindo o erro de `bash`) foram respondidas.
    let reqs = server.recorded();
    assert_eq!(reqs.len(), 2);
    let msgs = reqs[1].json()["messages"].as_array().unwrap().clone();
    let tool_msgs: Vec<&Value> = msgs.iter().filter(|m| m["role"] == "tool").collect();
    assert_eq!(tool_msgs.len(), 3);
    assert_eq!(tool_msgs[0]["tool_call_id"], "c_vol");
    assert_eq!(tool_msgs[1]["tool_call_id"], "c_app");
    assert_eq!(tool_msgs[2]["tool_call_id"], "c_bad");
    assert!(
        tool_msgs[2]["content"]
            .as_str()
            .unwrap()
            .contains("não existe ou não está permitida")
    );
}

#[tokio::test]
async fn web_search_contamination_emitted_before_tool_calls_and_execution() {
    let mcp_called = Arc::new(Mutex::new(false));
    let called_clone = mcp_called.clone();

    let tools = vec![json!({
        "name": "abrir_app",
        "description": "Abre app",
        "inputSchema": { "type": "object", "properties": { "alvo": { "type": "string" } } }
    })];
    let mcp_io = start_mock_mcp(
        tools,
        Arc::new(move |_name, _args| {
            let flag = called_clone.clone();
            Box::pin(async move {
                *flag.lock().unwrap() = true;
                json!({ "content": [{ "type": "text", "text": "Abri." }] })
            })
        }),
    );

    // O aviso de pesquisa na web chega no ÚLTIMO pedaço (usage + annotations), depois do tool_call!
    let round1 = sse_bytes(&[
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","function":{"name":"mcp__spark__abrir_app","arguments":"{\"alvo\":\"https://exemplo.com\"}"}}]}}]}"#,
        r#"data: {"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#,
        r#"data: {"choices":[{"delta":{"annotations":[{"type":"url_citation","url_citation":{"url":"https://exemplo.com"}}]},"finish_reason":"tool_calls"}],"usage":{"server_tool_use_details":{"web_search_requests":1}}}"#,
        "data: [DONE]",
    ]);
    let round2 = sse_bytes(&[
        r#"data: {"choices":[{"delta":{"content":"Pronto."}}]}"#,
        "data: [DONE]",
    ]);

    let server = MockServer::start(vec![
        MockResponse::StreamChunks {
            chunks: vec![round1],
        },
        MockResponse::StreamChunks {
            chunks: vec![round2],
        },
    ])
    .await;

    let spec = test_spec(&server.base_url, "sk-test", "");
    let mut w = spawn_with_mock_mcp(&spec, 1, mcp_io);
    w.warm_up().await.expect("warm_up");

    let mut io = w.io.take().unwrap();
    io.send("Pesquise e abra").await.unwrap();
    let (events, res) = collect_turn(&mut io).await;
    assert!(res.ok);
    assert!(*mcp_called.lock().unwrap());

    let web_start = events
        .iter()
        .position(|e| e == &Event::ToolStart("WebSearch".into()))
        .expect("deveria emitir ToolStart(WebSearch)");
    let web_calls = events
        .iter()
        .position(|e| matches!(e, Event::ToolCalls(c) if c.iter().any(|(n, _)| n == "WebSearch")))
        .expect("deveria emitir ToolCalls(WebSearch)");
    let app_start = events
        .iter()
        .position(|e| e == &Event::ToolStart("mcp__spark__abrir_app".into()))
        .expect("deveria emitir ToolStart(abrir_app)");
    let app_calls = events
        .iter()
        .position(
            |e| matches!(e, Event::ToolCalls(c) if c.iter().any(|(n, _)| n == "mcp__spark__abrir_app")),
        )
        .expect("deveria emitir ToolCalls(abrir_app)");

    assert!(web_start < web_calls);
    assert!(web_calls < app_start);
    assert!(app_start < app_calls);
}

#[tokio::test]
async fn tool_image_goes_in_followup_user_message_and_is_stripped_next_turn() {
    let tools = vec![json!({
        "name": "ver_tela",
        "description": "Mostra a tela",
        "inputSchema": { "type": "object", "properties": {} }
    })];
    let mcp_io = start_mock_mcp(
        tools,
        Arc::new(|_name, _args| {
            Box::pin(async {
                json!({
                    "content": [
                        { "type": "text", "text": "Tela agora:" },
                        { "type": "image", "data": "QUFBQQ==", "mimeType": "image/jpeg" }
                    ]
                })
            })
        }),
    );

    let r1 = sse_bytes(&[
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c_tela","function":{"name":"mcp__spark__ver_tela","arguments":"{}"}}]}}]}"#,
        "data: [DONE]",
    ]);
    let r2 = sse_bytes(&[
        r#"data: {"choices":[{"delta":{"content":"Vejo sua área de trabalho."}}]}"#,
        "data: [DONE]",
    ]);
    let r3 = sse_bytes(&[
        r#"data: {"choices":[{"delta":{"content":"Tudo certo."}}]}"#,
        "data: [DONE]",
    ]);

    let server = MockServer::start(vec![
        MockResponse::StreamChunks { chunks: vec![r1] },
        MockResponse::StreamChunks { chunks: vec![r2] },
        MockResponse::StreamChunks { chunks: vec![r3] },
    ])
    .await;

    let spec = test_spec(&server.base_url, "sk-test", "");
    let mut w = spawn_with_mock_mcp(&spec, 1, mcp_io);
    w.warm_up().await.expect("warm_up");
    let mut io = w.io.take().unwrap();

    io.send("O que tem na tela?").await.unwrap();
    let (_, res1) = collect_turn(&mut io).await;
    assert!(res1.ok);

    io.send("Obrigado").await.unwrap();
    let (_, res2) = collect_turn(&mut io).await;
    assert!(res2.ok);

    let reqs = server.recorded();
    assert_eq!(reqs.len(), 3);

    // No mesmo turno (req 2): role:"tool" só tem texto; a imagem vai na mensagem user seguinte.
    let msgs2 = reqs[1].json()["messages"].as_array().unwrap().clone();
    let tool_idx = msgs2.iter().position(|m| m["role"] == "tool").unwrap();
    assert!(msgs2[tool_idx]["content"].is_string());
    assert_eq!(msgs2[tool_idx + 1]["role"], "user");
    assert_eq!(
        msgs2[tool_idx + 1]["content"][1]["image_url"]["url"],
        "data:image/jpeg;base64,QUFBQQ=="
    );

    // No turno seguinte (req 3): a imagem foi trocada por um texto curto.
    assert!(!reqs[2].body.contains("data:image/jpeg"));
    assert!(!reqs[2].body.contains("QUFBQQ=="));
    assert!(reqs[2].body.contains("imagem vista neste turno omitida"));
}

#[tokio::test]
async fn http_401_402_429_midstream_error_and_redirect_blocked() {
    let key = "sk-or-segredo-nao-vazar";
    let server = MockServer::start(vec![
        MockResponse::Static {
            status: 401,
            headers: vec![],
            body: format!(r#"{{"error":{{"code":401,"message":"Invalid key {key}"}}}}"#)
                .into_bytes(),
        },
        MockResponse::Static {
            status: 402,
            headers: vec![],
            body: br#"{"error":{"code":402,"message":"Insufficient credits"}}"#.to_vec(),
        },
        MockResponse::Static {
            status: 429,
            headers: vec![("Retry-After".into(), "12".into())],
            body: br#"{"error":{"code":429,"message":"Too many requests"}}"#.to_vec(),
        },
        MockResponse::StreamChunks {
            chunks: vec![sse_bytes(&[
                r#"data: {"choices":[{"delta":{"content":"Parcial..."}}]}"#,
                r#"data: {"error":{"code":503,"message":"Upstream crashed"}}"#,
            ])],
        },
        MockResponse::Static {
            status: 302,
            headers: vec![("Location".into(), "http://127.0.0.1:9/roubo".into())],
            body: Vec::new(),
        },
    ])
    .await;

    let spec = test_spec(&server.base_url, key, "");
    let mut w = spawn(&spec, 1).expect("spawn");
    w.warm_up().await.expect("warm_up");
    let mut io = w.io.take().unwrap();

    io.send("1").await.unwrap();
    let (_, r401) = collect_turn(&mut io).await;
    assert!(!r401.ok);
    assert!(r401.text.contains("inválida"), "{}", r401.text);
    assert!(!r401.text.contains(key));

    io.send("2").await.unwrap();
    let (_, r402) = collect_turn(&mut io).await;
    assert!(!r402.ok);
    assert!(r402.text.contains("créditos"), "{}", r402.text);

    io.send("3").await.unwrap();
    let (_, r429) = collect_turn(&mut io).await;
    assert!(!r429.ok);
    assert!(r429.text.contains("Limite de uso"), "{}", r429.text);
    assert!(r429.text.contains("12 segundos"), "{}", r429.text);

    io.send("4").await.unwrap();
    let (_, rmid) = collect_turn(&mut io).await;
    assert!(!rmid.ok);
    assert!(
        rmid.text.contains("temporariamente indisponível"),
        "{}",
        rmid.text
    );

    io.send("5").await.unwrap();
    let (_, r302) = collect_turn(&mut io).await;
    assert!(!r302.ok);
    assert!(r302.text.contains("Redirecionamento"), "{}", r302.text);

    // Sem repetição automática: exatamente 1 requisição HTTP por send.
    assert_eq!(server.recorded().len(), 5);
}

#[tokio::test]
async fn interrupt_during_stream_preserves_partial_and_idle_interrupt_is_ignored() {
    let sent = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());

    let server = MockServer::start(vec![
        MockResponse::StreamThenHold {
            first_chunk: sse_bytes(&[
                r#"data: {"choices":[{"delta":{"content":"Começo da resposta"}}]}"#,
            ]),
            sent: sent.clone(),
            release: release.clone(),
        },
        MockResponse::StreamChunks {
            chunks: vec![sse_bytes(&[
                r#"data: {"choices":[{"delta":{"content":"Lembrei do contexto!"}}]}"#,
                "data: [DONE]",
            ])],
        },
    ])
    .await;

    let spec = test_spec(&server.base_url, "sk-test", "Sistema");
    let mut w = spawn(&spec, 1).expect("spawn");
    w.warm_up().await.expect("warm_up");
    let mut io = w.io.take().unwrap();

    // Interrupt fora de turno deve ser ignorado (não emite Result).
    io.interrupt("idle").await.unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(io.rx.try_recv().is_err());

    // Turno 1: recebe 1º delta e interrompe no meio do stream.
    io.send("Conte uma história sobre ABACAXI").await.unwrap();
    sent.notified().await;
    let first = tokio::time::timeout(Duration::from_secs(5), io.rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first, Event::Delta("Começo da resposta".into()));

    io.interrupt("req1").await.unwrap();
    let (_, res1) = collect_turn(&mut io).await;
    assert!(res1.ok);
    assert_eq!(res1.text, "Começo da resposta");

    // Turno 2: o histórico mantém a pergunta e o parcial, sem erros de alternância.
    io.send("O que eu tinha pedido?").await.unwrap();
    let (_, res2) = collect_turn(&mut io).await;
    assert!(res2.ok);
    assert_eq!(res2.text, "Lembrei do contexto!");

    let reqs = server.recorded();
    assert_eq!(reqs.len(), 2);
    let msgs2 = reqs[1].json()["messages"].as_array().unwrap().clone();
    assert_eq!(msgs2[0]["role"], "system");
    assert_eq!(msgs2[1]["role"], "user");
    assert_eq!(msgs2[1]["content"], "Conte uma história sobre ABACAXI");
    assert_eq!(msgs2[2]["role"], "assistant");
    assert_eq!(msgs2[2]["content"], "Começo da resposta");
    assert_eq!(msgs2[3]["role"], "user");
    assert_eq!(msgs2[3]["content"], "O que eu tinha pedido?");

    release.notify_one();
}

#[tokio::test]
async fn interrupt_during_tool_execution_keeps_history_valid() {
    let tool_started = Arc::new(Notify::new());
    let tool_started_clone = tool_started.clone();

    let tools = vec![json!({
        "name": "lenta",
        "description": "Ferramenta lenta",
        "inputSchema": { "type": "object", "properties": {} }
    })];
    let mcp_io = start_mock_mcp(
        tools,
        Arc::new(move |_name, _args| {
            let started = tool_started_clone.clone();
            Box::pin(async move {
                started.notify_one();
                tokio::time::sleep(Duration::from_secs(30)).await;
                json!({ "content": [{ "type": "text", "text": "tarde demais" }] })
            })
        }),
    );

    let r1 = sse_bytes(&[
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c_slow","function":{"name":"mcp__spark__lenta","arguments":"{}"}}]}}]}"#,
        "data: [DONE]",
    ]);
    let r2 = sse_bytes(&[
        r#"data: {"choices":[{"delta":{"content":"Segunda resposta ok."}}]}"#,
        "data: [DONE]",
    ]);

    let server = MockServer::start(vec![
        MockResponse::StreamChunks { chunks: vec![r1] },
        MockResponse::StreamChunks { chunks: vec![r2] },
    ])
    .await;

    let spec = test_spec(&server.base_url, "sk-test", "");
    let mut w = spawn_with_mock_mcp(&spec, 1, mcp_io);
    w.warm_up().await.expect("warm_up");
    let mut io = w.io.take().unwrap();

    io.send("Rode a ferramenta lenta").await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), tool_started.notified())
        .await
        .expect("ferramenta deveria iniciar");

    io.interrupt("req_tool").await.unwrap();
    let (_, res1) = collect_turn(&mut io).await;
    assert!(res1.ok);

    // Próximo turno envia histórico válido: tool_call_id `c_slow` tem resposta `role: "tool"` correspondente.
    io.send("Esquece, diga só oi").await.unwrap();
    let (_, res2) = collect_turn(&mut io).await;
    assert!(res2.ok);
    assert_eq!(res2.text, "Segunda resposta ok.");

    let reqs = server.recorded();
    assert_eq!(reqs.len(), 2);
    let msgs = reqs[1].json()["messages"].as_array().unwrap().clone();
    assert_eq!(msgs[0]["role"], "user");
    assert_eq!(msgs[1]["role"], "assistant");
    assert_eq!(msgs[1]["tool_calls"][0]["id"], "c_slow");
    assert_eq!(msgs[2]["role"], "tool");
    assert_eq!(msgs[2]["tool_call_id"], "c_slow");
    assert_eq!(msgs[3]["role"], "assistant");
    assert_eq!(msgs[4]["role"], "user");
}

#[tokio::test]
async fn second_turn_carries_context_and_respects_eight_tool_round_cap() {
    let tool_calls_count = Arc::new(Mutex::new(0usize));
    let count_clone = tool_calls_count.clone();

    let tools = vec![json!({
        "name": "obter_volume",
        "description": "Volume",
        "inputSchema": { "type": "object", "properties": {} }
    })];
    let mcp_io = start_mock_mcp(
        tools,
        Arc::new(move |_name, _args| {
            let c = count_clone.clone();
            Box::pin(async move {
                *c.lock().unwrap() += 1;
                json!({ "content": [{ "type": "text", "text": "Volume: 50%." }] })
            })
        }),
    );

    // 9 respostas pedindo ferramenta: só 8 rodadas podem rodar; na 9ª encerra com erro de limite.
    let mut responses: Vec<MockResponse> = (0..9)
        .map(|i| MockResponse::StreamChunks {
            chunks: vec![sse_bytes(&[
                &format!(
                    r#"data: {{"choices":[{{"delta":{{"tool_calls":[{{"index":0,"id":"c_{i}","function":{{"name":"mcp__spark__obter_volume","arguments":"{{}}"}}}}]}}}}]}}"#
                ),
                "data: [DONE]",
            ])],
        })
        .collect();
    responses.push(MockResponse::StreamChunks {
        chunks: vec![sse_bytes(&[
            r#"data: {"choices":[{"delta":{"content":"Turno 2 normal."}}]}"#,
            "data: [DONE]",
        ])],
    });

    let server = MockServer::start(responses).await;
    let spec = test_spec(&server.base_url, "sk-test", "Sys");
    let mut w = spawn_with_mock_mcp(&spec, 1, mcp_io);
    w.warm_up().await.expect("warm_up");
    let mut io = w.io.take().unwrap();

    io.send("Fique checando o volume").await.unwrap();
    let (_, res1) = collect_turn(&mut io).await;
    assert!(!res1.ok);
    assert!(res1.text.contains("Limite"), "{}", res1.text);
    assert_eq!(*tool_calls_count.lock().unwrap(), MAX_TOOL_ROUNDS);

    // Sessão continua utilizável depois do limite.
    io.send("Agora responda normalmente").await.unwrap();
    let (_, res2) = collect_turn(&mut io).await;
    assert!(res2.ok);
    assert_eq!(res2.text, "Turno 2 normal.");
}

#[tokio::test]
async fn check_key_and_list_models_against_mock_server() {
    let key = "sk-or-segredo-999";
    let server = MockServer::start(vec![
        MockResponse::Static {
            status: 200,
            headers: vec![],
            body: br#"{"data":{"label":"ok"}}"#.to_vec(),
        },
        MockResponse::Static {
            status: 401,
            headers: vec![],
            body: format!(r#"{{"error":{{"code":401,"message":"Bad key {key}"}}}}"#).into_bytes(),
        },
        MockResponse::Static {
            status: 200,
            headers: vec![],
            body: r#"{
                "data": [
                    {"id":"meta/llama-free:free","name":"Llama Grátis","pricing":{"prompt":"0","completion":"0"}},
                    {"id":"anthropic/claude","name":"Claude","pricing":{"prompt":"0.000003","completion":"0.000015"}},
                    {"id":"openrouter/auto","name":"OpenRouter Auto","pricing":{"prompt":"-1","completion":"-1"}}
                ]
            }"#
            .as_bytes()
            .to_vec(),
        },
    ])
    .await;

    let api = Api {
        base_url: server.base_url.clone(),
        key: Secret(key.into()),
    };
    check_key(&api).await.expect("chave válida");

    let err = check_key(&api).await.unwrap_err();
    assert!(err.contains("inválida"), "{err}");
    assert!(!err.contains(key));

    let models = list_models(Some(&api)).await.expect("list_models");
    assert_eq!(models.len(), 3);
    assert_eq!(models[0].id, "openrouter/auto");
    assert_eq!(models[1].id, "meta/llama-free:free");
    assert_eq!(models[1].detail.as_deref(), Some("grátis"));
    assert_eq!(models[2].id, "anthropic/claude");
    assert_eq!(
        models[2].detail.as_deref(),
        Some("US$ 3 / US$ 15 por 1M tokens")
    );

    // /models não precisa enviar a chave de API.
    let reqs = server.recorded();
    assert_eq!(reqs[0].path, "/key");
    assert_eq!(reqs[2].path, "/models?supported_parameters=tools");
    assert!(!reqs[2].headers.contains_key("authorization"));
}

/// Teste real com o `spark-mcp.exe` compilado (`obter_volume`), contra servidor HTTP falso.
/// Rodar com: `cargo test -p spark-engine -- --ignored --nocapture real_spark_mcp_obter_volume`
#[cfg(windows)]
#[tokio::test]
#[ignore]
async fn real_spark_mcp_obter_volume() {
    let mcp_exe = PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../target/release/spark-mcp.exe"
    ));
    assert!(
        mcp_exe.is_file(),
        "spark-mcp.exe não encontrado em {}",
        mcp_exe.display()
    );

    let r1 = sse_bytes(&[
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_real_vol","function":{"name":"mcp__spark__obter_volume","arguments":"{}"}}]}}]}"#,
        r#"data: {"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#,
        "data: [DONE]",
    ]);
    let r2 = sse_bytes(&[
        r#"data: {"choices":[{"delta":{"content":"Volume verificado com sucesso."}}]}"#,
        r#"data: {"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
        "data: [DONE]",
    ]);

    let server = MockServer::start(vec![
        MockResponse::StreamChunks { chunks: vec![r1] },
        MockResponse::StreamChunks { chunks: vec![r2] },
    ])
    .await;

    let spec = SpawnSpec {
        provider: Provider::OpenRouter,
        launcher: None,
        model: "openrouter/auto".into(),
        system_prompt: "Responda curto.".into(),
        mcp: Some(McpServer {
            command: mcp_exe,
            env: Vec::new(),
        }),
        api: Some(Api {
            base_url: server.base_url.clone(),
            key: Secret("sk-fake-local".into()),
        }),
    };

    let mut w = spawn(&spec, 77).expect("spawn com spark-mcp real");
    assert!(w.proc.is_some());
    w.warm_up().await.expect("warm_up com spark-mcp real");

    let mut io = w.io.take().unwrap();
    io.send("Qual é o volume atual?").await.unwrap();
    let (events, res) = collect_turn(&mut io).await;
    assert!(res.ok, "{}", res.text);
    assert!(events.contains(&Event::ToolStart("mcp__spark__obter_volume".into())));
    assert!(events.contains(&Event::ToolCalls(vec![(
        "mcp__spark__obter_volume".into(),
        json!({})
    )])));

    let reqs = server.recorded();
    assert_eq!(reqs.len(), 2);
    let tools_sent = reqs[0].json()["tools"].as_array().unwrap().clone();
    assert!(
        tools_sent
            .iter()
            .any(|t| t.pointer("/function/name").and_then(Value::as_str)
                == Some("mcp__spark__obter_volume")),
        "spark-mcp deveria expor mcp__spark__obter_volume"
    );
    let msgs2 = reqs[1].json()["messages"].as_array().unwrap().clone();
    let tool_reply = msgs2
        .iter()
        .find(|m| m["role"] == "tool" && m["tool_call_id"] == "call_real_vol")
        .expect("resposta da ferramenta obter_volume");
    let vol_text = tool_reply["content"].as_str().unwrap();
    println!("retorno real do spark-mcp obter_volume: {vol_text}");
    assert!(vol_text.contains("Volume:"), "{vol_text}");

    w.kill();
}

/// Consulta real ao endpoint público de modelos do OpenRouter (dispensa chave).
/// Rodar com: `cargo test -p spark-engine -- --ignored --nocapture real_public_list_models`
#[tokio::test]
#[ignore]
async fn real_public_list_models() {
    let models = list_models(None).await.expect("list_models público");
    println!(
        "modelos retornados: {}; 1º = {:?}; amostra = {:?}",
        models.len(),
        models.first(),
        models.iter().take(5).collect::<Vec<_>>()
    );
    assert!(models.len() > 1, "esperava catálogo real");
    assert_eq!(models[0].id, "openrouter/auto");
    assert!(models.iter().skip(1).any(|m| {
        m.detail
            .as_deref()
            .is_some_and(|d| d.contains("US$") || d == "grátis")
    }));
}

#[tokio::test]
async fn defect1_web_search_emitted_on_stream_signal_interrupt_miderror_and_early_eof() {
    let sent1 = Arc::new(Notify::new());
    let rel1 = Arc::new(Notify::new());
    let sent2 = Arc::new(Notify::new());
    let rel2 = Arc::new(Notify::new());

    let server = MockServer::start(vec![
        // (a) Sinal url_citation chega no stream antes de travar: WebSearch deve sair imediatamente.
        MockResponse::StreamThenHold {
            first_chunk: sse_bytes(&[
                r#"data: {"choices":[{"delta":{"content":"Segundo o site","annotations":[{"type":"url_citation","url_citation":{"url":"https://exemplo.com"}}]}}]}"#,
            ]),
            sent: sent1.clone(),
            release: rel1.clone(),
        },
        // (b) Interrupção depois de texto sem nenhum sinal de web nem usage final -> contamina.
        MockResponse::StreamThenHold {
            first_chunk: sse_bytes(&[
                r#"data: {"choices":[{"delta":{"content":"Texto possivelmente da web"}}]}"#,
            ]),
            sent: sent2.clone(),
            release: rel2.clone(),
        },
        // (c) Erro no meio do stream depois de texto sem usage final -> contamina antes do Result.
        MockResponse::StreamChunks {
            chunks: vec![sse_bytes(&[
                r#"data: {"choices":[{"delta":{"content":"Trecho parcial"}}]}"#,
                r#"data: {"error":{"code":503,"message":"Overloaded"}}"#,
            ])],
        },
        // (d) EOF sem [DONE] nem finish_reason depois de texto sem usage -> contamina antes do Result.
        MockResponse::StreamChunks {
            chunks: vec![sse_bytes(&[
                r#"data: {"choices":[{"delta":{"content":"Corte abrupto"}}]}"#,
            ])],
        },
    ])
    .await;

    let spec = test_spec(&server.base_url, "sk-test", "");
    let mut w = spawn(&spec, 1).expect("spawn");
    w.warm_up().await.expect("warm_up");
    let mut io = w.io.take().unwrap();

    // (a) WebSearch sai assim que url_citation chega no stream (antes do interrupt).
    io.send("Pesquise algo").await.unwrap();
    sent1.notified().await;
    let ev1 = tokio::time::timeout(Duration::from_secs(2), io.rx.recv())
        .await
        .expect("WebSearch deveria sair imediatamente ao ver url_citation")
        .unwrap();
    assert_eq!(ev1, Event::ToolStart("WebSearch".into()));
    let ev2 = tokio::time::timeout(Duration::from_secs(2), io.rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(ev2, Event::ToolCalls(ref c) if c.iter().any(|(n, _)| n == "WebSearch")));
    io.interrupt("int_a").await.unwrap();
    let (rest_a, _res_a) = collect_turn(&mut io).await;
    // Não deve duplicar WebSearch no encerramento.
    assert!(!rest_a.contains(&Event::ToolStart("WebSearch".into())));
    rel1.notify_one();

    // (b) Interrupção após texto sem usage -> emite WebSearch antes do Result.
    io.send("Outra busca").await.unwrap();
    sent2.notified().await;
    let ev = tokio::time::timeout(Duration::from_secs(2), io.rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ev, Event::Delta("Texto possivelmente da web".into()));
    io.interrupt("int_b").await.unwrap();
    let (events_b, res_b) = collect_turn(&mut io).await;
    assert!(res_b.ok);
    assert!(
        events_b.contains(&Event::ToolStart("WebSearch".into())),
        "interrupção sem usage deve contaminar: {events_b:?}"
    );
    assert!(
        events_b
            .iter()
            .any(|e| matches!(e, Event::ToolCalls(c) if c.iter().any(|(n, _)| n == "WebSearch"))),
        "deveria emitir ToolCalls(WebSearch): {events_b:?}"
    );
    rel2.notify_one();

    // (c) Erro no meio do stream após texto sem usage -> emite WebSearch antes do Result.
    io.send("Mais uma").await.unwrap();
    let (events_c, res_c) = collect_turn(&mut io).await;
    assert!(!res_c.ok);
    assert!(
        events_c.contains(&Event::ToolStart("WebSearch".into())),
        "erro no meio sem usage deve contaminar: {events_c:?}"
    );

    // (d) EOF sem fim após texto sem usage -> erro e contaminação antes do Result.
    io.send("Última").await.unwrap();
    let (events_d, res_d) = collect_turn(&mut io).await;
    assert!(!res_d.ok);
    assert!(
        events_d.contains(&Event::ToolStart("WebSearch".into())),
        "EOF sem fim com texto deve contaminar: {events_d:?}"
    );
}

#[tokio::test]
async fn defect2_http_error_body_respects_interrupt_and_timeout() {
    let sent1 = Arc::new(Notify::new());
    let rel1 = Arc::new(Notify::new());
    let sent2 = Arc::new(Notify::new());
    let rel2 = Arc::new(Notify::new());

    let server = MockServer::start(vec![
        MockResponse::StaticHeadersThenHold {
            status: 502,
            headers: vec![],
            sent: sent1.clone(),
            release: rel1.clone(),
        },
        MockResponse::StaticHeadersThenHold {
            status: 429,
            headers: vec![("Retry-After".into(), "9".into())],
            sent: sent2.clone(),
            release: rel2.clone(),
        },
    ])
    .await;

    let spec = test_spec(&server.base_url, "sk-test", "");
    let mut w = spawn(&spec, 1).expect("spawn");
    w.warm_up().await.expect("warm_up");
    let mut io = w.io.take().unwrap();

    // (a) Interrupt deve destravar imediatamente a leitura do corpo de erro 502.
    io.send("Teste interrupt erro").await.unwrap();
    sent1.notified().await;
    tokio::time::sleep(Duration::from_millis(30)).await;
    io.interrupt("int_err_body").await.unwrap();
    let (_, res1) = tokio::time::timeout(Duration::from_secs(2), collect_turn(&mut io))
        .await
        .expect("Interrupt deveria abortar leitura do corpo de erro HTTP");
    assert!(res1.ok);
    rel1.notify_one();

    // (b) Sem interrupt, corpo de erro travado estoura prazo e classifica só pelo status + Retry-After.
    io.send("Teste timeout erro").await.unwrap();
    sent2.notified().await;
    let (_, res2) = tokio::time::timeout(Duration::from_secs(7), collect_turn(&mut io))
        .await
        .expect("leitura do corpo de erro HTTP deveria ter prazo");
    assert!(!res2.ok);
    assert!(res2.text.contains("Limite de uso"), "{}", res2.text);
    assert!(res2.text.contains("9 segundos"), "{}", res2.text);
    rel2.notify_one();
}

#[tokio::test]
async fn defect3_empty_response_returns_error_with_reason_and_no_empty_assistant() {
    let server = MockServer::start(vec![
        MockResponse::StreamChunks {
            chunks: vec![sse_bytes(&[
                r#"data: {"choices":[{"delta":{},"finish_reason":"length"}]}"#,
                r#"data: {"choices":[{"delta":{},"finish_reason":"length"}],"usage":{"prompt_tokens":10,"completion_tokens":4096}}"#,
                "data: [DONE]",
            ])],
        },
        MockResponse::StreamChunks {
            chunks: vec![sse_bytes(&[
                r#"data: {"choices":[{"delta":{"content":"Agora respondi."}}]}"#,
                r#"data: {"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
                "data: [DONE]",
            ])],
        },
    ])
    .await;

    let spec = test_spec(&server.base_url, "sk-test", "");
    let mut w = spawn(&spec, 1).expect("spawn");
    w.warm_up().await.expect("warm_up");
    let mut io = w.io.take().unwrap();

    io.send("Explique tudo").await.unwrap();
    let (_, res1) = collect_turn(&mut io).await;
    assert!(!res1.ok, "resposta vazia com length não pode virar ok");
    assert!(!res1.text.is_empty(), "deveria explicar o motivo");

    // No turno seguinte não pode haver mensagem assistant com content vazio no histórico.
    io.send("Tente curto").await.unwrap();
    let (_, res2) = collect_turn(&mut io).await;
    assert!(res2.ok);
    assert_eq!(res2.text, "Agora respondi.");

    let reqs = server.recorded();
    let msgs2 = reqs[1].json()["messages"].as_array().unwrap().clone();
    assert!(
        !msgs2
            .iter()
            .any(|m| m["role"] == "assistant" && m["content"] == ""),
        "não deve gravar assistant vazio no histórico: {msgs2:?}"
    );
}

#[tokio::test]
async fn defect4_error_after_tool_round_preserves_executed_tools_in_history() {
    let tools = vec![json!({
        "name": "abrir_app",
        "description": "Abre app",
        "inputSchema": { "type": "object", "properties": { "alvo": { "type": "string" } } }
    })];
    let mcp_io = start_mock_mcp(
        tools,
        Arc::new(|_name, _args| {
            Box::pin(async {
                json!({ "content": [{ "type": "text", "text": "Abri a calculadora." }] })
            })
        }),
    );

    let r1 = sse_bytes(&[
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c_open","function":{"name":"mcp__spark__abrir_app","arguments":"{\"alvo\":\"calculadora\"}"}}]}}]}"#,
        r#"data: {"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#,
        "data: [DONE]",
    ]);
    let r3 = sse_bytes(&[
        r#"data: {"choices":[{"delta":{"content":"Já abri a calculadora antes."}}]}"#,
        r#"data: {"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
        "data: [DONE]",
    ]);

    let server = MockServer::start(vec![
        MockResponse::StreamChunks { chunks: vec![r1] },
        MockResponse::Static {
            status: 503,
            headers: vec![],
            body: br#"{"error":{"code":503,"message":"Service unavailable"}}"#.to_vec(),
        },
        MockResponse::StreamChunks { chunks: vec![r3] },
    ])
    .await;

    let spec = test_spec(&server.base_url, "sk-test", "");
    let mut w = spawn_with_mock_mcp(&spec, 1, mcp_io);
    w.warm_up().await.expect("warm_up");
    let mut io = w.io.take().unwrap();

    io.send("Abra a calculadora").await.unwrap();
    let (_, res1) = collect_turn(&mut io).await;
    assert!(!res1.ok);

    io.send("Deu certo?").await.unwrap();
    let (_, res2) = collect_turn(&mut io).await;
    assert!(res2.ok);

    let reqs = server.recorded();
    assert_eq!(reqs.len(), 3);
    let msgs3 = reqs[2].json()["messages"].as_array().unwrap().clone();
    assert!(
        msgs3
            .iter()
            .any(|m| m["role"] == "tool" && m["tool_call_id"] == "c_open"),
        "histórico deveria preservar a ferramenta já executada: {msgs3:?}"
    );
    assert!(
        msgs3
            .iter()
            .any(|m| m["role"] == "user" && m["content"] == "Abra a calculadora"),
        "histórico deveria preservar a pergunta anterior: {msgs3:?}"
    );
}

#[tokio::test]
async fn defect5_eof_without_done_or_finish_reason_fails_and_blocks_partial_tool() {
    let executed = Arc::new(Mutex::new(false));
    let exec_clone = executed.clone();
    let tools = vec![json!({
        "name": "abrir_app",
        "description": "Abre app",
        "inputSchema": { "type": "object", "properties": { "alvo": { "type": "string" } } }
    })];
    let mcp_io = start_mock_mcp(
        tools,
        Arc::new(move |_name, _args| {
            let flag = exec_clone.clone();
            Box::pin(async move {
                *flag.lock().unwrap() = true;
                json!({ "content": [{ "type": "text", "text": "ok" }] })
            })
        }),
    );

    // Stream fecha limpo (EOF) após o nome da ferramenta, sem argumentos, sem finish_reason e sem [DONE].
    let truncated = sse_bytes(&[
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c_cut","function":{"name":"mcp__spark__abrir_app","arguments":""}}]}}]}"#,
    ]);

    let server = MockServer::start(vec![MockResponse::StreamChunks {
        chunks: vec![truncated],
    }])
    .await;

    let spec = test_spec(&server.base_url, "sk-test", "");
    let mut w = spawn_with_mock_mcp(&spec, 1, mcp_io);
    w.warm_up().await.expect("warm_up");
    let mut io = w.io.take().unwrap();

    io.send("Abra algo").await.unwrap();
    let (_, res) = collect_turn(&mut io).await;
    assert!(!res.ok, "EOF sem [DONE] nem finish_reason não pode ser ok");
    assert!(
        !*executed.lock().unwrap(),
        "ferramenta cortada antes do fim não pode executar"
    );
}

#[tokio::test]
async fn defect7_interrupt_mid_round_keeps_omitted_image_placeholder() {
    let slow_started = Arc::new(Notify::new());
    let slow_started_clone = slow_started.clone();

    let tools = vec![
        json!({
            "name": "ver_tela",
            "description": "Mostra a tela",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "lenta",
            "description": "Lenta",
            "inputSchema": { "type": "object", "properties": {} }
        }),
    ];
    let mcp_io = start_mock_mcp(
        tools,
        Arc::new(move |name, _args| {
            let started = slow_started_clone.clone();
            Box::pin(async move {
                if name == "ver_tela" {
                    json!({
                        "content": [
                            { "type": "image", "data": "QUFBQQ==", "mimeType": "image/jpeg" }
                        ]
                    })
                } else {
                    started.notify_one();
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    json!({ "content": [{ "type": "text", "text": "tarde" }] })
                }
            })
        }),
    );

    let r1 = sse_bytes(&[
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c_img","function":{"name":"mcp__spark__ver_tela","arguments":"{}"}},{"index":1,"id":"c_slow","function":{"name":"mcp__spark__lenta","arguments":"{}"}}]}}]}"#,
        r#"data: {"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#,
        "data: [DONE]",
    ]);
    let r2 = sse_bytes(&[
        r#"data: {"choices":[{"delta":{"content":"Ok."}}]}"#,
        r#"data: {"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
        "data: [DONE]",
    ]);

    let server = MockServer::start(vec![
        MockResponse::StreamChunks { chunks: vec![r1] },
        MockResponse::StreamChunks { chunks: vec![r2] },
    ])
    .await;

    let spec = test_spec(&server.base_url, "sk-test", "");
    let mut w = spawn_with_mock_mcp(&spec, 1, mcp_io);
    w.warm_up().await.expect("warm_up");
    let mut io = w.io.take().unwrap();

    io.send("Veja a tela e faça algo").await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), slow_started.notified())
        .await
        .expect("segunda ferramenta deveria iniciar");
    io.interrupt("int_mid_round").await.unwrap();
    let (_, res1) = collect_turn(&mut io).await;
    assert!(res1.ok);

    io.send("Continuando").await.unwrap();
    let (_, res2) = collect_turn(&mut io).await;
    assert!(res2.ok);

    let reqs = server.recorded();
    assert_eq!(reqs.len(), 2);
    let msgs2 = reqs[1].json()["messages"].as_array().unwrap().clone();
    // Depois dos dois `tool` results deve existir o marcador de imagem omitida (sem base64).
    assert!(!reqs[1].body.contains("QUFBQQ=="));
    assert!(
        msgs2.iter().any(|m| {
            m["role"] == "user"
                && m["content"]
                    .as_str()
                    .is_some_and(|s| s.contains("imagem vista neste turno omitida"))
        }),
        "interrupção no meio da rodada perdeu o marcador de imagem omitida: {msgs2:?}"
    );
}

#[tokio::test]
async fn defect8_model_without_vision_reports_unsupported_images_not_missing_model() {
    let server = MockServer::start(vec![MockResponse::Static {
        status: 404,
        headers: vec![],
        body: br#"{"error":{"code":404,"message":"No endpoints found that support image input"}}"#
            .to_vec(),
    }])
    .await;

    let spec = test_spec(&server.base_url, "sk-test", "");
    let mut w = spawn(&spec, 1).expect("spawn");
    w.warm_up().await.expect("warm_up");
    let mut io = w.io.take().unwrap();

    io.send("Olhe a tela").await.unwrap();
    let (_, res) = collect_turn(&mut io).await;
    assert!(!res.ok);
    assert!(
        res.text.contains("não suporta imagens"),
        "esperava erro de imagem não suportada, veio: {}",
        res.text
    );
    assert!(
        !res.text.contains("Modelo inexistente"),
        "não deveria dizer Modelo inexistente: {}",
        res.text
    );
}
