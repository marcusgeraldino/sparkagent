# Spark — Arquitetura (Fase 0)

Spark é um assistente de IA para desktop, leve e modular. Núcleo em Rust (Tauri 2),
interface em HTML/CSS/TS (WebView2), motor de IA = **Claude CLI** (`claude`) rodando
**Haiku**, mantido **aquecido** em segundo plano. Ações do sistema são expostas ao
modelo como um servidor **MCP** (`spark-mcp`).

```
Ctrl+Espaço / bandeja ──► overlay (src/) ──invoke("ask")──► engine (src-tauri/src/engine)
                                                              │ stdin  (stream-json)
                                                              ▼
                                               claude -p --model haiku ... (processo quente)
                                                              │ MCP stdio
                                                              ▼
                                                      spark-mcp.exe (crates/spark-mcp)
                                                      abrir_app, volume, ...
overlay ◄── eventos spark://delta | spark://done | ... ◄─────┘ stdout (stream-json)
```

## Layout do repositório

| Caminho | Dono | Conteúdo |
|---|---|---|
| `Cargo.toml` | núcleo | workspace (`src-tauri`, `crates/spark-mcp`), perfil release |
| `src-tauri/src/lib.rs`, `main.rs` | núcleo | builder Tauri, bandeja, atalho global, janela overlay |
| `src-tauri/src/engine/**` | engine | gerência do processo `claude`, parser stream-json, comandos Tauri |
| `crates/spark-mcp/**` | módulos | servidor MCP stdio com as ferramentas do Spark |
| `src/**`, `index.html` | interface | overlay |

## Contrato interface ⇄ núcleo

### Comandos Tauri (frontend → Rust, via `invoke`)

| Comando | Args | Retorno | Dono |
|---|---|---|---|
| `ask` | `{ text: string }` | `Promise<number>` = `turn_id` | engine |
| `reset_conversation` | — | `Promise<void>` | engine |
| `engine_status` | — | `Promise<EngineStatus>` | engine |
| `hide_overlay` | — | `Promise<void>` | núcleo (lib.rs) |

`ask` rejeita (string de erro) se o motor estiver ocupado ou indisponível.

### Eventos (Rust → frontend, via `listen`)

| Evento | Payload |
|---|---|
| `spark://status` | `EngineStatus` |
| `spark://delta` | `{ turn_id: number, text: string }` — pedaço de texto em streaming |
| `spark://tool` | `{ turn_id: number, name: string }` — modelo começou a usar uma ferramenta |
| `spark://done` | `{ turn_id: number, text: string, duration_ms: number }` — `text` é a resposta completa |
| `spark://error` | `{ turn_id: number \| null, message: string }` |
| `spark://overlay-shown` | `null` — overlay ficou visível (focar o input) |

```ts
type EngineStatus = {
  state: "starting" | "ready" | "busy" | "error" | "unavailable";
  model: string;          // ex.: "haiku"
  detail: string | null;  // mensagem legível (erro, "claude não encontrado", ...)
};
```

Payloads em `snake_case` (serde padrão).

## Motor (engine)

Processo quente:

```
claude -p --model <model> --tools "WebSearch,WebFetch" --system-prompt <prompt>
       --no-session-persistence
       --input-format stream-json --output-format stream-json
       --verbose --include-partial-messages
       [--mcp-config <tmp/spark-mcp.json> --strict-mcp-config]
       --allowedTools "WebSearch,WebFetch[,mcp__spark__*]"
```

- Entrada (uma linha por mensagem): `{"type":"user","message":{"role":"user","content":"[agora: domingo, 20/12/2026 18:42, UTC-03:00] <texto>"}}`
  (o carimbo de data/hora local vai em toda mensagem: `engine/clock.rs`)
- Pesquisa na web: ferramentas embutidas `WebSearch`/`WebFetch` do Claude Code (sem Bash, sem arquivos). Na voz, o núcleo
  fala "Vou pesquisar." quando a pesquisa começa, se ainda não disse nada no turno.
- Saída relevante:
  - `{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"..."}}}`
  - `{"type":"stream_event","event":{"type":"content_block_start","content_block":{"type":"tool_use","name":"..."}}}`
  - `{"type":"result","subtype":"success"|...,"is_error":bool,"result":"...","duration_ms":n}` → fim do turno
- **Não usar `--bare`**: ele ignora o login OAuth da assinatura.
- Medido (Haiku 5.5): ~0,8 s até a 1ª palavra com o processo quente, contra ~2,2 s com processo frio.
- Um processo **principal** e um **reserva** já aquecido. `reset_conversation`, queda do processo
  ou inatividade > `idle_reset_minutes` → promove o reserva e aquece outro em segundo plano.
- No Windows, os processos filhos sobem com `CREATE_NO_WINDOW` (sem console piscando).
- `spark-mcp.exe` é procurado ao lado do executável atual (`current_exe().parent()`). Com o workspace,
  `target/<perfil>/` contém os dois binários. Se não existir, o motor sobe sem MCP e registra aviso.

## Configuração (Fase 0)

Valores padrão no código, sobrescritos opcionalmente por `%APPDATA%\com.spark.assistant\config.json`:

```json
{ "claude_path": "claude", "model": "haiku", "idle_reset_minutes": 10, "system_prompt": "..." }
```

## Pendências conhecidas (da revisão da Fase 0)

- **Instalador (NSIS):** o bundle ainda não inclui o `spark-mcp.exe`. Antes de distribuir, empacotar como `externalBin`
  (sidecar com sufixo de target triple) e fazer o motor procurá-lo também no diretório de recursos, mostrando erro se não achar.
- **Claude via shim `.ps1`:** se `claude_path` apontar para um `.ps1` (instalação via npm), o `CreateProcess` não o executa.
  Resolver para o executável nativo ou para `node` + entrypoint. O `claude.exe` nativo (instalador oficial) funciona.
- **Volume real** ainda não validado numa máquina com saída de áudio ativa.
- **Confirmação de ações (Fase 2):** pesquisa na web e ferramentas locais dividem o mesmo modelo, e as ferramentas `mcp__spark__*`
  são pré-autorizadas. Uma página maliciosa pode induzir o modelo a abrir uma URL (ex.: phishing), mudar o volume ou encerrar a
  conversa. A execução arbitrária de programas já está bloqueada pela lista de permissões do `abrir_app`. Plano: um canal local
  spark-mcp → núcleo (pipe nomeado) para pedir confirmação no overlay ("Abrir site X? Enter/Esc") quando a ação não foi pedida
  explicitamente pelo usuário ou quando o turno usou WebSearch/WebFetch.

## Fase 1: voz (contrato interface ⇄ núcleo)

Fluxo: "Spark" (ou **segurar Ctrl+Espaço**, ou o botão de microfone) → ouvir → transcrever (local) → `ask` no motor →
a resposta aparece em texto **e** é falada frase a frase (local), quando a pergunta veio por voz.
Tocar Ctrl+Espaço rápido continua abrindo/fechando o overlay em modo texto.

### Comandos

| Comando | Args | Efeito |
|---|---|---|
| `voice_listen` | — | começa a ouvir agora (sem palavra de ativação); se estiver falando, para de falar antes |
| `voice_cancel` | — | cancela a escuta/transcrição e para de falar |
| `voice_status` | — | `Promise<VoiceStatus>` |

### Eventos

| Evento | Payload |
|---|---|
| `spark://voice` | `VoiceStatus` (mudou o estado) |
| `spark://voice-level` | `{ level: number }`, de 0 a 1, até ~20/s, só durante `listening` |
| `spark://voice-turn` | `{ turn_id: number, text: string }`: o núcleo transcreveu e já chamou `ask`; a interface adota esse turno como o atual (pergunta = `text`) |
| `spark://models` | `{ id: string, downloaded: number, total: number \| null, done: boolean }`: download dos modelos (1ª execução) |

```ts
type VoiceStatus = {
  state: "loading" | "idle" | "listening" | "transcribing" | "speaking" | "off" | "error";
  detail: string | null;   // ex.: "Baixando modelos de voz…", "Microfone não encontrado"
};
```
`loading` = baixando/carregando modelos; `idle` = esperando "Spark"; `off` = voz desativada/indisponível (o texto continua funcionando).

### Conversa contínua (voz)

Uma conversa começa com "Spark", segurar o atalho ou o botão de microfone. Depois de cada resposta falada, o núcleo
(`src-tauri/src/voice.rs`, `maybe_resume`) volta a ouvir sozinho, ~350 ms depois do fim da fala. Ela termina quando:
- o modelo chama a ferramenta `mcp__spark__encerrar_conversa` (o usuário se despediu ou pediu para parar). O núcleo
  observa a chamada no evento `spark://tool`, deixa a despedida ser falada e não volta a ouvir;
- o usuário fica em silêncio por `no_speech_timeout_s` (5 s) depois de o Spark voltar a ouvir;
- Esc / `voice_cancel`, transcrição vazia ou erro no turno.
Sem cancelamento de eco: com alto-falante (sem fone), falar por cima da resposta não a interrompe; use o atalho ou Esc.
