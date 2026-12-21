# Spark

**English summary.** Spark is an open-source, voice-controlled AI assistant for the Windows desktop. It runs on top of
the [Claude Code](https://claude.com/claude-code) CLI that you already have installed and logged in (your own account),
and adds a global hotkey (Ctrl+Space), a local wake word ("Spark"), fully offline speech recognition and text-to-speech,
and a few safe system actions (open an app/site/folder, change the volume), each one confirmed before it runs when needed.
Requirements: Windows 10/11 x64 and Claude Code installed and logged in; a microphone is optional. Download the installer
from the [Releases](https://github.com/marcusgeraldino/sparkagent/releases) page. The installer is **not yet code-signed**
(see [Code signing policy](#code-signing-policy)), so Windows SmartScreen will warn you: click *More info → Run anyway*.
Spark collects no telemetry ([PRIVACY.md](PRIVACY.md)). License: GPL-3.0-or-later. The rest of this document is in
Brazilian Portuguese.

---

Assistente de IA para o desktop, controlado por voz, que usa o **Claude Code** instalado na sua máquina como cérebro.
Código aberto, sem telemetria.

## Recursos

- **Overlay leve** que aparece com **Ctrl+Espaço** e mostra a resposta em texto, com um mascote animado (Nodal) que
  indica o estado: ouvindo, pensando, falando, aguardando confirmação.
- **Voz 100 % local:** palavra de ativação ("Spark"), transcrição (português) e fala. O áudio do microfone não sai do
  computador.
- **Ações no computador** pelo servidor MCP `spark-mcp`: abrir aplicativos conhecidos, sites e pastas, ver e ajustar o
  volume, encerrar a conversa por voz. Nada de executar comandos ou mexer em arquivos.
- **Confirmação de ações:** quando o Claude leu a web na conversa (conteúdo que pode conter instruções maliciosas),
  qualquer ação passa por uma confirmação, por clique, teclado ou voz. Detalhes em
  [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md).
- Respostas faladas frase a frase quando a pergunta foi feita por voz.

## Requisitos

- **Windows 10 ou 11 (x64).**
- **Claude Code instalado e logado** com a sua conta (rode `claude` uma vez no terminal e faça o login). O Spark usa o
  seu Claude Code, sujeito ao seu plano e aos termos da Anthropic; ele não embute nem pede credenciais. Funciona com a
  instalação nativa (`claude.exe`) e com a instalação via npm (`npm i -g @anthropic-ai/claude-code`, que exige o Node.js).
- Microfone (opcional): sem ele, o Spark funciona só por texto.
- Conexão com a internet (o Claude precisa dela; os modelos de voz são baixados uma vez).

## Instalação

1. Baixe o instalador `Spark_X.Y.Z_x64-setup.exe` na página de
   [Releases](https://github.com/marcusgeraldino/sparkagent/releases).
2. Execute-o. A instalação é **por usuário, não pede administrador**, e escolhe português ou inglês. Cria o atalho no
   menu Iniciar.
3. **Aviso do SmartScreen:** enquanto o instalador não for assinado digitalmente, o Windows mostra "O Windows protegeu o
   seu PC". Clique em **Mais informações → Executar assim mesmo**. Se preferir, confira o arquivo contra o código-fonte
   compilando você mesmo (veja abaixo).

Para desinstalar: Configurações do Windows → Aplicativos, ou o desinstalador na pasta de instalação. A desinstalação
**não apaga seus dados** (configuração e modelos); veja "Onde ficam os dados".

## Primeiro uso

Na primeira execução o Spark baixa os modelos de voz (cerca de 600 MB baixados, ~740 MB em disco): palavra de ativação,
detecção de voz, transcrição e voz sintética. Isso acontece uma vez, mostra o progresso, e o Spark já funciona por texto
enquanto isso. Se o download falhar, ele tenta de novo na próxima abertura.

## Como usar

| Ação | Como |
|---|---|
| Abrir/fechar o overlay | **Ctrl+Espaço** (toque rápido) |
| Falar | **Segure Ctrl+Espaço** e solte ao terminar, ou diga **"Spark"** e depois a pergunta, ou clique no microfone |
| Cancelar a escuta/fala | Diga "Spark" de novo, ou **Esc** |
| Confirmar uma ação | Botões do overlay / teclado, ou diga "sim", "pode", "confirma"… Qualquer outra resposta nega |
| Encerrar a conversa | Diga "tchau" ou "pode parar" |

O ícone na bandeja do sistema mantém o Spark rodando em segundo plano.

### Confirmação de ações

Abrir um app, site ou pasta e mudar o volume é seguro quando o pedido vem de você. Mas se o Claude leu uma página da web
na conversa, o texto dela poderia tentar induzir uma ação. Por isso, nessa situação **toda** ação pede confirmação
(30 s sem resposta = negado). Em `config.json`, `"confirmar_acoes": "sempre"` pede confirmação sempre; não há como
desligar a proteção.

## Onde ficam os dados

Tudo em `%APPDATA%\com.spark.assistant` (normalmente `C:\Users\<você>\AppData\Roaming\com.spark.assistant`):

- `config.json` (opcional): modelo (`"model": "haiku"`), caminho do Claude (`"claude_path"`), `confirmar_acoes`, etc.
- `settings.json`: dispositivos de áudio escolhidos (`{ "output_device": null, "input_device": null, "wake_display": true }`;
  `null` = acompanhar o padrão do Windows; `wake_display` = acordar o monitor quando você chama o Spark, útil quando o som sai
  pelo monitor e ele desliga sozinho). Normalmente mudado pela interface; apague o arquivo para voltar ao padrão.
- `models\`: modelos de voz (~740 MB). **Para liberar o espaço, apague essa pasta**; o Spark baixa de novo se precisar.

**Log**: `%LOCALAPPDATA%\com.spark.assistant\logs\spark.log` (até ~1 MB, com rotação). Mostra os dispositivos de áudio abertos
e trocados e os erros; não grava o conteúdo das conversas. Anexe-o ao relatar um problema de som.

O desinstalador remove o programa, mas mantém essa pasta. Apague-a à mão se quiser remover tudo. Veja também
[`PRIVACY.md`](PRIVACY.md).

## Compilar do código-fonte

Requisitos: [Rust](https://rustup.rs) estável (edição 2024), Node.js 22+, Windows com as ferramentas de build do
Visual Studio (C++) e WebView2.

```powershell
npm ci
npm run build:sidecar     # compila spark-mcp e o copia para src-tauri/binaries (necessário uma vez para cargo/tauri)
npm run tauri dev         # desenvolvimento
npm run tauri build       # instalador NSIS em target/release/bundle/nsis/
```

Testes e verificações (os mesmos da CI):

```powershell
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace    # testes #[ignore] precisam de modelos de voz e do claude: `-- --ignored`
npm run build
```

O build baixa bibliotecas estáticas pré-compiladas do sherpa-onnx (precisa de internet na primeira vez). Arquitetura:
[`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md).

## Code signing policy

> **Status: a assinatura de código ainda está em processo de aprovação.** Os instaladores publicados até agora
> **não são assinados**, e o Windows SmartScreen vai avisar sobre isso (veja "Instalação"). Quando formos aprovados,
> os instaladores das Releases passarão a ser assinados e este aviso será removido.

Free code signing provided by [SignPath.io](https://about.signpath.io), certificate by
[SignPath Foundation](https://signpath.org).

- **Committers and reviewers:** [marcusgeraldino](https://github.com/marcusgeraldino)
- **Approvers:** [marcusgeraldino](https://github.com/marcusgeraldino)

**Privacy policy:** este programa não coleta nem transmite dados pessoais nem telemetria. Veja [PRIVACY.md](PRIVACY.md).

## Licença

[GPL-3.0-or-later](LICENSE). Componentes de terceiros: [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md); licenças dos
modelos de voz: [`docs/LICENSES-MODELS.md`](docs/LICENSES-MODELS.md).
