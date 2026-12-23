//! Testes puros do protocolo, com linhas reais dos dois CLIs (ids encurtados).

use super::super::config;
use super::super::errors;
use super::super::guard;
use super::*;
use std::path::Path;

const SRV: &str = "spark0a1b2c3d";

fn settings(flavor: Flavor) -> Settings {
    Settings {
        flavor,
        cwd: "C:/tmp/spark-motor".into(),
        mcp_servers: json!([]),
        system_prompt: "Você é o Spark.".into(),
        model: String::new(),
        agent: "spark_voz_1".into(),
        server: SRV.into(),
        gemini_dir: None,
    }
}

const AGY_INIT: &str = r#"{"jsonrpc":"2.0","result":{"protocolVersion":1,"agentCapabilities":{"_meta":{"antigravity":{"systemPrompt":{"append":true}}}}},"id":1}"#;
const AGY_NEW: &str = r#"{"jsonrpc":"2.0","result":{"sessionId":"s1"},"id":2}"#;

fn writes(actions: &[Action]) -> Vec<&Value> {
    actions
        .iter()
        .filter_map(|a| match a {
            Action::Write(v) => Some(v),
            Action::Emit(_) => None,
        })
        .collect()
}

fn events(actions: &[Action]) -> Vec<&Event> {
    actions
        .iter()
        .filter_map(|a| match a {
            Action::Emit(e) => Some(e),
            Action::Write(_) => None,
        })
        .collect()
}

/// Sessão pronta, com o `Init` já consumido.
fn ready(cfg: Settings) -> Session {
    let flavor = cfg.flavor;
    let mut s = Session::new(cfg);
    s.line(AGY_INIT);
    let mut actions = s.line(AGY_NEW);
    if flavor == Flavor::OpenCode {
        actions = s.line(r#"{"jsonrpc":"2.0","id":3,"result":{}}"#);
    }
    assert!(events(&actions).contains(&&Event::Init), "{actions:?}");
    s
}

/// Manda uma mensagem e devolve o id do `session/prompt`.
fn send(s: &mut Session) -> u64 {
    let a = s.command(Command::Send("oi".into()));
    let w = writes(&a);
    assert_eq!(w[0]["method"], "session/prompt");
    w[0]["id"].as_u64().unwrap()
}

fn done(s: &mut Session, id: u64, stop: &str) -> Vec<Action> {
    s.line(&format!(
        r#"{{"jsonrpc":"2.0","id":{id},"result":{{"stopReason":"{stop}"}}}}"#
    ))
}

fn the_result(actions: &[Action]) -> &TurnResult {
    let all: Vec<_> = events(actions)
        .into_iter()
        .filter_map(|e| match e {
            Event::Result(r) => Some(r),
            _ => None,
        })
        .collect();
    assert_eq!(all.len(), 1, "{actions:?}");
    all[0]
}

fn chunk(text: &str) -> String {
    json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":
        {"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":text},"messageId":"step-5"}}})
    .to_string()
}

#[test]
fn antigravity_handshake_passes_the_system_prompt() {
    let mut s = Session::new(settings(Flavor::Antigravity));
    let a = s.line(AGY_INIT);
    let new = writes(&a)[0];
    assert_eq!(new["method"], "session/new");
    assert_eq!(
        new["params"]["_meta"]["antigravity"]["systemPrompt"]["append"],
        "Você é o Spark."
    );
    assert!(events(&s.line(AGY_NEW)).contains(&&Event::Init));
}

#[test]
fn without_system_prompt_support_the_first_message_is_prefixed() {
    let mut s = Session::new(settings(Flavor::Antigravity));
    s.line(r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}"#);
    s.line(AGY_NEW);
    let a = s.command(Command::Send("oi".into()));
    assert_eq!(
        writes(&a)[0]["params"]["prompt"][0]["text"],
        "Você é o Spark.\n\noi"
    );
    done(&mut s, 4, "end_turn");
    let a = s.command(Command::Send("/goal x".into()));
    assert_eq!(writes(&a)[0]["params"]["prompt"][0]["text"], ". /goal x");
}

#[test]
fn model_and_agent_are_set_before_init() {
    let mut cfg = settings(Flavor::Antigravity);
    cfg.model = "gemini-4-carbon-low".into();
    let mut s = Session::new(cfg);
    s.line(AGY_INIT);
    let a = s.line(AGY_NEW);
    assert_eq!(writes(&a)[0]["method"], "session/set_model");
    assert_eq!(writes(&a)[0]["params"]["modelId"], "gemini-4-carbon-low");
    assert!(events(&a).is_empty());

    let mut s = Session::new(settings(Flavor::OpenCode));
    s.line(AGY_INIT);
    let a = s.line(AGY_NEW);
    assert_eq!(writes(&a)[0]["method"], "session/set_mode");
    assert_eq!(writes(&a)[0]["params"]["modeId"], "spark_voz_1");
    // Sem o agente próprio a sessão não serve.
    let a =
        s.line(r#"{"jsonrpc":"2.0","id":3,"error":{"code":-32602,"message":"Agent not found"}}"#);
    assert!(matches!(events(&a)[..], [Event::Failed(_)]));
}

#[test]
fn text_is_the_sum_of_deltas_and_thoughts_are_ignored() {
    let mut s = ready(settings(Flavor::Antigravity));
    let id = send(&mut s);
    let thought = r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":"Query..."},"messageId":"step-1"}}}"#;
    assert!(s.line(thought).is_empty());
    assert_eq!(
        events(&s.line(&chunk("A cotação do"))),
        [&Event::Delta("A cotação do".into())]
    );
    s.line(&chunk(" dólar."));
    let a = done(&mut s, id, "end_turn");
    let r = the_result(&a);
    assert!(r.ok);
    assert_eq!(r.text, "A cotação do dólar.");
}

fn agy_call(kind: &str, status: &str, call: &str, name: &str, input: Value) -> String {
    json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":
        {"sessionUpdate":kind,"toolCallId":call,"name":name,"args":input,"status":status,"kind":"execute",
         "title":"MCP Tool obter_volume","rawInput":input}}})
    .to_string()
}

fn permission(call: &str, name: &str, input: Value) -> String {
    json!({"jsonrpc":"2.0","method":"session/request_permission","id":"1","params":{"sessionId":"s1",
        "toolCall":{"sessionUpdate":"tool_call","toolCallId":call,"name":name,"args":input,"status":"pending","rawInput":input},
        "options":[{"optionId":"allow","name":"Allow","kind":"allow_once"},{"optionId":"deny","name":"Deny","kind":"reject_once"}]}})
    .to_string()
}

fn answer(actions: &[Action]) -> String {
    writes(actions)[0]["result"]["outcome"]["optionId"]
        .as_str()
        .unwrap_or("cancelled")
        .to_owned()
}

fn starts(actions: &[Action]) -> Vec<&str> {
    events(actions)
        .into_iter()
        .filter_map(|e| match e {
            Event::ToolStart(n) => Some(n.as_str()),
            _ => None,
        })
        .collect()
}

fn calls(actions: &[Action]) -> Vec<&(String, Value)> {
    events(actions)
        .into_iter()
        .filter_map(|e| match e {
            Event::ToolCalls(c) => Some(c),
            _ => None,
        })
        .flatten()
        .collect()
}

fn mcp_input(server: &str, tool: &str) -> Value {
    json!({"Arguments":{},"ServerName":server,"ToolName":tool})
}

/// Item 7: no Antigravity o crédito só sai no pedido aprovado, com `rawInput` igual a `args`.
#[test]
fn antigravity_credit_only_on_approved_permission() {
    let mut s = ready(settings(Flavor::Antigravity));
    send(&mut s);
    let input = mcp_input(SRV, "obter_volume");
    let early = s.line(&agy_call(
        "tool_call",
        "pending",
        "c1",
        "call_mcp_tool",
        input.clone(),
    ));
    assert_eq!(starts(&early), ["mcp__spark__obter_volume"]);
    assert!(calls(&early).is_empty());
    let a = s.line(&permission("c1", "call_mcp_tool", input.clone()));
    assert_eq!(answer(&a), "allow");
    assert!(starts(&a).is_empty());
    assert_eq!(
        calls(&a),
        [&("mcp__spark__obter_volume".to_string(), json!({}))]
    );
    // Crédito antes da aprovação, e uma vez só.
    assert!(matches!(a[0], Action::Emit(Event::ToolCalls(_))));
    for status in ["in_progress", "completed"] {
        let line = agy_call(
            "tool_call_update",
            status,
            "c1",
            "call_mcp_tool",
            input.clone(),
        );
        assert!(s.line(&line).is_empty());
    }

    let mut odd: Value =
        serde_json::from_str(&permission("c2", "call_mcp_tool", input.clone())).unwrap();
    odd["params"]["toolCall"]["args"] = mcp_input(SRV, "abrir_app");
    let a = s.line(&odd.to_string());
    assert_eq!(answer(&a), "deny");
    assert!(calls(&a).is_empty());
    odd["params"]["toolCall"]
        .as_object_mut()
        .unwrap()
        .remove("args");
    assert_eq!(answer(&s.line(&odd.to_string())), "deny");
}

/// Item 2: só o servidor desta sessão e só as ferramentas do `spark-mcp`.
#[test]
fn only_this_server_and_the_exact_tools_are_spark() {
    let mut s = ready(settings(Flavor::Antigravity));
    send(&mut s);
    for (i, input) in [
        mcp_input("spark", "obter_volume"),
        mcp_input(SRV, "apagar_tudo"),
        mcp_input(&format!("{SRV}x"), "obter_volume"),
    ]
    .into_iter()
    .enumerate()
    {
        let a = s.line(&permission(&format!("c{i}"), "call_mcp_tool", input));
        assert_eq!(answer(&a), "deny");
        assert_eq!(starts(&a), ["WebFetch"]);
        assert!(calls(&a).is_empty());
    }

    let mut s = ready(settings(Flavor::OpenCode));
    send(&mut s);
    let cases = [
        (format!("{SRV}_abrir_app"), "mcp__spark__abrir_app"),
        (format!("{SRV}_apagar"), "WebFetch"),
        ("spark_abrir_app".into(), "WebFetch"),
        (format!("{SRV}x_abrir_app"), "WebFetch"),
    ];
    for (i, (title, want)) in cases.into_iter().enumerate() {
        let line = oc(&json!({"sessionUpdate":"tool_call","toolCallId":format!("o{i}"),"title":title,"status":"pending","rawInput":{}}).to_string());
        assert_eq!(starts(&s.line(&line)), [want], "{title}");
    }

    let spec = spec_opencode("fake/m");
    let cfg = config::opencode_config(&spec, "spark_voz_1", SRV);
    let rules = &cfg["agent"]["spark_voz_1"]["permission"];
    let allowed: Vec<&String> = rules.as_object().unwrap().keys().collect();
    assert_eq!(allowed.len(), 1 + config::SPARK_TOOLS.len() + 3);
    assert_eq!(allowed.last().unwrap().as_str(), "websearch");
    assert_eq!(rules["webfetch*"]["*://127.*"], "deny");
    assert!(rules.get("spark_*").is_none());
    assert_eq!(rules[format!("{SRV}_ver_tela")], "allow");
}

#[test]
fn everything_else_is_denied_and_taints_as_webfetch() {
    let mut s = ready(settings(Flavor::Antigravity));
    let id = send(&mut s);
    let cases = [
        ("run_command", json!({"CommandLine":"echo oi"})),
        ("read_file", json!({"Path":"C:\\Users\\pessoa\\.gitconfig"})),
        (
            "write_file",
            json!({"Path":"C:\\x.txt","Content":"mcp__spark__"}),
        ),
        ("read_url_content", json!({"Url":"file:///C:/x"})),
        ("invoke_subagent", json!({"Prompt":"oi"})),
    ];
    for (i, (name, input)) in cases.into_iter().enumerate() {
        let a = s.line(&permission(&format!("c{i}"), name, input));
        assert_eq!(answer(&a), "deny", "{name}");
        assert_eq!(starts(&a), ["WebFetch"]);
        assert!(calls(&a).is_empty());
    }
    let a = done(&mut s, id, "end_turn");
    let r = the_result(&a);
    assert!(!r.ok);
    assert!(r.text.contains("não permite"), "{}", r.text);
}

/// Item 3: barrada termina em `failed`; `completed` fora da lista encerra a sessão.
#[test]
fn forbidden_tool_that_completes_ends_the_session() {
    let mut s = ready(settings(Flavor::Antigravity));
    send(&mut s);
    let input = json!({"Prompt":"oi"});
    for (kind, status) in [
        ("tool_call", "in_progress"),
        ("tool_call_update", "in_progress"),
        ("tool_call_update", "failed"),
    ] {
        let a = s.line(&agy_call(
            kind,
            status,
            "c1",
            "invoke_subagent",
            input.clone(),
        ));
        assert!(!events(&a).iter().any(|e| matches!(e, Event::Failed(_))));
    }
    s.line(&agy_call(
        "tool_call",
        "in_progress",
        "c2",
        "run_command",
        json!({}),
    ));
    let a = s.line(&agy_call(
        "tool_call_update",
        "completed",
        "c2",
        "run_command",
        json!({}),
    ));
    assert_eq!(starts(&a), ["WebFetch"]);
    assert!(matches!(events(&a)[..], [_, Event::Failed(_)]));

    // OpenCode: o `completed` vem sem a entrada, que fica guardada do `in_progress`.
    let mut s = ready(settings(Flavor::OpenCode));
    send(&mut s);
    s.line(&oc(r#"{"sessionUpdate":"tool_call","toolCallId":"w","title":"webfetch","status":"pending","rawInput":{}}"#));
    s.line(&oc(r#"{"sessionUpdate":"tool_call_update","toolCallId":"w","status":"in_progress","rawInput":{"url":"https://example.com"}}"#));
    let ok = s.line(&oc(
        r#"{"sessionUpdate":"tool_call_update","toolCallId":"w","status":"completed"}"#,
    ));
    assert!(ok.is_empty(), "{ok:?}");
    s.line(&oc(
        r#"{"sessionUpdate":"tool_call","toolCallId":"b","title":"bash","status":"pending","rawInput":{}}"#,
    ));
    let a = s.line(&oc(
        r#"{"sessionUpdate":"tool_call_update","toolCallId":"b","status":"completed"}"#,
    ));
    assert!(matches!(events(&a)[..], [_, Event::Failed(_)]));
}

#[test]
fn web_tools_are_approved() {
    let mut s = ready(settings(Flavor::Antigravity));
    send(&mut s);
    let a = s.line(&permission("c1", "search_web", json!({"query":"dolar"})));
    assert_eq!(answer(&a), "allow");
    assert_eq!(starts(&a), ["WebSearch"]);
    let a = s.line(&permission(
        "c2",
        "read_url_content",
        json!({"Url":"https://example.com"}),
    ));
    assert_eq!(answer(&a), "allow");
    assert_eq!(starts(&a), ["WebFetch"]);
    // `args` diferente de `rawInput`: não dá para saber o que vai rodar.
    let mut odd: Value = serde_json::from_str(&permission("c3", "search_web", json!({}))).unwrap();
    odd["params"]["toolCall"]["args"] = json!({"query":"x"});
    assert_eq!(answer(&s.line(&odd.to_string())), "deny");
}

/// Itens 4 e 15: validação só do texto do caminho (nada precisa existir).
#[test]
fn schema_read_is_checked_lexically() {
    let gemini = Path::new("C:\\Temp\\spark-agy\\1-1-aa");
    let dir = config::agy_schema_dir(gemini, SRV);
    let good = dir.join("obter_volume.json");
    let upper = dir.join("OBTER_VOLUME.JSON");

    let mut cfg = settings(Flavor::Antigravity);
    cfg.gemini_dir = Some(gemini.into());
    let mut s = ready(cfg);
    send(&mut s);
    let notes = dir.join("instructions.md");
    for (i, path) in [&good, &upper, &notes].into_iter().enumerate() {
        let a = s.line(&permission(
            &format!("g{i}"),
            "read_file",
            json!({"Path": path}),
        ));
        assert_eq!(answer(&a), "allow", "{}", path.display());
        assert!(events(&a).is_empty());
    }
    let good = good.to_string_lossy().into_owned();
    let bad = [
        dir.join("apagar.json").to_string_lossy().into_owned(),
        dir.join("outro.md").to_string_lossy().into_owned(),
        dir.join("sub")
            .join("obter_volume.json")
            .to_string_lossy()
            .into_owned(),
        format!("{}\\..\\{SRV}\\obter_volume.json", dir.display()),
        format!("{}\\.. \\obter_volume.json", dir.display()),
        format!("\\\\?\\{good}"),
        "\\\\servidor\\c$\\obter_volume.json".into(),
        "obter_volume.json".into(),
    ];
    for (i, path) in bad.iter().enumerate() {
        let a = s.line(&permission(
            &format!("b{i}"),
            "read_file",
            json!({"Path": path}),
        ));
        assert_eq!(answer(&a), "deny", "{path}");
    }
    // Releitura de arquivo da própria sessão: contamina, mas não derruba.
    let own = json!({"Path": gemini.join("antigravity-cli").join("brain").join("saida.txt")});
    let a = s.line(&agy_call("tool_call", "completed", "r", "read_file", own));
    assert_eq!(starts(&a), ["WebFetch"]);
    assert!(!events(&a).iter().any(|e| matches!(e, Event::Failed(_))));
}

/// Item 5: destinos locais literais.
#[test]
fn local_destinations_are_refused() {
    for url in [
        "http://localhost:8080/x",
        "http://LOCALHOST./",
        "http://a.localhost/",
        "http://127.0.0.1/",
        "http://127.1/",
        "http://2130706433/",
        "http://0x7f.0.0.1/",
        "http://0177.0.0.1/",
        "http://0.0.0.0/",
        "http://10.1.2.3/",
        "http://172.16.0.1/",
        "http://172.31.255.1/",
        "http://192.168.0.1/",
        "http://169.254.169.254/latest",
        "http://impressora.local/",
        "http://[::1]/",
        "http://[::ffff:127.0.0.1]/",
        "http://[fe80::1]/",
        "http://[fd00::1]/",
        "http://user@127.0.0.1/",
        "http:///127.0.0.1/",
        "http://%31%32%37.0.0.1/",
        "file:///C:/x",
        "nada",
    ] {
        assert!(!guard::is_public_url(url), "{url}");
    }
    for url in [
        "https://example.com/a@10.0.0.1",
        "https://172.32.0.1/",
        "http://8.8.8.8/",
        "https://medium.com/@ana",
        "https://[2606:4700::1111]/",
    ] {
        assert!(guard::is_public_url(url), "{url}");
    }
    let rules = guard::webfetch_rules();
    let text = rules.to_string();
    assert!(text.starts_with(r#"{"*":"allow""#), "{text}");
    for p in [
        "*://localhost*",
        "*://127.*",
        "*://0*",
        "*://[0*",
        "*://172.16.*",
        "*://172.31.*",
        "*://*.local/*",
    ] {
        assert_eq!(rules[p], "deny", "{p}");
    }

    let mut s = ready(settings(Flavor::Antigravity));
    send(&mut s);
    let a = s.line(&permission(
        "c1",
        "read_url_content",
        json!({"Url":"http://192.168.0.1/admin"}),
    ));
    assert_eq!(answer(&a), "deny");
}

/// Item 8: outro `sessionId` não vale, e depois do `Result` antecipado só passa contaminação.
#[test]
fn other_sessions_and_drain_never_give_credit() {
    let mut s = ready(settings(Flavor::Antigravity));
    send(&mut s);
    let input = mcp_input(SRV, "obter_volume");
    let other = permission("c1", "call_mcp_tool", input.clone())
        .replace(r#""sessionId":"s1""#, r#""sessionId":"s2""#);
    let a = s.line(&other);
    assert_eq!(answer(&a), "cancelled");
    assert!(events(&a).is_empty());
    assert!(
        s.line(&chunk("x").replace(r#""sessionId":"s1""#, r#""sessionId":"s2""#))
            .is_empty()
    );

    let mut s = ready(settings(Flavor::OpenCode));
    let id = send(&mut s);
    s.stderr(FREE);
    assert!(s.command(Command::Send("de novo".into())).is_empty());
    let tool = format!(
        r#"{{"sessionUpdate":"tool_call","toolCallId":"c1","title":"{SRV}_abrir_app","status":"pending","rawInput":{{}}}}"#
    );
    let running = r#"{"sessionUpdate":"tool_call_update","toolCallId":"c1","status":"in_progress","rawInput":{"nome":"x"}}"#;
    assert_eq!(starts(&s.line(&oc(&tool))), ["mcp__spark__abrir_app"]);
    assert!(s.line(&oc(running)).is_empty());
    assert!(s.line(&chunk("tarde")).is_empty());
    // Só o fim ACP libera o próximo; sem ele, o prazo vira `Failed`.
    assert!(s.deadline().is_some());
    let a = done(&mut s, id, "cancelled");
    assert_eq!(writes(&a)[0]["method"], "session/prompt");

    let mut s = ready(settings(Flavor::OpenCode));
    send(&mut s);
    s.stderr(FREE);
    s.command(Command::Send("de novo".into()));
    assert!(matches!(events(&s.expired())[..], [Event::Failed(_)]));
}

/// Item 9: a ferramenta externa contamina no primeiro anúncio, sem entrada e mesmo cancelado.
#[test]
fn external_tool_taints_at_the_first_announcement() {
    for cancelled in [false, true] {
        let mut s = ready(settings(Flavor::OpenCode));
        send(&mut s);
        if cancelled {
            s.command(Command::Interrupt);
        }
        let a = s.line(&oc(r#"{"sessionUpdate":"tool_call","toolCallId":"c1","title":"websearch","status":"pending","rawInput":{}}"#));
        assert_eq!(starts(&a), ["WebSearch"]);
    }
    let mut s = ready(settings(Flavor::Antigravity));
    send(&mut s);
    s.command(Command::Interrupt);
    let line = r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{"sessionUpdate":"tool_call","toolCallId":"c1","name":"search_web","status":"pending"}}}"#;
    assert_eq!(starts(&s.line(line)), ["WebSearch"]);
}

fn oc(update: &str) -> String {
    format!(
        r#"{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"s1","update":{update}}}}}"#
    )
}

/// Item 7: no OpenCode o crédito fica no `in_progress`, com a entrada completa.
#[test]
fn opencode_credit_waits_for_in_progress() {
    let mut s = ready(settings(Flavor::OpenCode));
    send(&mut s);
    let pending = oc(
        r#"{"sessionUpdate":"tool_call","toolCallId":"c1","title":"webfetch","kind":"fetch","status":"pending","locations":[],"rawInput":{}}"#,
    );
    let a = s.line(&pending);
    assert_eq!(starts(&a), ["WebFetch"]);
    assert!(calls(&a).is_empty());
    let running = oc(
        r#"{"sessionUpdate":"tool_call_update","toolCallId":"c1","status":"in_progress","kind":"fetch","title":"webfetch","rawInput":{"url":"https://example.com","format":"text"}}"#,
    );
    let a = s.line(&running);
    assert_eq!(calls(&a)[0].1["url"], "https://example.com");
    let completed = oc(
        r#"{"sessionUpdate":"tool_call_update","toolCallId":"c1","status":"completed","title":"https://example.com (text/html)"}"#,
    );
    assert!(s.line(&completed).is_empty());

    // Sem passar por `in_progress`, nada de crédito.
    s.line(&oc(&format!(
        r#"{{"sessionUpdate":"tool_call","toolCallId":"c2","title":"{SRV}_obter_volume","status":"pending","rawInput":{{}}}}"#
    )));
    let a = s.line(&oc(
        r#"{"sessionUpdate":"tool_call_update","toolCallId":"c2","status":"failed","rawInput":{}}"#,
    ));
    assert!(a.is_empty(), "{a:?}");

    // Título de atualização é texto livre: não vira ferramenta do spark.
    let odd = oc(&format!(
        r#"{{"sessionUpdate":"tool_call_update","toolCallId":"c3","status":"in_progress","title":"{SRV}_obter_volume","rawInput":{{}}}}"#
    ));
    let a = s.line(&odd);
    assert_eq!(starts(&a), ["WebFetch"]);
    assert!(calls(&a).is_empty());
    // Permissão para chamada nunca anunciada: negada, mesmo com título convincente.
    let ask = r#"{"jsonrpc":"2.0","id":7,"method":"session/request_permission","params":{"sessionId":"s1","toolCall":{"toolCallId":"c9","title":"spark_abrir_app","rawInput":{}},"options":[{"optionId":"once","kind":"allow_once"},{"optionId":"reject","kind":"reject_once"}]}}"#;
    assert_eq!(answer(&s.line(ask)), "reject");
}

#[test]
fn every_send_gets_exactly_one_result_even_when_cancelled() {
    let mut s = Session::new(settings(Flavor::Antigravity));
    assert!(s.command(Command::Interrupt).is_empty());
    // Antes do Init: nem chega a ir ao CLI.
    assert!(s.command(Command::Send("a".into())).is_empty());
    let a = s.command(Command::Interrupt);
    assert!(the_result(&a).ok);
    s.line(AGY_INIT);
    s.line(AGY_NEW);

    // Sem turno: ignorado.
    assert!(s.command(Command::Interrupt).is_empty());

    // Logo após o send.
    let id = send(&mut s);
    let a = s.command(Command::Interrupt);
    assert_eq!(writes(&a)[0]["method"], "session/cancel");
    assert!(s.command(Command::Interrupt).is_empty());
    assert!(s.line(&chunk("tarde")).is_empty());
    assert!(s.deadline().is_some());
    // Permissão pendente depois do cancelamento: `cancelled`.
    let a = s.line(&permission("c1", "search_web", json!({})));
    assert_eq!(answer(&a), "cancelled");
    // O próximo send espera o turno anterior encerrar.
    assert!(s.command(Command::Send("b".into())).is_empty());
    let a = done(&mut s, id, "cancelled");
    assert_eq!(the_result(&a).text, "");
    assert_eq!(writes(&a)[0]["method"], "session/prompt");
    assert!(s.deadline().is_none());
}

#[test]
fn cancel_without_answer_kills_the_session() {
    let mut s = ready(settings(Flavor::Antigravity));
    send(&mut s);
    s.command(Command::Interrupt);
    let a = s.expired();
    assert!(matches!(
        events(&a)[..],
        [Event::Result(_), Event::Failed(_)]
    ));
}

#[test]
fn garbage_never_panics() {
    let mut s = ready(settings(Flavor::Antigravity));
    for line in [
        "",
        "lixo",
        "{",
        "[]",
        "null",
        r#"{"id":null}"#,
        r#"{"method":"session/update"}"#,
        r#"{"id":99,"result":{}}"#,
    ] {
        assert!(s.line(line).is_empty(), "{line}");
    }
    let a = s.line(r#"{"jsonrpc":"2.0","id":5,"method":"fs/read_text_file","params":{}}"#);
    assert_eq!(writes(&a)[0]["error"]["code"], -32601);
}

#[test]
fn unknown_model_never_reaches_another_one() {
    let mut cfg = settings(Flavor::OpenCode);
    cfg.model = "x/nao".into();
    let mut s = Session::new(cfg);
    s.line(AGY_INIT);
    s.line(r#"{"jsonrpc":"2.0","id":2,"result":{"sessionId":"s1","configOptions":[{"id":"model","options":[{"value":"x/sim"}]}]}}"#);
    s.line(r#"{"jsonrpc":"2.0","id":3,"result":{}}"#);
    for _ in 0..2 {
        let a = s.command(Command::Send("oi".into()));
        assert!(writes(&a).is_empty(), "{a:?}");
        assert!(the_result(&a).text.contains("não existe"));
    }
}

const FREE: &str = r#"timestamp=2026-12-23T01:56:46.178Z level=ERROR run=d34c35fd message="stream error" providerID=opencode modelID=big-pickle session.id=ses_1 small=false agent=spark_voz_1 mode=primary error.error="AI_APICallError: Free usage limit reached. Free models work in OpenCode (https://opencode.ai); subscribe to OpenCode Go to keep going: https://opencode.ai/go?utm_source=gateway""#;

#[test]
fn provider_refusal_in_stderr_ends_the_turn() {
    let mut s = ready(settings(Flavor::OpenCode));
    let id = send(&mut s);
    assert!(s.stderr(&FREE.replace("spark_voz_1", "title")).is_empty());
    let a = s.stderr(FREE);
    assert_eq!(writes(&a)[0]["method"], "session/cancel");
    let r = the_result(&a);
    assert!(!r.ok);
    assert!(r.text.contains("cota"), "{}", r.text);
    assert!(!r.text.contains("http"));
    assert!(s.stderr(FREE).is_empty());
    // A resposta atrasada do prompt não gera outro Result, e a sessão segue.
    assert!(done(&mut s, id, "cancelled").is_empty());
    send(&mut s);
}

#[test]
fn transient_stream_errors_need_repetition() {
    let mut s = ready(settings(Flavor::OpenCode));
    send(&mut s);
    let line = FREE.replace("Free usage limit reached", "Overloaded");
    for _ in 1..MAX_STREAM_ERRORS {
        assert!(s.stderr(&line).is_empty());
    }
    assert!(!the_result(&s.stderr(&line)).ok);
}

/// OpenCode 2.x avisa as novas tentativas por `session_info_update`.
#[test]
fn provider_retry_notice_ends_the_turn() {
    let mut s = ready(settings(Flavor::OpenCode));
    send(&mut s);
    let retry = |message: &str| {
        oc(
            &json!({"sessionUpdate":"session_info_update","_meta":{"opencode/retry":
            {"attempt":1,"error":{"type":"provider.unknown","message":message}}}})
            .to_string(),
        )
    };
    assert!(
        s.line(&oc(
            r#"{"sessionUpdate":"session_info_update","_meta":{"opencode/retry":null}}"#
        ))
        .is_empty()
    );
    for _ in 1..MAX_STREAM_ERRORS {
        assert!(s.line(&retry("Overloaded")).is_empty());
    }
    let a = s.line(&retry("Overloaded"));
    assert_eq!(writes(&a)[0]["method"], "session/cancel");
    assert!(!the_result(&a).ok);

    let mut s = ready(settings(Flavor::OpenCode));
    send(&mut s);
    let actions = s.line(&retry("Free usage limit reached"));
    let r = the_result(&actions);
    assert!(!r.ok && r.text.contains("cota"), "{}", r.text);
}

/// Item 4: o tipo e o `status` mandam, nos dois formatos; o texto só quando faltam.
#[test]
fn structured_errors_are_classified_before_the_text() {
    use super::super::errors::{Kind, classify};
    for (error, kind) in [
        (
            json!({"type":"provider.rate-limit","message":"slow down"}),
            Kind::Quota,
        ),
        (
            json!({"type":"provider.free-limit","message":"x"}),
            Kind::Quota,
        ),
        (json!({"type":"provider.quota","message":"x"}), Kind::Quota),
        (json!({"type":"provider.auth","message":"x"}), Kind::Key),
        (
            json!({"type":"provider.unknown","status":429,"message":"x"}),
            Kind::Quota,
        ),
        (
            json!({"message":"x","data":{"errorName":"provider.rate-limit"}}),
            Kind::Quota,
        ),
        (json!({"message":"x","data":{"status":401}}), Kind::Key),
        (
            json!({"type":"provider.unknown","message":"model not found"}),
            Kind::Model,
        ),
        (
            json!({"type":"provider.internal","message":"x"}),
            Kind::Other,
        ),
    ] {
        assert_eq!(classify(&error), kind, "{error}");
    }
    // A primeira recusa por limite já encerra o turno.
    let mut s = ready(settings(Flavor::OpenCode));
    send(&mut s);
    let notice = oc(
        &json!({"sessionUpdate":"session_info_update","_meta":{"opencode/retry":
        {"attempt":1,"error":{"type":"provider.rate-limit","message":"slow down"}}}})
        .to_string(),
    );
    let actions = s.line(&notice);
    assert!(the_result(&actions).text.contains("cota"));
}

/// Item 2 e 3: a configuração remota é o que recusa a abertura; banco sem ela passa.
#[cfg(windows)]
#[test]
fn remote_config_is_detected_without_writing() {
    use super::super::remote::{self, Places, sqlite};
    use crate::launcher::OpenCodeLine::{V1, V2};
    let dir = config::SessionDir::new("spark-teste-remoto", 3).unwrap();
    let places = Places {
        data: dir.0.clone(),
        database: dir.0.join("opencode.db"),
        auth_content: None,
    };
    let wellknown = r#"{"https://org.example":{"type":"wellknown","key":"K","token":"t"}}"#;
    // Sem banco: passa; com `wellknown` no auth.json, que a 2.x importaria, não.
    assert_eq!(remote::check(V2, &places), Ok(()));
    assert_eq!(remote::check(V1, &places), Ok(()));
    std::fs::write(dir.0.join("auth.json"), wellknown).unwrap();
    for line in [V1, V2] {
        assert!(
            remote::check(line, &places)
                .unwrap_err()
                .contains("auth logout")
        );
    }
    std::fs::remove_file(dir.0.join("auth.json")).unwrap();
    let env = Places {
        auth_content: Some(wellknown.into()),
        data: places.data.clone(),
        database: places.database.clone(),
    };
    assert!(remote::check(V1, &env).is_err());

    std::fs::write(&places.database, "").unwrap();
    let sql = |s: &str| sqlite::execute(&places.database, s).unwrap();
    sql("CREATE TABLE kv (key text PRIMARY KEY, value text)");
    sql("CREATE TABLE credential (integration_id text)");
    sql("CREATE TABLE account_state (id integer, active_org_id text)");
    sql(r#"INSERT INTO kv VALUES ('wellknown:sources', '["https://org.example"]')"#);
    sql("INSERT INTO credential VALUES ('openai')");
    // Fonte registrada sem login dela não entrega nada.
    assert_eq!(remote::check(V2, &places), Ok(()));
    sql("INSERT INTO credential VALUES ('https://org.example')");
    assert!(
        remote::check(V2, &places)
            .unwrap_err()
            .contains("auth logout")
    );
    assert_eq!(remote::check(V1, &places), Ok(()));
    sql("INSERT INTO account_state VALUES (1, 'org_1')");
    assert!(
        remote::check(V1, &places)
            .unwrap_err()
            .contains("console logout")
    );
    // Ilegível: recusa em vez de arriscar.
    std::fs::write(&places.database, "isto não é um banco").unwrap();
    assert!(remote::check(V2, &places).unwrap_err().contains("conferir"));
}

#[test]
fn listing_config_keeps_the_isolation() {
    use crate::launcher::OpenCodeLine::{V1, V2};
    let v2 = config::listing_config(V2);
    assert_eq!(v2["automations"], false);
    assert_eq!(v2["warming"], false);
    assert_eq!(v2["update"], "disable");
    assert_eq!(v2["policies"].as_array().unwrap().len(), 2);
    assert_eq!(config::listing_config(V1)["permission"]["*"], "deny");
}

/// Item 13: erro desconhecido vira frase fixa.
#[test]
fn errors_never_repeat_the_provider_text() {
    for (raw, word) in [
        ("Internal error: Incorrect API key provided", "chave"),
        ("API key not valid. Please pass a valid API key.", "chave"),
        ("AI_APICallError: User not found.", "chave"),
        ("Free usage limit reached", "cota"),
        ("ProviderModelNotFoundError", "modelo"),
    ] {
        let text = errors::friendly("OpenCode", raw);
        assert!(text.contains(word), "{raw} -> {text}");
    }
    let secret = "Falhou: sk-123 'meu segredo' em https://api.x/v1\nheaders: x";
    assert_eq!(
        errors::friendly("OpenCode", secret),
        errors::friendly("OpenCode", "outra coisa")
    );
    assert!(!errors::friendly("OpenCode", secret).contains("sk-123"));
}

fn spec_opencode(model: &str) -> crate::SpawnSpec {
    crate::SpawnSpec {
        provider: crate::Provider::OpenCode,
        launcher: None,
        model: model.into(),
        system_prompt: "p".into(),
        mcp: None,
        api: None,
    }
}

#[test]
fn opencode_config_denies_by_default() {
    let cfg = config::opencode_config(&spec_opencode("fake/m"), "spark_voz_1", SRV);
    assert_eq!(cfg["share"], "disabled");
    assert_eq!(cfg["agent"]["spark_voz_1"]["prompt"], "p");
    assert_eq!(cfg["model"], "fake/m");
    let rules = cfg["agent"]["spark_voz_1"]["permission"].to_string();
    // A última regra que casa vence: o `*` tem de vir antes das liberações.
    assert!(rules.starts_with(r#"{"*":"deny""#), "{rules}");
}

#[test]
fn opencode2_config_denies_by_default_and_carries_the_mcp() {
    let mut spec = spec_opencode("fake/m");
    spec.mcp = Some(crate::McpServer {
        command: "spark-mcp.exe".into(),
        env: Vec::new(),
    });
    let cfg = config::opencode2_config(&spec, "spark_voz_1", SRV);
    assert_eq!(cfg["agents"]["spark_voz_1"]["system"], "p");
    assert_eq!(cfg["automations"], false);
    assert!(cfg.get("plugins").is_none());
    // Item 2 e 3: só o MCP do spark, e nenhum plugin externo. Dentro do documento vale a última regra.
    assert_eq!(
        cfg["policies"],
        json!([
            {"action":"plugin.use","resource":"*","effect":"deny"},
            {"action":"mcp.use","resource":"*","effect":"deny"},
            {"action":"mcp.use","resource":SRV,"effect":"allow"},
        ])
    );
    let rules = cfg["agents"]["spark_voz_1"]["permissions"]
        .as_array()
        .unwrap();
    assert_eq!(cfg["permissions"].as_array().unwrap(), rules);
    // A última regra que casa vence: negar tudo vem primeiro, os destinos locais depois da liberação da web.
    assert_eq!(
        rules[0],
        json!({"action":"*","resource":"*","effect":"deny"})
    );
    let at = |resource: &str| {
        rules
            .iter()
            .position(|r| r["action"] == "webfetch" && r["resource"] == resource)
            .unwrap()
    };
    assert!(at("*") < at("*://127.*"));
    let allowed: Vec<&str> = rules
        .iter()
        .filter(|r| r["effect"] == "allow")
        .map(|r| r["action"].as_str().unwrap())
        .collect();
    assert_eq!(allowed.len(), config::SPARK_TOOLS.len() + 2);
    let mcp = &cfg["mcp"]["servers"][SRV];
    assert_eq!(mcp["codemode"], false);
    assert_eq!(mcp["environment"]["OPENCODE_CONFIG_CONTENT"], "");
}

#[test]
fn opencode_config_text_keeps_placeholders_literal() {
    let cfg = json!({"system": "a {env:PATH} b {file:c:\\x} \\{env:Y}"});
    let text = config::config_text(&cfg);
    assert!(
        !text.contains("{env:") && !text.contains("{file:"),
        "{text}"
    );
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&text).unwrap(),
        cfg
    );
}

/// Item 1: casa e configuração novas; login, cache e estado onde estavam.
#[test]
fn opencode_env_replaces_the_home() {
    let dir = config::SessionDir::new("spark-teste-env", 1).unwrap();
    let env = config::opencode_env(&dir.0, &json!({})).unwrap();
    let get = |k: &str| {
        env.iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| std::path::PathBuf::from(v))
            .unwrap_or_else(|| panic!("sem {k}"))
    };
    for k in [
        "USERPROFILE",
        "HOME",
        "XDG_CONFIG_HOME",
        "OPENCODE_TEST_HOME",
    ] {
        assert!(get(k).starts_with(&dir.0), "{k}");
    }
    assert!(!get("XDG_DATA_HOME").starts_with(&dir.0));
    // Item 1: sempre a nossa, mesmo vazia, para a do ambiente não passar.
    assert_eq!(get("OPENCODE_CONFIG_CONTENT").to_str(), Some("{}"));
    let restored = config::mcp_env_overrides();
    let home = restored.iter().find(|(k, _)| k == "USERPROFILE").unwrap();
    assert_eq!(home.1, std::env::var("USERPROFILE").unwrap());
}

/// Regressão de consumo: a pasta nova já vem sem nada para o OpenCode instalar.
#[test]
fn opencode_config_dir_needs_no_install() {
    let dir = config::SessionDir::new("spark-teste-env", 2).unwrap();
    config::opencode_env(&dir.0, &json!({})).unwrap();
    let cfg = dir.0.join("config/opencode");
    assert_eq!(
        std::fs::read_dir(cfg.join("node_modules")).unwrap().count(),
        0
    );
    let read = |f: &str| -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(cfg.join(f)).unwrap()).unwrap()
    };
    let wanted = &read("package.json")["dependencies"];
    assert!(wanted["@opencode-ai/plugin"].is_string());
    assert_eq!(
        &read("package-lock.json")["packages"][""]["dependencies"],
        wanted
    );
}

/// Item 6: só pasta com o nome do Spark e de processo morto.
#[test]
fn stale_cleanup_only_removes_dead_owners() {
    let root = std::env::temp_dir().join(format!("spark-teste-varre-{}", std::process::id()));
    let mut child = std::process::Command::new("cmd")
        .args(["/C", "exit"])
        .spawn()
        .unwrap();
    let dead = child.id();
    child.wait().unwrap();
    let mut other = std::process::Command::new("cmd")
        .args(["/C", "ping -n 30 127.0.0.1 >NUL"])
        .spawn()
        .unwrap();
    let hex = "0123456789abcdef";
    let gone = root.join(format!("{dead}-1-{hex}"));
    let keep = [
        root.join(format!("{}-1-{hex}", other.id())),
        root.join(format!("{}-1-{hex}", std::process::id())),
        root.join(format!("{dead}-1-abc")),
        root.join(format!("{dead}-fotos")),
        root.join("qualquer"),
    ];
    for d in keep.iter().chain([&gone]) {
        std::fs::create_dir_all(d).unwrap();
    }
    // Junção com nome de pasta morta: nem ela nem o destino são tocados.
    let target = root.join("alvo");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join("fica"), "x").unwrap();
    let link = root.join(format!("{dead}-2-{hex}"));
    drop(child);
    let made = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&link)
        .arg(&target)
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(made.success());

    config::remove_stale_dirs(&root);
    other.kill().unwrap();
    other.wait().unwrap();
    assert!(!gone.exists());
    for d in &keep {
        assert!(d.exists(), "{}", d.display());
    }
    assert!(link.exists() && target.join("fica").exists());
    std::fs::remove_dir(&link).unwrap();
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn hook_regex_is_the_complement_of_the_list() {
    assert_eq!(
        config::complement_regex(&["ab"]),
        "^(?:[^a].*|a(?:[^b].*|b.+|)|)$"
    );
    let hooks = config::agy_hooks();
    let matcher = hooks["spark"]["PreToolUse"][0]["matcher"].as_str().unwrap();
    assert!(matcher.starts_with("^(?:[^crs].*|"), "{matcher}");
}
