//! Sobe o binário e conversa JSON-RPC via stdio: initialize + tools/list.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

#[test]
fn lista_as_ferramentas() {
    let mut filho = Command::new(env!("CARGO_BIN_EXE_spark-mcp"))
        .env_remove("SPARK_CONFIRM_PIPE")
        .env_remove("SPARK_CONFIRM_TOKEN")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("sobe spark-mcp");
    let mut entrada = filho.stdin.take().unwrap();
    let mut saida = BufReader::new(filho.stdout.take().unwrap());

    let mut enviar = |v: Value| {
        writeln!(entrada, "{v}").unwrap();
        entrada.flush().unwrap();
    };
    let mut ler = || -> Value {
        let mut linha = String::new();
        saida.read_line(&mut linha).expect("lê resposta");
        serde_json::from_str(&linha).unwrap_or_else(|e| panic!("JSON inválido {linha:?}: {e}"))
    };

    enviar(
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
        "protocolVersion":"2025-06-18","capabilities":{},
        "clientInfo":{"name":"teste","version":"0"}}}),
    );
    let init = ler();
    assert_eq!(init["result"]["serverInfo"]["name"], "spark");

    enviar(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
    enviar(json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}));
    let lista = ler();
    let mut nomes: Vec<String> = lista["result"]["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();
    nomes.sort();
    assert_eq!(
        nomes,
        [
            "abrir_app",
            "buscar_conversas",
            "definir_volume",
            "encerrar_conversa",
            "esquecer",
            "lembrar",
            "obter_volume",
            "ver_tela"
        ]
    );

    // alvo inválido deve voltar como erro de ferramenta, sem abrir nada
    enviar(
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{
        "name":"abrir_app","arguments":{"alvo":"a & b"}}}),
    );
    let r = ler();
    assert_eq!(r["result"]["isError"], true, "{r}");

    // Fail-closed: alvo válido e volume válido, mas sem canal de confirmação nada é executado.
    enviar(
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{
        "name":"abrir_app","arguments":{"alvo":"calculadora"}}}),
    );
    let r = ler();
    assert_eq!(r["result"]["isError"], true, "{r}");
    assert!(r.to_string().contains("não foi confirmada"), "{r}");
    enviar(
        json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{
        "name":"definir_volume","arguments":{"nivel":50}}}),
    );
    let r = ler();
    assert_eq!(r["result"]["isError"], true, "{r}");

    enviar(
        json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{
        "name":"lembrar","arguments":{"fato":"Prefere respostas curtas"}}}),
    );
    let r = ler();
    assert_eq!(r["result"]["isError"], true, "{r}");

    drop(entrada);
    let _ = filho.kill();
    let _ = filho.wait();
}
