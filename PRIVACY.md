# Política de privacidade

**English summary.** Spark does not collect, store remotely or send any telemetry, analytics or crash reports, and it has
no accounts or servers of its own. Data leaves your computer only because of something you do: (1) your questions
(typed text, or the local transcription of what you said) are sent to the AI engine you selected in Settings → Engine: a
local CLI you installed and logged into (Claude Code by default, Codex, OpenCode, or Antigravity) or the OpenRouter HTTPS
API using an API key stored only in Windows Credential Manager (never in files or logs), under that provider's pricing,
terms and privacy policy; (2) web searches/page fetches that the selected engine performs to answer you (in OpenCode, web
search goes through Exa); (3) the one-time download of the voice models from GitHub; (4) a periodic check for new versions
on GitHub (can be turned off in Settings → Updates); (5) screenshots, sent to the selected engine the same way as your
questions, only when Spark looks at the screen to answer you. To allow "what just appeared?", the last 10 seconds of the
screen are kept in memory only, never on disk (off by default; enabled in Settings → Vision). Microphone audio is
processed locally (wake word, speech recognition and speech synthesis are offline) and is never recorded to disk or sent
anywhere. Spark keeps short facts about you (name, preferences, projects) in a file on your computer and sends them to
the selected engine at the start of each conversation; you can view, delete or turn this off in Settings → Memory.
Conversation history is off by default; if you turn it on, the text of questions and answers is kept unencrypted on your
computer for 90 days, and excerpts are sent to the selected engine only when Spark searches it to answer you. OpenCode
(`~/.local/share/opencode`) and Antigravity (`%TEMP%\spark-agy`, deleted when the session ends) may also keep their own
local session files on your computer.

---

Última atualização: 22/12/2026. Aplica-se ao Spark (https://github.com/marcusgeraldino/sparkagent).

## O que o Spark NÃO faz

- Não coleta telemetria, estatísticas de uso, relatórios de falha ou identificadores.
- Não tem conta, servidor ou backend próprio. Não vende nem compartilha dados.
- Não grava nem envia o áudio do microfone.

## O que sai do seu computador, e por quê

Os dados só saem por uma ação sua, e sempre por um destes caminhos:

1. **Suas perguntas, para o provedor do motor escolhido.** O texto digitado, ou a transcrição do que você falou, vai para
   o motor selecionado em Configurações → Motor:
   - **Claude Code** (`claude`, padrão): processo local logado com a sua conta, que envia à Anthropic;
   - **Codex** (`codex`): processo local logado com a sua conta, que envia à OpenAI (provedores alternativos configurados no seu Codex são ignorados);
   - **OpenCode** (`opencode`): processo local que envia ao provedor do modelo escolhido no seu OpenCode (OpenCode, Anthropic, OpenAI, Google, OpenRouter, GitHub Copilot etc.);
   - **Antigravity** (`agy`): processo local logado com a sua conta, que envia ao Google;
   - **OpenRouter**: o próprio Spark envia a requisição HTTPS diretamente para `https://openrouter.ai/api/v1` (sem redirecionamentos nem cabeçalhos de atribuição), que a encaminha ao provedor do modelo escolhido (e também consulta `/key` ao validar a chave e `/models` ao listar modelos).
   Nos quatro CLIs, o Spark não vê nem guarda as credenciais da sua conta. No OpenRouter, a chave de API fica **somente no Gerenciador de Credenciais do Windows** (`Spark/openrouter`) e nunca vai para `settings.json`, `config.json`, linha de comando ou log. Custos, cotas, retenção e tratamento dos dados seguem o plano, os termos e a política de privacidade do provedor escolhido (e, no OpenRouter ou no OpenCode, também do provedor que atende o modelo).
2. **Pesquisas na web feitas pelo motor.** Para responder, o motor em uso pode pesquisar e ler páginas (`WebSearch`/`WebFetch`
   no Claude Code; `web_search` no Codex; `websearch`/`webfetch` no OpenCode, em que a pesquisa `websearch` passa pelo
   serviço da **Exa**; `search_web`/`read_url_content` no Antigravity; `openrouter:web_search`, executada nos servidores
   do OpenRouter). Isso envia termos de busca ao serviço de pesquisa do motor e requisições a sites de terceiros.
3. **Download dos modelos de voz, na primeira execução e ao escolher uma voz nova.** O Spark baixa arquivos públicos do GitHub, de
   `https://github.com/k2-fsa/sherpa-onnx/releases/download/...` (palavra de ativação, detecção de voz, transcrição e
   voz sintética). O GitHub vê o seu endereço IP, como em qualquer download. Nada é enviado além da requisição. Os
   arquivos têm tamanho e formato verificados antes de serem usados. Não usamos o Hugging Face.

4. **Verificação de atualizações.** Ao iniciar e a cada 24 h, o Spark consulta
   `https://github.com/marcusgeraldino/sparkagent/releases/latest/download/latest.json` para saber se há versão nova
   e, se você mandar atualizar (ou ligar "Instalar sem perguntar"), baixa o instalador da Release. O GitHub vê o seu
   endereço IP e o User-Agent do atualizador (`tauri-plugin-updater/<versão>`), como em qualquer download; nenhum
   identificador, versão instalada, dado da conta ou de uso é enviado. O pacote baixado só é instalado se a assinatura
   confere com a chave pública embutida no Spark. **Dá para desligar**: Configurações → Atualizações → "Verificar
   atualizações automaticamente" (então o Spark não faz essa consulta; o botão "Verificar agora" a faz só quando você
   clica).

5. **Imagens da tela, para o motor escolhido, quando o Spark olha a tela (desligado por padrão).** Nada da tela é capturado
   até você ligar Configurações → Visão → "Deixar o Spark ver a tela". Com isso ligado, se a sua pergunta depende do que está na tela, o
   motor pode chamar a ferramenta `ver_tela`; aí até 5 imagens do monitor em uso seguem pelo mesmo caminho das perguntas
   (item 1; no OpenRouter elas não são reenviadas nos turnos seguintes da conversa). Elas mostram **tudo o que estiver visível**, inclusive conversas e senhas à mostra. O Spark indica quando está
   vendo a tela e pede confirmação se a conversa já leu a web (ou sempre, com `"confirmar_acoes": "sempre"`).
   Para responder sobre o que acabou de passar, os últimos 10 segundos da tela ficam **só na memória** (os que
   antecederam a pergunta, até o fim da resposta), nunca em disco. Ao desligar a opção, a captura para e os
   quadros são apagados na hora.

6. **O que o Spark lembra de você, para o motor escolhido (ligado por padrão).** Os fatos guardados na memória seguem junto com
   a primeira pergunta de cada conversa, pelo mesmo caminho das perguntas (item 1). Veja "Memória", abaixo.

7. **Trechos de conversas antigas, para o motor escolhido, quando o Spark procura no histórico (desligado por padrão).** Veja
   "Histórico das conversas", abaixo.

Nenhum outro acesso à rede é feito pelo Spark.

## Memória

Quando você pede, ou conta algo que parece útil em outras conversas (nome, preferências, projetos, rotina), o Spark guarda
uma frase curta em `memory.json`, na pasta de dados do seu computador, sem criptografia. A conversa mostra o que foi
guardado. O motor é orientado a não guardar senhas, documentos, dados bancários ou de saúde, mas isso não é uma
garantia: confira a lista. Se a conversa leu a web ou a tela, guardar ou apagar pede a sua confirmação.

Em Configurações → Memória você vê tudo, apaga item por item ou de uma vez, e desliga. Desligada, nada é guardado nem
enviado, e a lista fica no computador até você apagá-la. O que já foi enviado numa conversa segue a política do provedor
do motor usado nela.

## Histórico das conversas

Desligado por padrão. Se você ligar em Configurações → Memória, o Spark guarda o **texto** de cada pergunta e resposta, com
data e hora, na pasta `history\`, sem criptografia: quem tiver acesso à sua conta do Windows pode ler. Áudio e imagens da
tela não são guardados, mas a resposta pode descrever o que estava na tela. Cada dia é apagado depois de 90 dias (na
próxima vez em que o Spark abrir ou gravar).

Quando você pergunta sobre algo já conversado, o motor pode procurar no histórico, e até 6 trechos seguem pelo mesmo
caminho das perguntas (item 1). Se a conversa leu a web ou a tela, a busca pede a sua confirmação. Desligar para de guardar e de procurar, mas não
apaga: use "Apagar histórico".

## Log local

O Spark grava um log pequeno em `%LOCALAPPDATA%\com.spark.assistant\logs\spark.log` (até ~1 MB, com rotação) com
eventos técnicos: dispositivos de áudio abertos ou trocados e erros. **Não** registra o conteúdo das conversas, chaves
de API nem o áudio. Ele fica só no seu computador; apague-o quando quiser.

## Áudio do microfone

A palavra de ativação ("Spark"), a transcrição e a voz sintética rodam **localmente**, com modelos offline. O áudio fica
só na memória, enquanto é processado, e é descartado em seguida: não é gravado em disco nem enviado. Só o **texto** da
transcrição segue para o motor escolhido (caminho 1).

## Dados locais

Em `%APPDATA%\com.spark.assistant` (`C:\Users\<você>\AppData\Roaming\com.spark.assistant`):

- `config.json`: preferências avançadas do motor/Claude (opcional);
- `settings.json`: motor e modelos escolhidos (sem chaves), dispositivos de áudio, voz, atalho, aparência e opções;
- `memory.json`: os fatos que o Spark guardou sobre você;
- `models\`: os modelos de voz baixados;
- `history\`: o histórico das conversas, se você ligar.

No **Gerenciador de Credenciais do Windows**: a chave do OpenRouter (credencial genérica `Spark/openrouter`), quando
configurada; apague-a em Configurações → Motor ("Apagar chave") ou pelo próprio Windows.

Com o histórico do Spark desligado, o Spark não grava a transcrição das conversas: o Claude Code roda com
`--no-session-persistence`, o Codex roda com sessão efêmera (`ephemeral: true`) e bloqueio de `--log-dir`, e o
OpenRouter mantém até 20 turnos só na memória RAM. **Exceções dos próprios CLIs:** o **OpenCode** pode manter o próprio
histórico de sessões na pasta de dados dele (`~/.local/share/opencode`), que o Spark não altera nem apaga; e o
**Antigravity** grava os arquivos da sessão numa pasta temporária isolada em `%TEMP%\spark-agy`, apagada pelo Spark
quando a sessão encerra (com limpeza das pastas que sobrarem de uma queda), podendo restar em disco enquanto a conversa está
aberta ou após uma queda.

Arquivos e pastas temporários do motor (`%TEMP%\spark-motor` como pasta de trabalho vazia, `%TEMP%\spark-mcp-*.json` com
o token aleatório de uso único do `spark-mcp`, `%TEMP%\spark-codex-sem-log-*`, `%TEMP%\spark-opencode\*` e
`%TEMP%\spark-agy\*`) ficam na pasta temporária do usuário; os de sessão são apagados ao descartar o worker. Os motores
rodam com shell e escrita de arquivos desligados ou negados (no Antigravity, o bloqueio de leitura de arquivos fora dos
schemas do `spark-mcp` depende do próprio CLI). A desinstalação não remove a pasta de dados nem a credencial do Windows;
apague-as manualmente se quiser.

## Contato

Dúvidas e pedidos: abra uma issue em https://github.com/marcusgeraldino/sparkagent/issues.
