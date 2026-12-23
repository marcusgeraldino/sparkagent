# Spark

**English summary.** Spark is an open-source, voice-controlled AI assistant for the Windows desktop. It uses one AI
engine of your choice: an installed, logged-in CLI ([Claude Code](https://claude.com/claude-code) with Haiku by default,
Codex, OpenCode, or Antigravity) or [OpenRouter](https://openrouter.ai/) with an API key stored in Windows Credential
Manager. It adds a global hotkey (Ctrl+Space), a local wake word ("Spark"), fully offline speech recognition and
text-to-speech, and a few safe system actions (open an app/site/folder, change the volume), each one confirmed before it
runs when needed. Requirements: Windows 10/11 x64 and one of those engines; a microphone is optional. Download the installer
from the [Releases](https://github.com/marcusgeraldino/sparkagent/releases) page. The installer is **not yet code-signed**
(see [Code signing policy](#code-signing-policy)), so Windows SmartScreen will warn you: click *More info → Run anyway*.
Spark collects no telemetry ([PRIVACY.md](PRIVACY.md)). License: GPL-3.0-or-later. The rest of this document is in
Brazilian Portuguese.

---

Assistente de IA para o desktop, controlado por voz. Usa o motor de IA que você escolher: **Claude Code** (padrão, com
Haiku), **Codex**, **OpenCode**, **Antigravity** ou **OpenRouter** com chave de API. Código aberto, sem telemetria.

## Recursos

- **Overlay leve** que aparece com **Ctrl+Espaço** e mostra a resposta em texto, com um mascote animado (Nodal) que
  indica o estado: ouvindo, pensando, falando, aguardando confirmação.
- **Voz 100 % local:** palavra de ativação ("Spark"), transcrição (português) e fala. O áudio do microfone não sai do
  computador.
- **Ações no computador** pelo servidor MCP `spark-mcp`: abrir aplicativos conhecidos, sites e pastas, ver e ajustar o
  volume, ver a tela, encerrar a conversa por voz. Nada de executar comandos ou mexer em arquivos.
- **Visão da tela** (desligada por padrão; ligue em Configurações → Visão)**:** pergunte "o que é este erro?" ou "o que acabou de aparecer?". Os últimos 10 s ficam só na memória e
  as imagens só são enviadas quando o Spark olha a tela para responder.
- **Memória entre conversas:** o Spark guarda sozinho fatos úteis sobre você (nome, preferências, projetos), ou quando
  você pede ("lembra que..."). Veja, apague ou desligue em Configurações → Memória.
- **Histórico das conversas** (desligado por padrão; ligue em Configurações → Memória)**:** pergunte "o que falamos ontem?"
  ou "qual era aquele filme?". O texto fica no seu computador por 90 dias. A busca é por palavras.
- **Cinco motores de IA** em Configurações → Motor: um CLI instalado e logado (Claude Code com Haiku por padrão, Codex,
  OpenCode ou Antigravity) ou uma chave de API do OpenRouter.
- **Confirmação de ações:** quando o motor leu a web ou a tela na conversa (conteúdo que pode conter instruções maliciosas),
  qualquer ação passa por uma confirmação, por clique, teclado ou voz. Detalhes em
  [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md).
- **Três vozes** em português (Faber, Cadu e Jeff), em Configurações → Voz. Cada voz nova é um download de
  ~67 MB, feito uma vez ([licenças](docs/LICENSES-MODELS.md)).
- Respostas faladas frase a frase quando a pergunta foi feita por voz.

## Requisitos

- **Windows 10 ou 11 (x64).**
- **Um motor de IA** (o padrão é o Claude Code com Haiku; troque em **Configurações → Motor**):
  - **Claude Code** instalado e logado (rode `claude` uma vez no terminal; aceita `claude.exe` nativo e `@anthropic-ai/claude-code` via npm, que exige o Node.js);
  - **Codex** instalado e logado (`codex login`);
  - **OpenCode** 1.x, ou 2.6.7 em diante, instalado e autenticado (`opencode auth login`);
  - **Antigravity** instalado e logado (`agy login`); ou
  - **OpenRouter**, com uma chave de API salva em **Configurações → Motor** (guardada no Gerenciador de Credenciais do Windows).
  O Spark usa a sua conta ou chave, sujeita ao plano, aos custos e aos termos do provedor escolhido; ele não embute credenciais.
- Microfone (opcional): sem ele, o Spark funciona só por texto.
- Conexão com a internet (o motor precisa dela; os modelos de voz são baixados uma vez).

## Instalação

1. Baixe o instalador `Spark_X.Y.Z_x64-setup.exe` na página de
   [Releases](https://github.com/marcusgeraldino/sparkagent/releases).
2. Execute-o. A instalação é **por usuário, não pede administrador**, e escolhe português ou inglês. Cria o atalho no
   menu Iniciar.
3. **Aviso do SmartScreen:** enquanto o instalador não for assinado digitalmente, o Windows mostra "O Windows protegeu o
   seu PC". Clique em **Mais informações → Executar assim mesmo**. Se preferir, confira o arquivo contra o código-fonte
   compilando você mesmo (veja abaixo).

## Atualizações

O Spark se atualiza sozinho. Ao iniciar (alguns segundos depois de abrir) e a cada 24 h enquanto estiver aberto, ele
consulta `https://github.com/marcusgeraldino/sparkagent/releases/latest/download/latest.json`. Se houver versão nova:

- aparece uma faixa discreta no overlay, "Spark vX.Y.Z disponível", com **Atualizar agora** e **Depois**, e um item
  "Atualizar para vX.Y.Z" no menu da bandeja. **Depois** silencia aquela versão até o próximo início do Spark ou a
  próxima checagem de 24 h;
- **Atualizar agora** baixa em segundo plano (com progresso), confere a assinatura do pacote, instala (modo passivo,
  sem administrador) e reabre o Spark. **Nunca reinicia no meio de uma conversa**: se houver pergunta em andamento,
  voz ouvindo/falando ou uma confirmação pendente, ele espera terminar.

Em **Configurações → Atualizações** (engrenagem do overlay): *Verificar atualizações automaticamente* (padrão
ligado), *Instalar sem perguntar* (padrão desligado; instala sozinho só com o Spark ocioso e o overlay fechado), o botão
**Verificar agora** e a versão instalada. Com a verificação desligada o Spark não consulta nada. Falhas de rede ou de
assinatura só vão para o log; nunca travam o app. Detalhes de privacidade em [`PRIVACY.md`](PRIVACY.md).

> **Quem está na v0.1.0 ou v0.1.1 precisa instalar a próxima versão manualmente** (baixando o instalador da página de
> Releases): essas versões não têm o atualizador. A partir dela, as seguintes chegam automaticamente.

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
| Lembrar ou esquecer algo | Diga "lembra que eu..." ou "esquece que eu..."; a lista fica em *Memória*, no menu do painel |
| Trocar de motor ou modelo | *Motor*, no menu do painel (Configurações → Motor); começa uma conversa nova |
| Trocar o atalho | *Atalhos*, no menu do painel: clique no atalho e aperte a nova combinação |
| Encerrar a conversa | Diga "tchau" ou "pode parar" |

O ícone na bandeja do sistema mantém o Spark rodando em segundo plano.

### Confirmação de ações

Abrir um app, site ou pasta e mudar o volume é seguro quando o pedido vem de você. Mas se o motor leu uma página da web
na conversa, o texto dela poderia tentar induzir uma ação. Por isso, nessa situação **toda** ação pede confirmação
(30 s sem resposta = negado). Em `config.json`, `"confirmar_acoes": "sempre"` pede confirmação sempre; não há como
desligar a proteção.

## Onde ficam os dados

Tudo em `%APPDATA%\com.spark.assistant` (normalmente `C:\Users\<você>\AppData\Roaming\com.spark.assistant`):

- `config.json` (opcional): modelo padrão do Claude (`"model": "haiku"`, usado quando não há modelo escolhido para ele em `settings.json`), caminho do Claude (`"claude_path"`), `confirmar_acoes`, etc.
- `settings.json`: motor de IA, dispositivos de áudio, atalho e atualizações (`{ "engine": { "provider": "claude", "models": {} }, "output_device": null, "input_device": null, "voice": null, "hotkey": null, "wake_display": true, "screen_vision": false, "memory": true, "history": false, "auto_update_check": true, "auto_update_install": false }`;
  em `engine`, `provider` é `"claude"`, `"codex"`, `"opencode"`, `"antigravity"` ou `"openrouter"`, e `models` guarda o modelo escolhido por motor, como `{ "claude": "sonnet" }`, ou `""`/ausente para o padrão do motor;
  `null` = o padrão (nos dispositivos, o do Windows; no atalho, Ctrl+Espaço); `wake_display` = acordar o monitor quando você chama o Spark, útil quando o som sai
  pelo monitor e ele desliga sozinho; `auto_update_check`/`auto_update_install` = as duas opções de *Atualizações*). Normalmente mudado pela interface; apague o arquivo para voltar ao padrão.
- `memory.json`: os fatos que o Spark guardou sobre você. Mudado pela conversa e pela página *Memória*.
- `history\`: o histórico das conversas, um arquivo por dia, só se você ligar.
- `models\`: modelos de voz (~740 MB, mais ~80 MB por voz extra, em `tts-pt-*`). **Para liberar o espaço, apague essa pasta**; o Spark baixa de novo se precisar.

**Chave do OpenRouter** (quando configurada em Configurações → Motor): fica no **Gerenciador de Credenciais do Windows**
(credencial genérica `Spark/openrouter`), nunca em `settings.json`, `config.json` ou no log.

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
npm run build:local       # instalador NSIS em target/release/bundle/nsis/, SEM a chave do atualizador
```

O `tauri.conf.json` liga `bundle.createUpdaterArtifacts`, e então `npm run tauri build` exige a chave privada do
atualizador (`TAURI_SIGNING_PRIVATE_KEY` e `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`, só existentes nos secrets da CI) para
assinar o pacote e falha sem ela. Para compilar o instalador localmente sem a chave, use `npm run build:local`
(equivale a `tauri build --bundles nsis --config src-tauri/tauri.local.conf.json`, que desliga os artefatos do
atualizador). Esse instalador funciona normalmente; só não gera `.sig`/`latest.json`. Para testar o atualizador com um
par de chaves de teste temporário: `npm run test:updater`.

Testes e verificações (os mesmos da CI):

```powershell
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace    # testes #[ignore] precisam de modelos de voz e do claude: `-- --ignored`
npm run build
```

O build baixa bibliotecas estáticas pré-compiladas do sherpa-onnx e do piper-phonemize (precisa de internet na primeira vez). Arquitetura:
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
