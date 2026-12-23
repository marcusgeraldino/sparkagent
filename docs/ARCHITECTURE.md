# Spark — Arquitetura (Fase 0)

Spark é um assistente de IA para desktop, leve e modular. Núcleo em Rust (Tauri 2),
interface em HTML/CSS/TS (WebView2), motor de IA escolhível (`crates/spark-engine`): um CLI
local (**Claude Code** com **Haiku** por padrão, **Codex**, **OpenCode** ou **Antigravity**)
ou API HTTP (**OpenRouter**), mantido **aquecido** em segundo plano. Ações do sistema são
expostas ao modelo como um servidor **MCP** (`spark-mcp`). Contrato de seleção de motor:
[MOTORES.md](MOTORES.md).

```
Ctrl+Espaço / bandeja ──► ilha (src/)    ──invoke("ask")──► engine (src-tauri/src/engine)
                                                              │ spark-engine (Io / Event)
                                                              ▼
                                               motor ativo: claude | codex | opencode | agy | OpenRouter
                                                              │ MCP stdio
                                                              ▼
                                                      spark-mcp.exe (crates/spark-mcp)
                                                      abrir_app, volume, ...
ilha    ◄── eventos spark://delta | spark://done | ... ◄─────┘
```

## Layout do repositório

| Caminho | Dono | Conteúdo |
|---|---|---|
| `Cargo.toml` | núcleo | workspace (`src-tauri`, `crates/spark-mcp`, `crates/spark-engine`, `crates/spark-voice`, `crates/spark-models`), perfil release |
| `src-tauri/src/lib.rs`, `main.rs` | núcleo | builder Tauri, bandeja, o que o atalho global faz (toque, segurar) |
| `src-tauri/src/shortcut.rs` | núcleo | qual é o atalho global: validação, registro e troca |
| `src-tauri/src/island.rs` | núcleo | janela `overlay` (a "ilha"): geometria, visibilidade, foco, aparência |
| `src-tauri/src/secrets.rs` | núcleo | chave do OpenRouter no Gerenciador de Credenciais do Windows |
| `src-tauri/src/engine/**` | engine | ciclo de vida dos workers, turnos, seleção de motor (`options.rs`) e comandos Tauri |
| `crates/spark-engine/**` | engine | contrato comum e drivers dos cinco motores (sem Tauri) |
| `crates/spark-mcp/**` | módulos | servidor MCP stdio com as ferramentas do Spark |
| `crates/spark-voice/**`, `crates/spark-models/**` | voz | áudio, KWS/VAD/ASR/TTS offline e download dos modelos |
| `src/**`, `index.html` | interface | a ilha (página Motor em `src/engines.ts`) |

## Janela (a "ilha")

As formas, a aparência em repouso e os comandos e eventos da ilha são o contrato de [INTERFACE.md](INTERFACE.md). Aqui
fica só como o núcleo (`src-tauri/src/island.rs`) cumpre.

- **Sem tremor:** a janela `overlay` é transparente, de tamanho fixo (752 x 480 lógicos), e `SetWindowRgn` recorta a área
  visível e clicável, filhos do WebView2 inclusive. Redimensionar a janela desloca o conteúdo por alguns quadros; trocar
  só o recorte, não.
- **Sem roubar foco:** mostrar e esconder é Win32 direto (`SW_SHOWNOACTIVATE`), nunca `show()`/`hide()` do Tauri. Só o
  texto e a confirmação tomam o foco; ao recolher ele volta para o app anterior. É janela de ferramenta (fora do Alt+Tab
  e da barra de tarefas).
- **"Em uso" não é "visível":** a ilha pode ficar sempre na tela. Quem precisa saber se o Spark está em uso (tela
  acordada, instalação automática) usa `island::is_engaged`: painel aberto ou confirmação pendente.
- **Atalho e perda de foco:** regras em [INTERFACE.md](INTERFACE.md), "Regras do núcleo".
- **Sem verificação periódica:** tela cheia, monitores e área útil chegam por `SetWinEventHook` e por uma janela oculta.
  O gancho de movimento vale só para a thread da janela em primeiro plano.
- Nada é mostrado antes de a interface chamar `island_layout` pela primeira vez (salvo uma confirmação).

## Contrato interface ⇄ núcleo

### Comandos Tauri (frontend → Rust, via `invoke`)

| Comando | Args | Retorno | Dono |
|---|---|---|---|
| `ask` | `{ text: string }` | `Promise<number>` = `turn_id` | engine |
| `reset_conversation` | — | `Promise<void>` | engine |
| `engine_status` | — | `Promise<EngineStatus>` | engine |
| `hide_overlay` | — | `Promise<void>` (recolhe a ilha para o repouso; nega confirmação pendente) | núcleo (lib.rs) |

Os demais comandos da ilha (`island_layout`, `island_open`, `island_drag`, `get_appearance`, `set_appearance`) estão em
[INTERFACE.md](INTERFACE.md). Os comandos de escolha de motor, modelos e chave de API (`engine_options`,
`engine_models`, `set_engine`, `set_api_key`) estão em [MOTORES.md](MOTORES.md).

`ask` rejeita (string de erro) se o motor estiver ocupado ou indisponível.

### Eventos (Rust → frontend, via `listen`)

| Evento | Payload |
|---|---|
| `spark://status` | `EngineStatus` |
| `spark://delta` | `{ turn_id: number, text: string }` — pedaço de texto em streaming |
| `spark://tool` | `{ turn_id: number, name: string }` — modelo começou a usar uma ferramenta |
| `spark://done` | `{ turn_id: number, text: string, duration_ms: number }` — `text` é a resposta completa |
| `spark://error` | `{ turn_id: number \| null, message: string }` |
| `spark://overlay-shown` | `{ reason: "text" \| "voice" \| "confirm" }`: o núcleo chamou a ilha |

`spark://island-rest` e `spark://appearance` estão em [INTERFACE.md](INTERFACE.md).

```ts
type EngineStatus = {
  provider: "claude" | "codex" | "opencode" | "antigravity" | "openrouter";
  provider_name: string;  // "Claude Code", "Codex", ...
  state: "starting" | "ready" | "busy" | "error" | "unavailable";
  model: string;          // ex.: "haiku"; "" = padrão do motor
  detail: string | null;  // mensagem legível (erro, CLI não encontrado, ...)
  warning: string | null; // aviso que não impede o uso (ex.: spark-mcp.exe ausente)
};
```

Payloads em `snake_case` (serde padrão).

## Motor (engine)

As 7 regras do contrato comum (`Worker`, `Io`, `Event`) ficam no topo de `crates/spark-engine/src/lib.rs`; os comandos
de seleção de motor e as regras de segurança compartilhadas estão em [MOTORES.md](MOTORES.md).

- **Núcleo (`src-tauri/src/engine/`):** `mod.rs` mantém o worker `active` (e um `spare` já aquecido onde
  `Provider::keeps_spare()` permite: Claude Code e OpenRouter; nos demais CLIs há só o `active`, pelo custo em memória),
  governa o turno (`turn.rs`), prefixa cada mensagem com `[agora: ...]` (`src-tauri/src/engine/clock.rs`) e a 1ª da
  conversa com `[memória: ...]`, e adapta o `system_prompt` (`config.rs`) fora do Claude. `options.rs` expõe a consulta e
  a troca de motor/modelo e valida a chave do OpenRouter (guardada via `src-tauri/src/secrets.rs`).
  `reset_conversation`, queda do processo ou inatividade > `idle_reset_minutes` descarta o ativo (promovendo o `spare`
  quando existe, ou reciclando pelo `watchdog`) e aquece outro em segundo plano. Na voz, o núcleo fala "Vou pesquisar."
  quando `WebSearch`/`WebFetch` começa, se ainda não disse nada no turno.
- **Processos e árvore (`crates/spark-engine/src/proc.rs`, `crates/spark-engine/src/job.rs`):** no Windows, todo
  processo filho sobe com `CREATE_NO_WINDOW` (sem console piscando), tem as últimas linhas do `stderr` drenadas em
  memória e entra num Job Object do worker aninhado no Job do app (`KILL_ON_JOB_CLOSE | BREAKAWAY_OK`: matar o worker
  mata toda a árvore dele, mas apps abertos pelo `spark-mcp` sobrevivem). Pasta de trabalho vazia: `%TEMP%\spark-motor`
  (`workdir()`).
- **`spark-mcp.exe`:** procurado ao lado do executável atual (`current_exe().parent()`). Com o workspace,
  `target/<perfil>/` contém os dois binários. Se não existir, o motor sobe sem MCP e registra aviso em
  `EngineStatus.warning`.

### Claude Code (`crates/spark-engine/src/claude/`)

Processo quente (`crates/spark-engine/src/claude/mod.rs` e `crates/spark-engine/src/claude/parser.rs`):

```
claude -p --model <model> --tools "WebSearch,WebFetch" --system-prompt <prompt>
       --no-session-persistence
       --input-format stream-json --output-format stream-json
       --verbose --include-partial-messages
       [--mcp-config <tmp/spark-mcp-<worker>-<rand>.json> --strict-mcp-config]
       --allowedTools "WebSearch,WebFetch[,mcp__spark__*]"
```

- Entrada (uma linha por mensagem direto no `stdin`, `Input::Claude`):
  `{"type":"user","message":{"role":"user","content":"[agora: domingo, 20/12/2026 18:42, UTC-03:00] <texto>"}}`;
  interrupção do turno mantendo a sessão via `control_request` (`subtype: "interrupt"`).
- Pesquisa na web: ferramentas embutidas `WebSearch`/`WebFetch` do Claude Code (sem Bash, sem arquivos).
- Saída relevante:
  - `{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"..."}}}`
  - `{"type":"stream_event","event":{"type":"content_block_start","content_block":{"type":"tool_use","name":"..."}}}`
  - `{"type":"result","subtype":"success"|...,"is_error":bool,"result":"...","duration_ms":n}` → fim do turno
- **Não usar `--bare`**: ele ignora o login OAuth da assinatura. O Claude não emite `init` antes da 1ª mensagem:
  `warm_up` aguarda uma janela curta (`CLAUDE_GRACE`) conferindo se o processo segue vivo.
- Medido (Haiku 5.5): ~0,8 s até a 1ª palavra com o processo quente, contra ~2,2 s com processo frio.

### Codex (`crates/spark-engine/src/codex.rs`, `crates/spark-engine/src/codex/`)

- Sobe `codex app-server --stdio` (JSON-RPC por linha) com `approval_policy='never'`, `sandbox_mode='read-only'`,
  telemetria/OTel desligadas, `RUST_LOG=off`, um arquivo temporário bloqueando `--log-dir` (desativa o banco de
  diagnóstico em disco) e `--disable` nas ferramentas internas (shell, browser, computer use, subagentes, memórias,
  plugins etc.).
- Lê `account/read` e `config/read` antes de `thread/start` (`ephemeral: true`, `environments: []`, `web_search: "live"`):
  desativa todos os MCPs da configuração do usuário, registra só o `spark` (recusa iniciar se já existir um MCP `spark`
  do usuário ou se o servidor não confirmar `readOnly` + `approvalPolicy: "never"`) e nega em `server_reply` qualquer
  pedido de aprovação fora dele. `crates/spark-engine/src/codex/turn.rs` traduz as notificações do turno sem I/O;
  `list_models` pagina `model/list`.

### OpenCode e Antigravity (`crates/spark-engine/src/acp.rs`, `crates/spark-engine/src/acp/`)

- Falam Agent Client Protocol (JSON-RPC por linha, `fs` e `terminal` negados em `clientCapabilities`).
  `crates/spark-engine/src/acp/session.rs` é a máquina de estados pura (`initialize` → `session/new` →
  `session/set_mode` ou `session/set_model` → `session/prompt`, cancelamento por `session/cancel`);
  `crates/spark-engine/src/acp/config.rs` isola cada CLI; `crates/spark-engine/src/acp/errors.rs` traduz erros de cota,
  login e modelo.
- **OpenCode 1.x** (`opencode --pure acp --print-logs --log-level ERROR`): a pasta pessoal e `XDG_CONFIG_HOME` apontam
  para uma pasta nova por processo em `%TEMP%\spark-opencode` (já com o `@opencode-ai/plugin` declarado, para o OpenCode não instalar nada por npm), desligando configurações de projeto, skills externas e
  MCPs do usuário (mantidas as credenciais), e `OPENCODE_CONFIG_CONTENT` define um agente exclusivo de nome aleatório
  com permissão que nega tudo, menos as 8 ferramentas do `spark-mcp` (servidor MCP de nome aleatório por sessão),
  `websearch` e `webfetch` fora da rede local (`crates/spark-engine/src/acp/guard.rs`; um nome de DNS que resolva para
  IP local ainda passa). O ambiente injetado é limpo ao subir o `spark-mcp`. `OPENCODE_ENABLE_EXA=1` habilita
  `websearch`, então a pesquisa na web do OpenCode passa pela Exa. O driver também lê o `stderr` para encerrar quando
  o CLI repete em silêncio um erro do provedor. Limitação: o OpenCode pode manter o próprio histórico de sessões em
  `~/.local/share/opencode`. Modelos via `opencode --pure models`.
- **OpenCode 2.x**: aceita a 2.6.7 ou mais nova (`@opencode/cli`); a 1.x (`opencode-ai`) continua, e as demais são
  recusadas com aviso. `launcher.rs` segue o pacote que o atalho do npm chama e guarda a versão. `opencode acp` sobe
  um servidor privado, filho do worker, sem usar nem iniciar o serviço em segundo plano do usuário; a listagem usa
  `models --standalone`, com configuração própria igualmente isolada. As proteções são as mesmas da 1.x, no formato da
  2.x: o MCP do Spark vai na configuração (`codemode: false`), políticas negam todo plugin externo (`plugin.use`) e
  todo MCP que não seja o do Spark (`mcp.use`), e automações e aquecimento de cache ficam desligados.
- **OpenCode com configuração remota** (`crates/spark-engine/src/acp/remote.rs`): as políticas de um `opencode auth
  login <url>` vencem as do Spark e poderiam liberar programas externos; por isso o Spark recusa abrir e listar o
  OpenCode quando há uma (na 1.x, também com uma organização do Console ativa), ou quando não consegue conferir. A
  conferência só lê `auth.json` e o banco do OpenCode, a cada abertura. Limites na 2.x: o banco (logins e sessões) é o
  do usuário; uma automação do usuário já disparada e pendente pode ser retomada pelo servidor do Spark, mesmo com
  `automations: false`; e uma organização do Console com política própria poderia fazer o OpenCode contatar o MCP
  dela, cujas ferramentas seguem negadas.
- **Antigravity** (`agy --no-server acp --gemini-dir <dir> --include-default-customizations=false`): cria uma pasta
  `.gemini` por worker em `%TEMP%\spark-agy`, com `toolPermission: "strict"`, `allowNonWorkspaceAccess: false`, `deny`
  para `command`/`write_file`/`execute_url`/`unsandboxed` e um hook `PreToolUse` (regex complementar) que só deixa
  chegar ao pedido de permissão `call_mcp_tool`, `search_web`, `read_url_content` e `read_file`. Na sessão, o driver
  só aprova `spark`, `search_web`, `read_url_content` (só páginas fora da rede local) e `read_file` dos schemas das 8
  ferramentas e do `instructions.md` do `spark-mcp` dentro dessa `.gemini`; qualquer outra ferramenta que chegue a
  completar encerra a sessão. Limitações: o bloqueio de leitura de arquivos depende do próprio CLI respeitar o modo
  `strict` e o hook; e o CLI grava o histórico da sessão em `%TEMP%\spark-agy` (apagado quando o worker termina, com
  limpeza das pastas de processos que já não existem). Modelos via `agy models`.

### OpenRouter (`crates/spark-engine/src/openrouter/`)

- Cliente HTTPS direto (`crates/spark-engine/src/openrouter/mod.rs`, `reqwest` + `rustls`/`ring`,
  `https://openrouter.ai/api/v1`, sem redirecionamentos nem cabeçalhos de atribuição). Valida a chave em `GET /key`,
  lista modelos com ferramentas em `GET /models?supported_parameters=tools` (padrão `openrouter/auto`) e faz streaming
  SSE de `POST /chat/completions` (`crates/spark-engine/src/openrouter/sse.rs`).
- O próprio driver sobe um `spark-mcp.exe` por worker e fala MCP stdio via `rmcp`
  (`crates/spark-engine/src/openrouter/mcp.rs`), expondo apenas `mcp__spark__<ferramenta>` e a pesquisa de servidor
  `openrouter:web_search`, até 8 rodadas de ferramentas por turno.
- `crates/spark-engine/src/openrouter/history.rs` mantém até 20 turnos (~120 mil caracteres) em memória, descartando
  turnos inteiros e removendo imagens de `ver_tela` ao fim do turno. `crates/spark-engine/src/openrouter/error.rs`
  classifica erros HTTP/stream e mascara a chave se ecoada.

## Configuração (Fase 0)

Valores padrão no código, sobrescritos opcionalmente por `%APPDATA%\com.spark.assistant\config.json`:

```json
{ "claude_path": "claude", "model": "haiku", "idle_reset_minutes": 10, "system_prompt": "...",
  "turn_timeout_secs": 120, "confirmar_acoes": "auto" }
```

`claude_path` e `model` seguem valendo para o Claude Code quando não há modelo escolhido para ele em `settings.json`
(campo `engine`, ver [MOTORES.md](MOTORES.md)). A chave do OpenRouter fica no Gerenciador de Credenciais do Windows
(`Spark/openrouter`, `src-tauri/src/secrets.rs`).

## Distribuição (instalador, sidecar, CLIs)

- **Sidecar `spark-mcp`:** declarado em `bundle.externalBin` (`binaries/spark-mcp`). `npm run build:sidecar`
  (`scripts/build-sidecar.mjs`) compila `spark-mcp` em release e copia para `src-tauri/binaries/spark-mcp-<triple>.exe`
  (gitignored); o `beforeBuildCommand` do Tauri e a CI o chamam. O `build.rs` do Tauri exige o arquivo mesmo para
  `cargo check/clippy/test`, então rode `npm run build:sidecar` uma vez depois de clonar. O instalador coloca o sidecar
  como `spark-mcp.exe` **ao lado do `spark.exe`**, que é onde `find_mcp_exe` procura. Se não achar, o motor segue sem
  ferramentas MCP e `EngineStatus.warning` leva o aviso à interface (indicador "sem ferramentas").
- **Resolução dos CLIs:** `crates/spark-engine/src/launcher.rs` resolve `claude` (`claude_path`), `codex`, `opencode` e
  `agy` para um `Launcher` (programa + argumentos iniciais): `.exe` nativo (`PATH`, `%APPDATA%\npm`, `~\.local\bin` e
  pastas em `%LOCALAPPDATA%`, como `Programs\OpenAI\Codex\bin` e `agy\bin`) ou, para os shims `.cmd`/`.ps1`/`.bat` do
  npm (`@anthropic-ai/claude-code`, `@openai/codex`, `opencode-ai`), o `bin` do `package.json` (`.exe` nativo ou `node`
  + JS). Último recurso: `npm root -g` (omitido na consulta rápida `engine_options`).
- **NSIS:** instalação por usuário (`currentUser`), pt-BR e inglês, atalho no menu Iniciar. O desinstalador remove só o
  que o instalador pôs; `%APPDATA%\com.spark.assistant` (config e modelos) é mantido.
- **CI/Release:** `.github/workflows/build.yml` só roda em PR para a `main`; commit direto na `main` e push de tag não
  disparam nada. PR aberto ou atualizado: verificação. PR mesclado com versão nova (sem tag `vX.Y.Z` publicada): Release em
  rascunho com `.sig` e `latest.json` do atualizador (ver "Atualizações"). Assinatura SignPath ainda não ativa (passos
  documentados no `build.yml`).
- **Lançar versão:** no PR, subir a versão em `package.json`, `package-lock.json`, `src-tauri/tauri.conf.json`, `Cargo.toml` e
  `Cargo.lock`; mesclar; revisar e publicar o rascunho. Não criar a tag à mão: ela nasce na publicação, no commit do merge.

## Atualizações (`src-tauri/src/updater.rs`, `tauri-plugin-updater`)

`updater::Machine` é a lógica pura (relógio vindo de fora, testada sem Tauri nem rede); o resto liga a máquina ao plugin,
à bandeja e à interface. Um laço de fundo (passo de 5 s, acordado por `Notify`) decide `Check`/`Download`/`Install`.

- **Agenda:** primeira verificação 25 s depois da partida; depois a cada 24 h (só com `auto_update_check`; "Verificar
  agora" ignora a opção). Toda verificação desfaz o "Depois". Falha automática: só log (e só tenta de novo em 24 h).
- **Fases (`phase`):** `idle` → `checking` → `available` → `downloading` → `ready` → `installing` (o plugin encerra o
  processo e o instalador NSIS, modo `passive`, reabre o Spark). Falha de download/instalação volta a `available` com
  `message` e **não** é repetida sozinha até a próxima verificação.
- **Quando instala:** o download nunca interrompe nada. O reinício (`Install`) só ocorre com **nenhum** turno do motor
  (`engine::is_busy`), voz ativa (`voice::interaction_active`: ouvindo, transcrevendo, falando ou conversa contínua) nem
  confirmação pendente (`confirm::has_pending`), e depois de 3 s seguidos de calma. Com "Atualizar agora" o pedido fica
  em espera (`waiting: true`) até lá. Com `auto_update_install` exige ainda a ilha **fora de uso** (`island::is_engaged` falso); uma versão silenciada por
  "Depois" não é instalada sozinha. Antes de o instalador assumir, `on_before_exit` fecha display/voz/motor como o `Exit`.
- **Segurança:** a assinatura minisign do pacote é verificada pelo plugin contra a chave pública do `tauri.conf.json`
  (`plugins.updater.pubkey`). A chave privada só existe nos secrets da CI. Endpoint:
  `https://github.com/marcusgeraldino/sparkagent/releases/latest/download/latest.json` (só enxerga Releases publicadas).
  Em builds de **debug**, `SPARK_UPDATE_ENDPOINT`/`SPARK_UPDATE_PUBKEY` apontam para um servidor de teste (ignorados em release).
- **Capability:** a interface NÃO chama o plugin; só os comandos abaixo. `capabilities/default.json` não ganha `updater:*`.

| Comando | Args | Efeito |
|---|---|---|
| `update_status` | — | `Promise<UpdateStatus>` |
| `update_check` | — | "Verificar agora" (também com a opção desligada); devolve o `UpdateStatus` final (erro em `message`) |
| `update_install` | — | "Atualizar agora": baixa, valida e instala quando o Spark estiver ocioso; devolve o estado |
| `update_dismiss` | — | "Depois": silencia a versão até o próximo início/verificação |
| `set_update_options` | `autoCheck: bool, autoInstall: bool` | grava em `settings.json` (atômico) |

`UpdateStatus = { current: string, phase: "idle"|"checking"|"available"|"downloading"|"ready"|"installing", version: string|null,
notes: string|null, banner: bool, waiting: bool, downloaded: u64, total: u64|null, up_to_date: bool, message: string|null }`.
`banner` = mostrar a faixa (versão nova não silenciada, ou atualização já pedida em andamento).

| Evento | Payload |
|---|---|
| `spark://update` | `UpdateStatus`; emitido a cada mudança (incluindo progresso do download, a cada 1 %) |

**Bandeja:** com versão nova, o item "Atualizar para vX.Y.Z" entra no menu (dispara `update_install`, vira "Baixando…"/
"Instalando…" desabilitado) e o tooltip passa a "Spark — atualização vX disponível". Não há notificação do sistema.

**Release (CI):** `bundle.createUpdaterArtifacts: true`; o passo de build do job `release` recebe `TAURI_SIGNING_PRIVATE_KEY`
e `_PASSWORD` dos secrets, e a `tauri-action` (`uploadUpdaterJson`, `updaterJsonPreferNsis`, `uploadUpdaterSignatures`) anexa o
`.sig` e o `latest.json` à Release em rascunho. O `check` não vê os secrets nem roda `tauri build`. Build local sem a chave:
`npm run build:local` (`src-tauri/tauri.local.conf.json`). Com a SignPath, o `.sig` precisa ser gerado sobre o instalador
**já assinado** (nota no `build.yml`).

**Teste do fluxo real:** `npm run test:updater` gera chaves de TESTE temporárias, assina um instalador falso 99.0.0, serve
manifestos locais e roda `src-tauri/tests/updater_e2e.rs`: o plugin detecta, baixa e valida a assinatura (recusa pacote
adulterado e chave pública trocada); para antes de instalar.

## Pendências conhecidas

- **Volume real** ainda não validado numa máquina com saída de áudio ativa.
- **Assinatura de código** (SignPath Foundation) pendente de aprovação.

## Fase 1: voz (contrato interface ⇄ núcleo)

Fluxo: "Spark" (ou **segurar Ctrl+Espaço**, ou o botão de microfone) → ouvir → transcrever (local) → `ask` no motor →
a resposta aparece em texto **e** é falada frase a frase (local), quando a pergunta veio por voz.
Tocar Ctrl+Espaço rápido cancela a voz ativa; sem voz, abre ou recolhe o painel de texto.

### Comandos

| Comando | Args | Efeito |
|---|---|---|
| `voice_listen` | — | começa a ouvir agora (sem palavra de ativação); se estiver falando, para de falar antes |
| `voice_cancel` | — | cancela a escuta/transcrição e para de falar |
| `voice_status` | — | `Promise<VoiceStatus>` |

### Eventos

| Evento | Payload |
|---|---|
| `spark://voice` | `VoiceStatus` (mudou o estado, o detalhe, `conversation` ou `error_source`) |
| `spark://voice-level` | `{ level: number }`, de 0 a 1, até ~20/s, só durante `listening` |
| `spark://voice-turn` | `{ turn_id: number, text: string }`: o núcleo transcreveu e já chamou `ask`; a interface adota esse turno como o atual (pergunta = `text`) |
| `spark://models` | `{ id: string, downloaded: number, total: number \| null, done: boolean }`: download dos modelos (1ª execução ou troca de voz) |

```ts
type VoiceStatus = {
  state: "loading" | "idle" | "listening" | "transcribing" | "speaking" | "off" | "error";
  detail: string | null;   // ex.: "Baixando modelos de voz…", "Microfone não encontrado"
  conversation: boolean;   // há sessão de voz em andamento, mesmo em "idle"
  error_source: "input" | "output" | null; // em "error": microfone ou saída; null se não for de dispositivo
};
```
`loading` = baixando/carregando modelos; `idle` = esperando "Spark"; `off` = voz desativada/indisponível (o texto continua funcionando).
`conversation` fica `true` do "Spark"/atalho/botão até o fim da conversa contínua, inclusive em `idle` (esperando o modelo,
ou na pausa antes de voltar a ouvir): a interface usa para oferecer "parar". Se o download dos modelos falhar, o estado é
`error` com o motivo em `detail` (o texto continua funcionando).

### Dispositivos de áudio e configurações

Sem escolha do usuário (`null`), saída e microfone **acompanham o padrão do Windows** (papéis console/multimídia): o
`spark-voice` ouve `IMMNotificationClient` (troca do padrão, dispositivo plugado/removido) e, como rede de segurança, confere
a cada 3 s quando ocioso e **antes de cada resposta falada**; se o padrão mudou, fecha e reabre no novo. O microfone só é
reaberto entre falas (a palavra de ativação continua valendo no novo). Com áudio tocando, a frase em curso termina no
dispositivo antigo. Com dispositivo escolhido, o padrão é ignorado; se o escolhido sumir, usa o padrão e avisa em
`VoiceStatus.detail` (estado `idle`), e volta ao escolhido quando ele reaparecer. API Rust: `spark_voice::audio_devices()`,
`device_exists`, `Voice::set_output_device(Option<String>)`, `Voice::set_input_device(Option<String>)`.

Ids = id do endpoint WASAPI (`wasapi:{0.0.0.00000000}.{guid}`; único e estável). Rótulos = nome do sistema; nomes repetidos
ganham ` (1)`, ` (2)` (ordem dos ids).

Configurações persistentes em `%APPDATA%\com.spark.assistant\settings.json` (separado do `config.json`; escrita atômica;
ausente ou corrompido = padrão do Windows):

```json
{ "engine": { "provider": "claude", "models": {} },
  "output_device": null, "input_device": null, "voice": null, "hotkey": null, "wake_display": true, "screen_vision": false, "memory": true, "history": false,
  "auto_update_check": true, "auto_update_install": false,
  "appearance": { "rest_mode": "capsule", "mascot_opacity": 0.45, "hide_in_fullscreen": true },
  "mascot_position": null }
```
`wake_display` (padrão `true`; arquivos antigos sem o campo ficam ligados): acordar o monitor ao chamar o Spark (abaixo).
`auto_update_check` (padrão `true`) e `auto_update_install` (padrão `false`): ver "Atualizações". Arquivos antigos sem esses
campos ficam com os padrões. `engine` guarda o motor e o modelo por motor (ver [MOTORES.md](MOTORES.md)), `appearance` é
a aparência da ilha (tipo em [INTERFACE.md](INTERFACE.md)) e `mascot_position` o centro do mascote em px físicos
(`null` = topo central); um valor inválido em um deles vira o padrão sem descartar o resto do arquivo. `set_settings`
aceita um objeto **parcial** (campo ausente fica como está; `null` em dispositivo = padrão do Windows) e **não muda** o
motor, a voz, o atalho, as opções de atualização, a aparência nem a posição, mesmo se vierem: elas só mudam por
`set_engine`, `set_voice`, `set_hotkey`, `set_update_options`, `set_appearance` e o arrasto do mascote.

**Voz do Spark:** `voice` é o id de uma voz de `spark_models::VOICES` (`null` ou desconhecido = a padrão, `tts-pt`). Só a
escolhida é baixada. `set_voice` baixa e carrega **antes** de gravar, então uma falha deixa a anterior valendo; a troca passa
pela fila de síntese (`Voice::set_voice`) e as frases já enfileiradas saem na voz antiga. Uma troca por vez, e nenhuma
enquanto a voz está em `loading`. Todas usam os mesmos dados do espeak-ng, que são globais no processo: ao incluir uma voz,
confira que o `espeak-ng-data` do pacote é igual ao das outras. Na partida, locks de download que sobraram são apagados.

**Atalho global:** `hotkey` é a combinação (`"control+alt+KeyK"`; `null` ou inválida = Ctrl+Espaço). Precisa de Ctrl ou Alt,
exceto F1 a F24; tecla Windows, pontuação, teclado numérico e combinações essenciais (Ctrl+C, Alt+F4...) são recusadas.
`set_hotkey` registra o novo e grava antes de soltar o antigo, então uma falha deixa o antigo valendo. Durante a captura
(`hotkey_capture`, só com o painel aberto) o atalho atual não age: o núcleo emite `spark://hotkey-pressed`.

Gravações do `settings.json` são uma por vez e fora da thread principal; as leituras nunca esperam o disco.

| Comando | Args | Efeito |
|---|---|---|
| `audio_devices` | — | `Promise<{ outputs: Dev[], inputs: Dev[] }>`, `Dev = { id: string, label: string, is_default: boolean }` |
| `get_settings` | — | `Promise<Settings>`: o objeto do `settings.json` acima |
| `set_settings` | `settings` (parcial: `output_device`, `input_device`, `wake_display`, `screen_vision`, `memory`, `history`) | valida os ids enviados (erro legível se não existir), grava e aplica na hora, sem reiniciar |
| `test_output` | — | fala "Teste de som do Spark." na saída atual; erro legível se a voz não carregou |
| `voice_options` | — | `Promise<{ id, name, description, size_mb, installed, current }[]>`: vozes disponíveis |
| `set_voice` | `id` | baixa a voz se faltar, carrega, grava e aplica na hora; só responde no fim (ver "Voz do Spark") |
| `hotkey_status` | — | `Promise<{ label, is_default, registered }>`; `registered: false` = outro programa usa a combinação |
| `set_hotkey` | `hotkey: string \| null` | valida, registra, grava e aplica na hora (`null` = o padrão); devolve o mesmo que `hotkey_status` |
| `hotkey_capture` | `active: bool` | a página Atalhos começou ou parou de esperar uma combinação |
| `audio_in_use` | — | `Promise<{ output: string, input: string }>`: rótulos em uso agora (extra; `""` = ainda não aberto) |

| Evento | Payload |
|---|---|
| `spark://audio-device` | `{ output: string, input: string }`: rótulos em uso; emitido quando algum muda (inclusive ao seguir o padrão do Windows) |

### Acordar o monitor (`src-tauri/src/display.rs`)

Se o som sai pelo monitor (HDMI/DisplayPort) e ele entra em descanso, o Windows **remove o endpoint de áudio** (medido: some
~0,3–0,6 s depois de apagar a tela). Com `wake_display` ligado, ao iniciar uma interação (palavra de ativação, atalho, botão do
microfone, painel aberto) o Spark chama `SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED)` **e** um `SendInput` de
movimento de mouse nulo (dx=dy=0, não mexe no cursor). Medido (`examples/wake_display`): só o primeiro **não** liga uma tela já
apagada (20 s sem saída); com o `SendInput` o endpoint volta em ~0,4–0,5 s.

A tela é mantida acordada enquanto há interação (ilha em uso, ouvindo, transcrevendo, falando ou conversa contínua) e solta
com `SetThreadExecutionState(ES_CONTINUOUS)` ~3 s depois que ela acaba (Esc, fim da conversa, painel recolhido sem voz, erro),
ao desligar a opção, ao sair do app e por um timeout de segurança de 10 min sem atividade. Uma thread própria (`spark-display`)
segura o estado (ele vale por thread e some com ela); `display::Wake` é a máquina de estados pura e testada.

Fala sem saída: com frase na fila e sem saída, o `spark-voice` espera até 5 s a saída (padrão ou escolhida) reaparecer, mantendo a
fila; Esc interrompe na hora. Passado o prazo, descarta o resto da resposta e emite o erro amigável uma vez. O log (info) registra
quando a tela é acordada/liberada e quanto a saída levou para voltar.

Abertura dos dispositivos: o cpal tem um "handle padrão virtual" (ativação por `ActivateAudioInterfaceAsync`). Com um fluxo de
entrada aberto num handle padrão, ativar a saída num handle padrão falha com `RPC_E_CHANGED_MODE` (0x80010106) e o Spark ficava
mudo ao acordar o monitor. Por isso `audio.rs` resolve o padrão para o endpoint **específico** (pelo id) e o abre por
`IMMDevice::Activate`; quem acompanha a troca do padrão é o `devices::DefaultWatch` (notificação + conferência periódica).
Reprodução: `examples/com_mode.rs --sleep --mic` e `examples/engine_wake.rs`.

### Log

`%LOCALAPPDATA%\com.spark.assistant\logs\spark.log` (`tauri-plugin-log`, nível info, 500 KB por arquivo + 1 anterior datado).
Registra dispositivos abertos/trocados, reaberturas e erros de áudio. Nunca o conteúdo das conversas (transcrições só em
`debug`, desligado).

### Conversa contínua (voz)

Uma conversa começa com "Spark", segurar o atalho ou o botão de microfone. Depois de cada resposta falada, o núcleo
(`src-tauri/src/voice.rs`, `maybe_resume`) volta a ouvir sozinho, ~350 ms depois do fim da fala. Ela termina quando:
- o modelo chama a ferramenta `mcp__spark__encerrar_conversa` (o usuário se despediu ou pediu para parar). O núcleo
  observa a chamada no evento `spark://tool`, deixa a despedida ser falada e não volta a ouvir;
- o usuário fica em silêncio por `no_speech_timeout_s` (5 s) depois de o Spark voltar a ouvir;
- Esc / `voice_cancel`, transcrição vazia ou erro no turno.
Sem cancelamento de eco: com alto-falante (sem fone), falar por cima da resposta não a interrompe; use o atalho, o botão
parar ou Esc (o Esc só chega com o foco na ilha).

## Fase 2: confirmação de ações (núcleo ⇄ spark-mcp ⇄ interface)

Pesquisa na web e ferramentas locais dividem o mesmo modelo, e as `mcp__spark__*` são pré-autorizadas: uma página
maliciosa poderia induzir o modelo a abrir uma URL de phishing ou mexer no volume. Por isso `abrir_app` e
`definir_volume` (no `spark-mcp`) **pedem permissão ao núcleo** antes de executar; o núcleo aprova na hora ou pergunta
ao usuário (ilha ou voz). `obter_volume` e `encerrar_conversa` não passam pelo canal.

### Canal spark-mcp → núcleo

- Pipe nomeado `\\.\pipe\spark-confirm-<128 bits em hex>` (nome aleatório por execução), 1ª instância com
  `FILE_FLAG_FIRST_PIPE_INSTANCE`, `PIPE_REJECT_REMOTE_CLIENTS` e DACL protegida (`D:P(A;;GA;;;SY)(A;;GA;;;OW)`: só
  SYSTEM e o usuário que roda o Spark). Uma instância nova fica sempre esperando (um `spark-mcp` por worker).
- **Token por worker**: cada worker passa ao seu `spark-mcp` (no Claude, via arquivo `%TEMP%\spark-mcp-<worker>-<rand>.json`;
  nos demais CLIs, na config MCP da sessão; no OpenRouter, direto no processo) `env` = `SPARK_CONFIRM_PIPE`,
  `SPARK_CONFIRM_TOKEN` (aleatório, só dele) e `SPARK_CONFIRM_PID` (PID do núcleo).
  O núcleo só atende o token do worker **ativo com turno em andamento**; qualquer outro → `sem_turno`. O arquivo é
  apagado quando o worker é descartado (e os restos de execuções anteriores, na inicialização).
- Protocolo: uma requisição por conexão, JSON por linha (máx. 4 KB, leitura em até 2 s).
  - pedido: `{"token":"..","acao":"abrir_url"|"abrir_app"|"abrir_pasta"|"abrir_configuracoes"|"definir_volume"|"ver_tela"|"lembrar"|"esquecer"|"buscar_conversas","alvo":"<texto canônico>","descricao":"<frase curta pt-BR>"}`
  - resposta: `{"aprovado":true}` ou `{"aprovado":false,"motivo":"usuario"|"tempo"|"cancelado"|"sem_turno"|"invalido"}`
- `alvo` e `descricao` são gerados pelo `spark-mcp` a partir do alvo **já classificado** (URL: host em destaque +
  URL normalizada, ex. `exemplo.com — https://exemplo.com/x`), nunca de texto livre do modelo; são limitados a 300
  caracteres e sem controles/bidi (o núcleo sanitiza de novo).
- **Identidade do servidor:** depois de conectar e ANTES de enviar o token, o cliente confere
  `GetNamedPipeServerProcessId` == `SPARK_CONFIRM_PID` (outro processo do mesmo usuário poderia criar instâncias extras
  do pipe; `FIRST_PIPE_INSTANCE` só protege a primeira). Diferente ou ausente → não executa.
- **Fail-closed** no cliente: sem as variáveis, pipe indisponível, erro ou 35 s sem resposta → a ação não é executada e a
  ferramenta devolve erro ao modelo ("O usuário recusou esta ação. Não tente novamente…" / "A ação não foi confirmada…").

### Política (`confirm::needs_ask`, função pura)

**Contaminação por worker:** qualquer `WebSearch`/`WebFetch` lido do stdout de um worker o marca como contaminado até
reset/promoção (o contexto do Claude é o que importa, não o turno). Contaminado ⇒ **todas** as ações (url, app, pasta,
configurações, volume) perguntam; senão aprova na hora. A marcação vive no worker (indexada pelo token dele) e vale para
todo evento lido, inclusive a drenagem pós-interrupt e fora de turno, antes de qualquer checagem de "turno atual/mudo".

`config.json`: `"confirmar_acoes": "auto"` (padrão) ou `"sempre"` (pergunta tudo; valor desconhecido vale `sempre`).
Não há como desligar. Sem turno em andamento → `sem_turno`. Um pedido pendente por vez: um segundo, enquanto há
pendente, é negado (`cancelado`).

**Barreira stdout × pipe (por chamada):** o pedido pode chegar ao pipe antes de o motor processar eventos já emitidos no
stdout. A mensagem `assistant` completa (com o `input` do `tool_use`) sai no stdout antes de o claude executar a
ferramenta (verificado no stream real: vem antes do `tool_result`), e o stdout é ordenado. O parser extrai
`ToolCalls(nome, input)`; cada `tool_use` de `mcp__spark__abrir_app` / `mcp__spark__definir_volume` lido no turno atual
vira um **crédito** do worker. O `spark-mcp` manda no pedido o campo `entrada` (argumentos crus: `{"alvo":..}` ou
`{"nivel":..,"mudo":..}`); o núcleo só aprova se existir um crédito não consumido da MESMA ferramenta com entrada igual
(JSON normalizado: ordem de chaves e `null`s de topo não contam), que é então consumido. Créditos são descartados no
início e no fim (e no cancelamento) de cada turno; a drenagem de resíduos e eventos fora de turno não geram crédito.
Verificar turno/token, casar+consumir o crédito e decidir (aprovar já / abrir pergunta) acontece numa única seção
crítica do lock do Hub. Sem correspondência em 3 s → **pergunta** (nunca aprova). Workers descartados são aposentados:
eventos tardios do `drive` antigo não recriam estado.

**Autenticação do cliente:** além do token, o servidor lê `GetNamedPipeClientProcessId` e exige que o processo seja
descendente (cadeia de pais via Toolhelp) do processo do motor do worker dono do token (ou do próprio Spark, no
OpenRouter); senão → `invalido`.

### Memória (`lembrar` e `esquecer`, `src-tauri/src/memory.rs`)

- Fatos curtos (até 200 caracteres cada, 2.000 no total) em `%APPDATA%\com.spark.assistant\memory.json`, com escrita atômica.
  O número de um fato nunca é reaproveitado. Arquivo ilegível é posto de lado (`memory-ilegivel-*.json`), nunca sobrescrito.
- **Leitura:** o motor põe o bloco `[memória: ...]` antes da **primeira** mensagem de cada conversa. No prompt de sistema
  não serve: o processo reserva já está aquecido e ficaria com uma versão antiga.
- **Escrita:** `lembrar {fato}` e `esquecer {numero}` passam pelo canal, com token, PID, barreira e política. Depois da web
  ou da tela, perguntam: sem isso, uma página poderia plantar uma instrução que valeria em todas as conversas. O
  cartão mostra (e a voz lê) o fato tirado da `entrada` ou da própria memória, não o `alvo` mandado pelo cliente.
- Quem grava é o núcleo. A resposta traz `"texto"` (resultado para o modelo) ou `"erro"`.
- Os fatos ficam numa linha, sem controles nem colchetes, para não fechar o bloco. O prompt os trata como anotações, nunca ordens.
- `settings.json`: `memory` (padrão `true`). Desligada, nada é enviado nem gravado; a lista continua no disco.
- Comandos: `memory_list` → `{ id, text, created }[]`, `memory_forget { id }`, `memory_clear`. Evento: `spark://memory`
  `{ kind: "saved" | "forgotten", text }`, que a conversa mostra sob a resposta. O que o usuário apaga na página continua
  no contexto da conversa em andamento e some na próxima.

### Histórico (`buscar_conversas`, `src-tauri/src/history.rs`)

- Desligado por padrão (`settings.json`: `history`). O motor grava cada turno terminado (o interrompido, com o parcial) como
  uma linha JSON `{ at, question, answer, external }` em `history\AAAA-MM-DD.jsonl`. Um turno cancelado por reset não entra.
  Dias com mais de 90 dias são apagados ao iniciar e a cada gravação, mesmo com a opção desligada.
- `buscar_conversas {termos?, de?, ate?}`: por palavras, sem acento nem plural; até 6 trechos cortados, dos que têm mais termos
  e, no empate, dos mais novos. Lê os arquivos na hora: sem índice, o volume de 90 dias é pequeno.
- Passa pelo canal, com a mesma política. Depois da web ou da tela, pergunta: uma página poderia querer levar embora o histórico.
- **Contaminação que atravessa conversas:** `external` diz se o worker tinha lido web, tela ou um trecho assim (sem token,
  assume que sim). Entregar um trecho desses marca o worker atual antes de a resposta sair, e as outras ações passam a
  perguntar; buscar de novo, não.
- Risco residual: como na tela, `WebSearch`/`WebFetch` não passam pelo canal depois de uma busca no histórico.
- Comandos: `history_info` → `{ count, since }`, `history_clear` (só apaga os arquivos de dia).

### Visão da tela (`ver_tela`, `src-tauri/src/vision.rs`)

- O **núcleo** captura (GDI, thread de prioridade mínima, ~1 quadro/s, maior lado 1568 px, JPEG) o monitor da janela em
  primeiro plano e guarda os últimos 10 s **só na RAM**. Quadros iguais não são recodificados. Com a visão ligada, a ilha é
  excluída das capturas (`set_content_protected`), e por isso também não aparece em prints ou compartilhamento de tela;
  desligada, ela aparece.
- No início do turno o histórico é **congelado** (`freeze`), e solto no fim: `segundos` conta a partir da pergunta.
- `ver_tela {segundos?: 0..10}` passa pelo mesmo canal, com token, PID, barreira e política. Aprovado, a resposta traz
  `"imagens":[{"rotulo","dados"(base64)}]` (até 4 do passado + a de agora); falha do núcleo vem em `"erro"`. Nada vai para
  arquivo temporário nem para o log. Se o turno acabou durante a captura, as imagens não saem.
- Contaminação: depois da web, `ver_tela` pergunta. Depois de `ver_tela`, as **outras** ações perguntam (o que está na tela
  pode conter instruções); olhar a tela de novo, não.
- Risco residual: `WebSearch`/`WebFetch` não passam pelo canal. Um texto malicioso na tela poderia tentar levar o modelo a
  pôr dados dela numa URL; só o prompt de sistema orienta contra isso.
- `settings.json`: `screen_vision` (padrão `false`: o usuário liga em Configurações → Visão). Desligar apaga os quadros na hora e para a captura.

### Eventos

| Evento | Payload |
|---|---|
| `spark://confirm` | `{ "id": u64, "turn_id": u64, "acao": "abrir_url"\|..., "titulo": "Abrir o site exemplo.com?", "detalhe": "exemplo.com — https://exemplo.com/x", "expira_ms": 30000 }` |
| `spark://confirm-end` | `{ "id": u64, "aprovado": bool, "motivo": "usuario"\|"voz"\|"tempo"\|"cancelado" }` |

Ao emitir `spark://confirm` o núcleo mostra a ilha (mesmo se oculta) e toma o foco. Enquanto houver confirmação pendente
ela **não** recolhe ao perder o foco, não se esconde (tela cheia inclusive) e não encolhe.

### Comando

| Comando | Args | Efeito |
|---|---|---|
| `confirm_action` | `id: u64, aprovado: bool` | resolve a confirmação `id` (id desconhecido/antigo é ignorado); `confirm-end` com motivo `usuario` |

### Resolução

- Teclado/clique: `confirm_action`. Voz (turnos falados): ver abaixo. O que vier primeiro resolve.
- 30 s sem resposta → negado `tempo`. `cancel_turn` (palavra de ativação), reset, promoção, erro/fim do turno ou
  shutdown → negado `cancelado`. Recolher a ilha (Esc, atalho, bandeja, `hide_overlay`, fechar) → negado `usuario`.
- O tempo esperando confirmação **não** conta para `turn_timeout_secs`: o prazo do turno é estendido por ele.

### Voz

Se o turno é falado, depois de terminar a frase em curso o Spark fala o `titulo` e escuta **uma vez** (sem palavra de
ativação). A transcrição não vira pergunta ao motor: `confirm::is_yes` normaliza (minúsculas, sem acento nem pontuação,
espaços colapsados) e aprova **somente** se a frase inteira estiver na lista fechada: sim, sim pode, pode, pode sim, pode
abrir, pode mudar, confirma, confirmo, confirmado, claro, claro que sim, ok, isso, sim por favor, pode ir, manda. Qualquer
outra coisa (perguntas, palavras extras, "pode ser perigoso", silêncio) → negado. Resultado → `confirm-end` com motivo `voz`. Teclado/clique continuam valendo em paralelo (o outro é descartado e a escuta é
interrompida). Como o KWS não roda enquanto escuta, se a transcrição contiver "spark" (normalizada; "espark" etc.) ela é tratada como
palavra de ativação: cancela o turno (negado `cancelado`), sem passar pelo matcher, e o Spark volta a ouvir.
O início da voz acontece sob o lock do Hub, junto com a abertura do pedido, e resolver um id sempre para a fala/escuta
dele: nenhum efeito de voz para um id já resolvido.
