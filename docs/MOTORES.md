# Spark — Motores de IA

O usuário escolhe em *Configurações → Motor* quem responde: um CLI instalado (Claude Code, Codex, OpenCode, Antigravity)
ou uma API (OpenRouter). O padrão continua sendo o Claude Code com Haiku. O contrato dos drivers está no topo de
`crates/spark-engine/src/lib.rs`; aqui fica o contrato núcleo ⇄ interface e as decisões de segurança.

## Comandos

```ts
type ProviderId = "claude" | "codex" | "opencode" | "antigravity" | "openrouter";
type EngineProvider = {
  id: ProviderId;
  name: string;              // "Claude Code", "Codex", ...
  kind: "cli" | "api";
  available: boolean;        // CLI encontrado, ou API com chave guardada
  detail: string | null;     // por que não está disponível (texto pronto para mostrar)
  model: string;             // modelo escolhido para este motor; "" = o padrão do motor
};
type EngineOptions = { current: ProviderId; providers: EngineProvider[] };  // sempre os cinco, nesta ordem
type ModelInfo = { id: string; name: string; detail: string | null };
```

| Comando | Args | Efeito |
|---|---|---|
| `engine_options` | — | `Promise<EngineOptions>`; rápido, sem abrir processo nem rede |
| `engine_models` | `provider` | `Promise<ModelInfo[]>`; pode levar segundos (abre o CLI ou usa a rede) |
| `set_engine` | `provider`, `model: string` (`""` = padrão) | valida, grava e troca na hora; começa uma conversa nova. Recusa durante uma resposta. Devolve `EngineOptions` |
| `set_api_key` | `provider`, `key: string \| null` | confere a chave no provedor e guarda no Gerenciador de Credenciais do Windows; `null` apaga. Devolve `EngineOptions` |

Todos rejeitam com texto legível em português. A chave nunca volta para a interface, nem vai para arquivo ou log.
Apagar a chave do motor em uso deixa o motor `unavailable`.

`EngineStatus` ganha `provider: ProviderId` e `provider_name: string`; `model` vazio = padrão do motor.
Ao trocar de motor sai um `spark://status` com o estado novo.

`settings.json`: `"engine": { "provider": "claude", "models": { "codex": "gpt-6-luna" } }`. Valor inválido vira o padrão sem
descartar o resto. `config.json` (`model`, `claude_path`) segue valendo para o Claude quando não há modelo escolhido.

## Segurança (vale para todos os motores)

- Só as ferramentas do `spark-mcp` e a pesquisa na web. Shell, arquivos, subagentes e MCPs do usuário: desligados ou negados.
- As ações continuam passando pelo canal de confirmação, com token por worker, PID e barreira.
- Ferramenta desconhecida conta como leitura da web: dali em diante as ações perguntam.
- Pasta de trabalho vazia (`%TEMP%\spark-motor`).
