# Spark — Interface "ilha" (cápsula dinâmica)

Substitui o overlay central de 680x420. O Spark vive numa cápsula encostada no topo central da tela, que cresce e encolhe
conforme o uso. Visual: tema claro, escuro ou o do Windows, com tipografia, cantos e controles no padrão do Windows 11,
acento azul e o mascote Nodal.

## Formas

| Forma | Quando | Conteúdo | Foco do teclado |
|---|---|---|---|
| `rest` | nada acontecendo | conforme `rest_mode` | nunca |
| `active` | ouvindo, transcrevendo, pensando, ferramenta, falando, baixando voz, erro | mascote + sinal visual do estado; sem transcrição | nunca |
| `peek` | mouse parado sobre a ilha (~250 ms) | última pergunta e resposta, botão parar | nunca |
| `panel` | clique, toque em Ctrl+Espaço, bandeja | menu lateral fixo (Conversa, Aparência, Áudio, Voz, Visão, Memória, Atalhos, Atualizações) e a página escolhida | sim |
| `confirm` | `spark://confirm` | cartão de confirmação; tem prioridade sobre todas as outras. Se o painel já estava aberto, aparece dentro dele; abrir o painel depois não move o cartão | sim |

- A transcrição da fala e a resposta **não** aparecem sozinhas: só em `peek` e `panel`. Exceções que sempre aparecem:
  confirmação de ação e mensagem curta de erro (uma linha em `active`, por ~6 s).
- **Silêncio em repouso:** só o erro de voz com `error_source: "output"` (perda da saída, como o monitor em descanso) não
  abre a cápsula, e só sem uso: fora da carga, sem conversa, voz ou turno em andamento, confirmação, painel aberto nem
  ação recente. Microfone (`"input"`) e erros sem origem (`null`) sempre aparecem.
- Fim da interação por voz: volta a `rest` após ~1,5 s. `panel` aberto pelo usuário só fecha por Esc, clique fora ou atalho.
- O painel tem tamanho fixo (720 x 430): trocar de página não mexe na ilha nem chama o núcleo. O que não cabe rola dentro
  da página. Em tela estreita o menu lateral mostra só os ícones.
- A ilha fica encostada na borda de cima, só com os cantos de baixo redondos. No modo `mascot`, que é arrastável, ela flutua.

## Aparência em repouso (`rest_mode`)

| Valor | Em repouso |
|---|---|
| `capsule` (padrão) | cápsula mínima e discreta no topo central |
| `line` | traço luminoso fino encostado na borda superior; vira cápsula com o mouse |
| `mascot` | só o mascote, semitransparente (`mascot_opacity`), opaco em uso; arrastável, com a posição lembrada |
| `hidden` | nada na tela; a ilha surge ao chamar o Spark e some ao terminar |

Em todos os modos, chamar o Spark (voz, atalho, bandeja) mostra a ilha.

## Contrato interface ⇄ núcleo

```ts
type RestMode = "capsule" | "line" | "mascot" | "hidden";
type Theme = "system" | "light" | "dark";
type Appearance = {
  theme: Theme;                   // padrão "system": segue o Windows (prefers-color-scheme no WebView2)
  rest_mode: RestMode;            // padrão "capsule"
  mascot_opacity: number;         // 0.2 a 1, padrão 0.45
  hide_in_fullscreen: boolean;    // padrão true: em repouso, some com app em tela cheia
};
type Layout = {                   // onde a ilha se prende dentro da janela, e o que o núcleo fez
  origin_x: "left" | "center" | "right";
  origin_y: "top" | "bottom";
  applied: boolean;               // o recorte pedido está em vigor
  max_width: number;              // área máxima atual, px lógicos, já descontada a área útil do monitor
  max_height: number;
};
```

| Comando | Args | Efeito |
|---|---|---|
| `get_appearance` | — | `Promise<Appearance>` |
| `set_appearance` | `appearance` | valida, grava em `settings.json`, aplica na hora e emite `spark://appearance` |
| `island_layout` | `{ shape, width, height, confirmId }` | px lógicos da área visível **e clicável**, já com a margem da sombra; `confirmId: number \| null` é o pedido a que um `confirm` se refere; devolve `Promise<Layout>` |
| `island_open` | — | o usuário abriu o painel: marca "em uso" e dá foco à janela |
| `island_drag` | — | arrasta o mascote (só no modo `mascot`, sem confirmação pendente); o núcleo grava a posição ao soltar |
| `hide_overlay` | — | recolhe para `rest` (nome mantido); nega confirmação pendente, como antes |

| Evento | Payload | Interface faz |
|---|---|---|
| `spark://overlay-shown` | `{ reason: "text" \| "voice" \| "confirm" }` | `text`: abre `panel` e foca o campo; `voice`: `active`; `confirm`: espera `spark://confirm` |
| `spark://island-rest` | `null` | recolhe para `rest` (perda de foco, atalho, bandeja, confirmação encerrada em segundo plano) |
| `spark://appearance` | `Appearance` | reaplica o modo |

`spark://voice` e `voice_status` levam `error_source: "input" | "output" | null`: com `state: "error"`, o dispositivo que
falhou (`"input"` = microfone, `"output"` = saída de áudio), definido pelo `spark-voice` onde o erro nasce, nunca pelo
texto de `detail`. É `null` nos outros estados e nos erros que não são de dispositivo (download, carga, síntese,
transcrição).

A interface só chama `island_layout` depois de registrar os ouvintes dos eventos do núcleo.

Ao **crescer**, a interface chama `island_layout` com o tamanho novo, espera e só então anima. Ao **encolher**, anima e só
então chama. Assim nada é cortado e fora da ilha os cliques passam para o app de trás.

- **Tamanho máximo:** 752 x 480 px lógicos, menor se a área útil não comportar (`max_width` / `max_height` da resposta).
  Um pedido maior é cortado sem erro; a interface dimensiona e rola o conteúdo dentro desse limite.
- **Pedido do cartão:** com `shape: "confirm"`, o núcleo só aplica se `confirmId` for o do pedido pendente (sem pedido
  pendente, como na linha do resultado, `confirmId: null`). Cada pedido novo precisa do seu `island_layout`, mesmo com o
  mesmo tamanho: até ele chegar, o recorte é a janela inteira.
- **Confirmação pendente:** só esse `confirm` muda o recorte (`rest`, `active`, `peek` e `panel` voltam com
  `applied: false`), e o núcleo nunca recorta menos que 472 x 226 (o menor cartão).
- **Fim da confirmação:** se a ilha não está em primeiro plano, o painel que estava aberto não volta: o núcleo emite
  `spark://island-rest` (depois do `spark://confirm-end`).
- **Pedido perdido:** o núcleo reenvia o `spark://confirm` pendente (mesmo `id`, `expira_ms` = prazo restante) quando a
  interface chama `engine_status`. Por isso ela só chama `engine_status` depois de registrar os ouvintes.
- **Origem ou área máxima novas:** depois de um arrasto do mascote, ou de uma mudança de monitor, escala ou área útil, se
  a origem ou a área máxima mudarem o núcleo emite `spark://appearance` e a interface chama `island_layout` de novo para
  recebê-las, mesmo sem mudar de tamanho.
  `island_drag` só responde ao soltar, ou antes, se uma confirmação abrir (o arrasto é encerrado ali).
- **Eventos idempotentes:** a interface pode receber o mesmo evento mais de uma vez. `spark://overlay-shown` repete quando
  o Spark é chamado antes de a interface carregar; `spark://island-rest` chega também quando `hide_overlay` devolve o foco.

## Regras do núcleo

- **"Em uso" não é "visível".** `island::is_engaged` = `panel` aberto ou confirmação na tela. Ele substitui `is_visible()` em
  `display.rs` (senão o monitor nunca dormiria) e `updater.rs` (senão "Instalar sem perguntar" nunca instalaria).
- Só `panel` e `confirm` tomam o foco. `rest`, `active` e `peek` aparecem sem ativar a janela nem tirar o foco do app
  atual; clicar ou arrastar neles também não ativa (`WS_EX_NOACTIVATE`). Para abrir o painel a partir deles, chame
  `island_open`. Entrar em qualquer um deles sem confirmação pendente devolve o foco, se a ilha o tem.
- Atalho (Ctrl+Espaço por padrão; muda na página Atalhos), toque: com voz ativa, cancela a voz; com painel aberto, recolhe; senão abre o painel. Segurar
  continua sendo falar. (Sem foco, o Esc não chega à ilha; o atalho e o botão parar fazem esse papel.)
- Perder o foco recolhe o painel para `rest`, exceto com confirmação pendente. Um aviso atrasado, que chega com a ilha já de volta
  à frente, é ignorado.
- Posição pela área útil do monitor principal; refeita quando a resolução, a escala ou os monitores mudam. Uma posição
  salva do mascote fora da tela volta para dentro.
- O mascote fica no monitor onde foi solto. Sem posição salva, começa no topo central da área útil, com origem
  `center`/`top`; fora do meio, a origem segue o quadrante e a ilha cresce na direção do centro da tela.
- As garantias da confirmação (`confirm.rs`: trava de 700 ms, pressão nova, prazo, negar ao recolher) não mudam.

## Tema

Dois conjuntos de cores em `styles.css`, trocados por `data-theme`. Escuro: fundo quase preto, borda branca a ~8 %, acento
`#269fff`/`#76deff`. Claro: fundo quase branco, borda escura a ~11 %, acento `#0067c0`. Nos dois, sombra curta, âmbar para
confirmação e vermelho para erro.
Segoe UI Variable. Cantos: cápsula totalmente redonda, painel 20 px, cartões 8 px, controles 4 px. Contraste mínimo AA.
Movimento de 180 a 320 ms com leve desaceleração; `prefers-reduced-motion` troca por esmaecimento. Em `rest` nada anima
continuamente (CPU perto de zero).

## Consumo de recursos

O Spark precisa ser quase imperceptível em computadores comuns. Referência: v0.1.5, medida na mesma máquina e do mesmo modo,
somando `spark.exe` e os processos do WebView2 dele. O motor (`claude`) é medido à parte, pois não muda com a interface.

- Em `rest`, em todos os modos: CPU e GPU sem aumento mensurável sobre a v0.1.5 com o overlay fechado; nenhum
  `requestAnimationFrame`, animação CSS infinita ou `setInterval` na interface.
- Memória em `rest`: até 10 % acima da v0.1.5. A superfície transparente não pode ser maior que o necessário.
- Núcleo: preferir avisos do Windows (ex.: `SetWinEventHook`) a verificações periódicas.
- `active`: animar só `transform` e `opacity`, no máximo 30 quadros/s no mascote e nas ondas; parar tudo ao voltar a `rest`.
- Sem `backdrop-filter`; sombras fixas, nunca animadas.
