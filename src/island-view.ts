// Controlador da ilha: um único elemento que muda de forma (rest, active, peek, panel, confirm).
// Largura, altura e raio animam por CSS; o conteúdo troca com esmaecimento curto. A ordem das chamadas
// ao núcleo segue o contrato (crescer: chama, espera, anima; encolher: anima, chama) e, em trocas
// rápidas, vale sempre a última forma pedida.
import { invoke } from "@tauri-apps/api/core";
import {
  type Appearance,
  DEFAULT_APPEARANCE,
  ERROR_MS,
  type Geometry,
  LINGER_MS,
  type Layout,
  MAX_H,
  PEEK_DELAY_MS,
  PEEK_LEAVE_MS,
  type RestMode,
  type Shape,
  type Signal,
  type Size,
  exceedsDrag,
  fitArea,
  geometry,
  planLayout,
  resolveShape,
  windowSize,
} from "./island.js";

const SIZE_MS = 300; // igual a --t-size no CSS
const PRESENT_MS = 500; // teto para a entrada do cartão (atraso + esmaecimento do CSS)
const FADE_MS = 160; // tempo até esconder a camada que saiu

function byId<T extends HTMLElement>(id: string): T {
  const node = document.getElementById(id);
  if (node === null) throw new Error(`Elemento #${id} não encontrado`);
  return node as T;
}

const rootEl = document.documentElement;
const zoneEl = byId<HTMLElement>("zone");
const islandEl = byId<HTMLElement>("island");
const liveEl = byId<HTMLElement>("live");
const waveBars = Array.from(byId<HTMLElement>("wave").children) as HTMLElement[];
const signalEl = byId<HTMLElement>("signal");
const sigFill = byId<HTMLElement>("sig-fill");
const sigPct = byId<HTMLElement>("sig-pct");
const sigError = byId<HTMLElement>("sig-error");
const peekStatus = byId<HTMLElement>("peek-status");
const peekQ = byId<HTMLElement>("peek-q");
const peekA = byId<HTMLElement>("peek-a");
const peekError = byId<HTMLElement>("peek-error");
const peekHint = byId<HTMLElement>("peek-hint");
const peekStop = byId<HTMLButtonElement>("peek-stop");
const promptEl = byId<HTMLInputElement>("prompt");

const layers: Record<Shape, HTMLElement> = {
  rest: islandEl.querySelector<HTMLElement>('[data-layer="rest"]') as HTMLElement,
  active: islandEl.querySelector<HTMLElement>('[data-layer="active"]') as HTMLElement,
  peek: islandEl.querySelector<HTMLElement>('[data-layer="peek"]') as HTMLElement,
  panel: islandEl.querySelector<HTMLElement>('[data-layer="panel"]') as HTMLElement,
  confirm: islandEl.querySelector<HTMLElement>('[data-layer="confirm"]') as HTMLElement,
};
const SHAPES = Object.keys(layers) as Shape[];

const reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)");

export interface IslandHooks {
  // O usuário clicou na ilha fora do painel: a ilha chama island_open e abre o painel.
  onOpenedByUser?: () => void;
  onStop?: () => void;
  // Clique fora do painel aberto.
  onClickOutside?: () => void;
  onShape?: (shape: Shape) => void;
  // O cartão deste pedido está de fato legível na tela: a trava de segurança conta a partir daqui.
  onConfirmShown?: (id: number) => void;
  // O recorte deste cartão deixou de valer sem outro no lugar: a trava volta, até nova apresentação.
  onConfirmHidden?: (id: number) => void;
}

let hooks: IslandHooks = {};

// ---- estado ----
let restMode: RestMode = DEFAULT_APPEARANCE.rest_mode;
let panelOpen = false;
let confirmOn = false;
let confirmId: number | null = null; // pedido pendente no cartão (null na linha de resultado)
// Decidido quando o cartão surge e mantido até o fim: abrir o painel no meio não pode mover os botões de
// um cartão que a pessoa já está lendo.
let confirmInPanel = false;
let requestNo = 0; // número do último island_layout pedido
let savedFocus: HTMLElement | null = null; // foco do painel antes do cartão
let restoreFocus = false;
let hoverOn = false;
let pointerInside = false;
let rawSignal: Signal | null = null;
let errorKey: string | null = null;
let errorUntil = 0;
let lingerUntil = 0;
let lastEffective: Signal | null = null;
let focusPending = false;
let focusSelect = false; // só uma abertura nova seleciona o rascunho
let forceLayout = false; // aparência nova ou chamada do núcleo: avisa de novo mesmo sem mudar de tamanho
let started = false; // nada vai ao núcleo antes de a interface estar ouvindo os eventos dele
let sentShape: Shape | null = null; // forma do último island_layout: o núcleo decide "em uso" por ela
let coreArea: Size | null = null; // área máxima informada pelo núcleo
let recomputeQueued = false;

let shape: Shape = "rest"; // forma já aplicada ao DOM
let targetKey = "";
let seq = 0;
// Um recorte, ou a janela que um cartão ocupa: o pedido (null fora do cartão pendente) e a medida.
type Cut = Size & { id: number | null };
let lastWindow: Size | null = null; // último tamanho pedido
let clipped: Cut | null = null; // o que está recortado: o último recorte que o núcleo aplicou
let docked = false; // o cartão está dentro do painel aberto, que continua visível atrás
let drawn: Cut | null = null; // o cartão pendente que applyVisual pôs na tela (null fora dele)
let layoutChain: Promise<unknown> = Promise.resolve();

let peekTimer: number | undefined;
let leaveTimer: number | undefined;
let lingerTimer: number | undefined;
let errorTimer: number | undefined;
let refreshTimer: number | undefined;
const hideTimers = new Map<Shape, number>();

// ---- sinal efetivo (erro expira; fim da interação tem uma folga) ----

function effectiveSignal(): Signal | null {
  if (rawSignal === "error" && Date.now() >= errorUntil) return null;
  return rawSignal;
}

function schedule(timer: "linger" | "error", at: number): void {
  const delay = Math.max(0, at - Date.now()) + 20;
  if (timer === "linger") {
    clearTimeout(lingerTimer);
    lingerTimer = window.setTimeout(recompute, delay);
  } else {
    clearTimeout(errorTimer);
    errorTimer = window.setTimeout(recompute, delay);
  }
}

export function setSignal(signal: Signal | null, key = ""): void {
  if (signal === "error") {
    if (errorKey !== key) {
      errorKey = key;
      errorUntil = Date.now() + ERROR_MS;
      schedule("error", errorUntil);
    }
  } else {
    // Outra atividade no meio não renova o mesmo erro; só a volta ao normal.
    if (signal === null) errorKey = null;
  }
  rawSignal = signal;
  recompute();
}

// Chamar o Spark por voz mostra a ilha mesmo antes de o primeiro sinal chegar.
export function pulse(): void {
  lingerUntil = Date.now() + LINGER_MS;
  schedule("linger", lingerUntil);
  recompute();
}

// `id` é o pedido pendente; na linha de resultado vem null. Cada id novo exige uma medida própria,
// mesmo com forma e tamanho iguais.
export function setConfirm(on: boolean, id: number | null = null): void {
  if (confirmOn === on && confirmId === id) return;
  if (on && !confirmOn) {
    const active = document.activeElement;
    savedFocus = active instanceof HTMLElement && layers.panel.contains(active) ? active : null;
    hoverOn = false;
    confirmInPanel = panelOpen;
  }
  if (id !== confirmId) {
    resetCardTries();
    forceLayout = true;
    targetKey = "";
  }
  const ended = confirmOn && !on;
  confirmOn = on;
  confirmId = id;
  if (ended) {
    // Em segundo plano o painel não volta: o núcleo manda spark://island-rest logo após o confirm-end.
    restoreFocus = panelOpen;
  }
  recompute();
}

export function isPanelOpen(): boolean {
  return panelOpen;
}

export function setPanelOpen(on: boolean, focus = false): void {
  if (panelOpen === on && !focus) return;
  const opening = on && !panelOpen;
  panelOpen = on;
  if (on) {
    hoverOn = false;
    clearTimeout(peekTimer);
    clearTimeout(leaveTimer);
    if (focus) {
      // Evento repetido com o painel já aberto e em uso: não mexe no foco nem no rascunho.
      if (opening || !layers.panel.contains(document.activeElement)) focusPending = true;
      focusSelect = opening;
      forceLayout = true;
      targetKey = "";
    }
  } else {
    focusPending = false;
  }
  recompute();
}

// Recolher tudo para rest (evento spark://island-rest, Esc, atalho).
export function collapse(): void {
  panelOpen = false;
  hoverOn = false;
  lingerUntil = 0;
  focusPending = false;
  restoreFocus = false;
  clearTimeout(peekTimer);
  clearTimeout(leaveTimer);
  recompute();
}

export function setRestMode(a: Appearance): void {
  restMode = a.rest_mode;
  rootEl.style.setProperty("--mascot-opacity", String(a.mascot_opacity));
  resetCardTries(); // origem ou área novas: o cartão ganha outras tentativas
  forceLayout = true;
  targetKey = "";
  recompute();
}

export function currentShape(): Shape {
  return shape;
}

export function setHover(on: boolean): void {
  if (hoverOn === on) return;
  hoverOn = on;
  recompute();
}

// O conteúdo mudou de altura (resposta crescendo no peek, cartão): refaz a medida.
export function refreshSize(): void {
  if (refreshTimer !== undefined) return; // no máximo uma vez a cada 40 ms, mesmo com texto chegando sem pausa
  refreshTimer = window.setTimeout(() => {
    refreshTimer = undefined;
    recompute();
  }, 40);
}

// ---- conteúdo de active e peek ----

export interface IslandContent {
  kind: string;
  label: string;
  question: string;
  answer: string;
  canStop: boolean;
  downloadPct: number | null; // null = indeterminado
  errorText: string; // peek
  noticeText: string; // aviso curto da cápsula
}

let lastLabel = "";

export function setContent(c: IslandContent): void {
  // O motivo do erro vai no quadro; o cabeçalho não o repete.
  peekStatus.textContent = c.label === c.errorText ? "indisponível" : c.label;
  peekError.textContent = c.errorText;
  peekError.hidden = c.errorText === "";
  const hasTurn = c.question !== "";
  peekQ.textContent = c.question;
  peekQ.hidden = !hasTurn;
  peekA.textContent = c.answer;
  peekA.hidden = c.answer === "";
  peekHint.hidden = hasTurn || c.errorText !== "";
  peekStop.hidden = !c.canStop;
  sigError.textContent = c.noticeText;
  if (c.downloadPct === null) {
    sigPct.textContent = "";
    sigFill.style.transform = "scaleX(0.35)";
  } else {
    sigPct.textContent = `${c.downloadPct}%`;
    sigFill.style.transform = `scaleX(${(c.downloadPct / 100).toFixed(3)})`;
  }
  if (c.label !== lastLabel) {
    lastLabel = c.label;
    // Em panel e confirm o próprio conteúdo já é anunciado.
    liveEl.textContent = shape === "panel" || shape === "confirm" ? "" : c.label;
  }
}

// Nível real da voz: as 7 barras mostram os últimos níveis, da direita para a esquerda.
const levels: number[] = new Array<number>(waveBars.length).fill(0);
let levelsDirty = false;
export function pushLevel(level: number): void {
  levels.shift();
  levels.push(level);
  levelsDirty = true;
  if (reducedMotion.matches) paintLevels(); // sem relógio: desenha no evento
}

export function resetLevels(): void {
  levels.fill(0);
  levelsDirty = false;
  for (const bar of waveBars) bar.style.removeProperty("--l");
}

function paintLevels(): void {
  if (!levelsDirty || shape !== "active" || islandEl.dataset.signal !== "listening") return;
  levelsDirty = false;
  for (let i = 0; i < waveBars.length; i++) {
    waveBars[i].style.setProperty("--l", (0.16 + 0.84 * Math.min(1, levels[i] * 1.4)).toFixed(3));
  }
}

// Relógio único do movimento, chamado a cada quadro do mascote: as animações CSS ficam pausadas
// (nodal.css) e só avançam aqui. Valor repetido (steps) não repinta.
export function tick(now: number): void {
  for (const animation of document.getAnimations()) {
    if (animation instanceof CSSAnimation) animation.currentTime = now;
  }
  paintLevels();
}

// ---- transição ----

// Régua fora da tela, com a mesma fonte do erro (o canvas mede a fonte variável do Windows com outra largura).
const textRuler = document.createElement("span");
textRuler.className = "ruler";
textRuler.setAttribute("aria-hidden", "true");

// Largura da mensagem curta de erro (a camada dela pode estar escondida).
function errorTextWidth(signal: Signal | null): number {
  if (signal !== "error") return 0;
  if (!textRuler.isConnected) document.body.append(textRuler);
  textRuler.textContent = sigError.textContent;
  const width = textRuler.getBoundingClientRect().width;
  textRuler.textContent = "";
  return width;
}

// Área disponível: a janela real, limitada ao que o núcleo informar.
function area(): Size {
  return {
    w: Math.min(window.innerWidth || Infinity, coreArea?.w ?? Infinity),
    h: Math.min(window.innerHeight || Infinity, coreArea?.h ?? Infinity),
  };
}

function showLayer(s: Shape, g: Geometry, maxH: number): void {
  const layer = layers[s];
  clearTimeout(hideTimers.get(s));
  hideTimers.delete(s);
  layer.hidden = false;
  layer.style.width = `${g.w}px`;
  if (s === "rest" || s === "active" || s === "panel") layer.style.height = `${g.h}px`;
  else layer.style.maxHeight = `${maxH}px`; // o excesso rola por dentro (ver styles.css)
}

function syncMotion(s: Shape): void {
  const run = s !== "rest" && document.visibilityState === "visible";
  rootEl.dataset.motion = run ? "running" : "paused";
}

const delay = (ms: number): Promise<void> => new Promise((r) => window.setTimeout(r, ms));

// Espera as transições em curso de um elemento (inclusive uma redução iniciada por uma sequência
// anterior), com teto para o caso de não haver quadros.
function settled(el: HTMLElement, properties: string[], limit: number): Promise<unknown> {
  const running = reducedMotion.matches && !properties.includes("opacity")
    ? []
    : el.getAnimations().filter((a) => a instanceof CSSTransition && properties.includes(a.transitionProperty));
  if (running.length === 0) return delay(0);
  return Promise.race([Promise.allSettled(running.map((a) => a.finished)), delay(limit)]);
}

const SIZE_PROPS = ["width", "height", "left", "right", "top", "bottom"];

function normalizeLayout(l: Layout | null | undefined): Layout | null {
  if (l === null || l === undefined) return null;
  const ox = l.origin_x === "left" || l.origin_x === "right" ? l.origin_x : "center";
  const oy = l.origin_y === "bottom" ? "bottom" : "top";
  return { ...l, origin_x: ox, origin_y: oy };
}

// Diz se a área mudou.
function applyArea(l: Layout): boolean {
  const { max_width: w, max_height: h } = l;
  if (typeof w !== "number" || typeof h !== "number" || w <= 0 || h <= 0) return false;
  if (coreArea?.w === w && coreArea.h === h) return false;
  coreArea = { w, h };
  refreshSize();
  return true;
}

// A janela já foi reposicionada pelo núcleo: a ilha troca de canto na hora, sem deslizar. Diz se mudou.
function applyOrigin(l: Layout): boolean {
  if (rootEl.dataset.ox === l.origin_x && rootEl.dataset.oy === l.origin_y) return false;
  islandEl.style.transition = "none";
  rootEl.dataset.ox = l.origin_x;
  rootEl.dataset.oy = l.origin_y;
  void islandEl.offsetWidth;
  islandEl.style.transition = "";
  return true;
}

// O pedido falhou ou não foi aplicado: a próxima atualização tenta de novo. Só vale para o último pedido:
// a recusa de um antigo não apaga o registro de um que já está a caminho.
function forgetRequest(no: number): void {
  if (no !== requestNo) return;
  lastWindow = clipped;
  sentShape = null;
  targetKey = "";
}

// ---- cartão de confirmação: recorte e apresentação ----
// Tudo o que decide quando a trava de segurança começa está aqui. O cartão do pedido está apresentado
// quando o que applyVisual desenhou para ELE (`drawn`) cabe no recorte aplicado para ELE (`clipped`). As
// duas coisas acontecem em qualquer ordem (crescer recorta antes de desenhar, encolher desenha antes),
// então `presentCard` é chamada nas duas. Repetir é inofensivo: a trava só começa uma vez.
//
// Recorte maior recusado a um cartão que já tinha o seu: ele continua desenhado na medida recortada (o
// texto rola, os botões ficam à vista) até o núcleo aceitar. Nada aparece fora do recorte, então um
// cartão já destravado segue utilizável.

// Recorte recusado ou com falha: novas tentativas, com este intervalo entre elas.
const CARD_RETRY_MS = [150, 400, 900];
let cardFails = 0; // recusas seguidas do recorte do cartão
let cardTimer: number | undefined;

function resetCardTries(): void {
  cardFails = 0;
  clearTimeout(cardTimer);
  cardTimer = undefined;
}

// Este cartão, nesta medida, ainda é o do pedido pendente e está todo dentro do recorte.
function cardOnScreen(card: Cut): boolean {
  if (card.id !== confirmId || drawn?.id !== card.id || drawn.w !== card.w || drawn.h !== card.h) return false;
  return clipped?.id === card.id && clipped.w >= card.w && clipped.h >= card.h;
}

// Espera o fim da entrada do cartão e confere de novo o desenhado e o recortado antes de avisar.
async function presentCard(): Promise<void> {
  const card = drawn;
  if (card === null || card.id === null || !cardOnScreen(card)) return;
  await settled(layers.confirm, ["opacity"], PRESENT_MS);
  await settled(islandEl, SIZE_PROPS, PRESENT_MS);
  if (cardOnScreen(card)) hooks.onConfirmShown?.(card.id);
}

// Tentativas esgotadas: não se insiste a cada atualização. O cartão que nunca foi recortado segue travado
// (Esc continua recusando).
function cardGaveUp(): boolean {
  return cardFails > CARD_RETRY_MS.length;
}

function cardRefused(): void {
  cardFails++;
  if (cardTimer !== undefined || cardGaveUp()) return;
  cardTimer = window.setTimeout(() => {
    cardTimer = undefined;
    if (!confirmOn || confirmId === null) return;
    forceLayout = true;
    targetKey = "";
    recompute();
  }, CARD_RETRY_MS[cardFails - 1]);
}

// ---- recorte ----

// Pede o tamanho ao núcleo. As chamadas saem em fila, então a última a ser pedida é a última a chegar.
function callLayout(s: Shape, size: Size): Promise<unknown> {
  const id = s === "confirm" ? confirmId : null;
  if (id !== null && cardGaveUp()) return layoutChain;
  lastWindow = size;
  sentShape = s;
  const no = ++requestNo;
  zoneEl.style.width = `${size.w}px`;
  zoneEl.style.height = `${size.h}px`;
  const failed = (): void => {
    forgetRequest(no);
    if (id !== null && id === confirmId) cardRefused();
  };
  layoutChain = layoutChain
    .then(() => invoke<Layout>("island_layout", { shape: s, width: size.w, height: size.h, confirmId: id }))
    .then(
      (l) => {
        const n = normalizeLayout(l);
        if (n === null) return failed();
        const moved = applyOrigin(n);
        const resized = applyArea(n);
        if (n.applied === false) {
          // Canto ou área novos sem recorte novo: o antigo já não diz o que está à vista.
          if (moved || resized) {
            clipped = null;
            if (confirmId !== null) hooks.onConfirmHidden?.(confirmId);
          }
          return failed();
        }
        clipped = { id, w: size.w, h: size.h };
        if (id !== null) {
          if (id === confirmId) resetCardTries();
          void presentCard();
        }
      },
      (err: unknown) => {
        console.error("island_layout falhou:", err);
        failed();
      },
    );
  return layoutChain;
}

function corners(g: Geometry): string {
  return g.attached ? `0 0 ${g.radius}px ${g.radius}px` : `${g.radius}px`;
}

function applyVisual(s: Shape, g: Geometry, signal: Signal | null): void {
  const prev = shape;
  shape = s;
  syncMotion(s);
  islandEl.dataset.shape = s;
  islandEl.dataset.rest = restMode;
  islandEl.dataset.signal = signal ?? "";
  signalEl.dataset.signal = signal ?? "";
  islandEl.style.width = `${g.w}px`;
  islandEl.style.height = `${g.h}px`;
  islandEl.style.borderRadius = corners(g);
  islandEl.classList.toggle("docked", docked);
  drawn = s === "confirm" && confirmId !== null ? { id: confirmId, ...windowSize(g, s, restMode) } : null;
  if (s === "confirm") {
    layers.confirm.style.width = `${g.w}px`; // contido no recorte, o conteúdo encolhe junto
    layers.confirm.style.maxHeight = `${g.h}px`;
    layers.confirm.style.height = docked ? `${g.h}px` : "";
    // O painel atrás do cartão fica do tamanho da ilha, mesmo contida num recorte menor.
    if (docked) {
      layers.panel.style.width = `${g.w}px`;
      layers.panel.style.height = `${g.h}px`;
    }
  }
  zoneEl.style.setProperty("--padx", `${g.padX}px`);
  zoneEl.style.setProperty("--near", `${g.near}px`);
  zoneEl.style.setProperty("--far", `${g.far}px`);
  for (const k of SHAPES) {
    const on = k === s;
    const behind = docked && k === "panel"; // visível, mas sem foco nem cliques
    layers[k].inert = !on;
    layers[k].classList.toggle("on", on || behind);
    if (behind) {
      clearTimeout(hideTimers.get(k));
      hideTimers.delete(k);
      layers[k].hidden = false;
    }
    if (on || behind) continue;
    if (k === prev && !layers[k].hidden) {
      clearTimeout(hideTimers.get(k));
      hideTimers.set(
        k,
        window.setTimeout(() => {
          hideTimers.delete(k);
          if (shape !== k) layers[k].hidden = true;
        }, FADE_MS),
      );
    } else if (!hideTimers.has(k)) {
      layers[k].hidden = true;
    }
  }
  if (prev !== s) hooks.onShape?.(s);
  if (s === "confirm") void presentCard();
}

// O campo de pergunta só existe na página Conversa; nas outras o foco vai para o item do menu.
function panelFocusTarget(): HTMLElement {
  if (promptEl.closest("[hidden]") === null) return promptEl;
  return layers.panel.querySelector<HTMLElement>('[role="tab"][aria-selected="true"]') ?? promptEl;
}

function focusPanel(): void {
  if (focusPending) {
    focusPending = false;
    restoreFocus = false;
    const target = panelFocusTarget();
    target.focus({ preventScroll: true });
    if (focusSelect && target === promptEl) promptEl.select();
    focusSelect = false;
    return;
  }
  if (!restoreFocus) return;
  restoreFocus = false;
  const usable =
    savedFocus !== null && savedFocus.isConnected && savedFocus.closest("[hidden]") === null && !savedFocus.matches(":disabled");
  (usable ? (savedFocus as HTMLElement) : panelFocusTarget()).focus({ preventScroll: true });
}

function recompute(): void {
  if (!started || recomputeQueued) return;
  recomputeQueued = true;
  queueMicrotask(() => {
    recomputeQueued = false;
    void transition();
  });
}

export function startIsland(): void {
  started = true;
  recompute();
}

async function transition(): Promise<void> {
  const signal = effectiveSignal();
  if (lastEffective !== null && signal === null && lastEffective !== "error" && lastEffective !== "downloading") {
    lingerUntil = Date.now() + LINGER_MS;
    schedule("linger", lingerUntil);
  }
  lastEffective = signal;
  const s = resolveShape({
    confirm: confirmOn,
    panelOpen,
    hover: hoverOn,
    signal,
    lingering: Date.now() < lingerUntil,
  });

  // Mede o conteúdo natural (precisa da camada visível, com a largura e o teto da forma).
  const textW = errorTextWidth(signal);
  const space = area();
  const dock = s === "confirm" && confirmInPanel;
  const wide = fitArea(geometry(s, restMode, signal, 0, undefined, textW, dock), space);
  const maxH = Math.max(0, Math.min(MAX_H, Math.floor(space.h - wide.near - wide.far)));
  // O cartão à vista só muda de medida quando o recorte novo for respondido: medir não pode mexer nele.
  const card = layers.confirm.style;
  const held = s === "confirm" && drawn !== null && drawn.id === confirmId ? [card.width, card.maxHeight, card.height] : null;
  if (s === "confirm") card.height = ""; // mede a altura natural
  showLayer(s, wide, maxH);
  const contentH = s === "peek" || (s === "confirm" && !dock) ? layers[s].getBoundingClientRect().height : 0; // com fração: arredondar para baixo criaria rolagem
  if (held !== null) [card.width, card.maxHeight, card.height] = held;
  const g = fitArea(geometry(s, restMode, signal, contentH, maxH, textW, dock), space);
  const win = windowSize(g, s, restMode);
  const key = `${s}|${dock}|${restMode}|${signal}|${confirmId}|${g.w}x${g.h}|${win.w}x${win.h}`;
  if (key === targetKey) {
    if (s === "panel" && shape === "panel") focusPanel();
    return;
  }
  targetKey = key;
  const mine = ++seq;

  const plan = planLayout(lastWindow, win);
  // Mesmo tamanho, mas forma ou pedido novo: o núcleo precisa saber.
  if (plan.grow === null && plan.shrink === null && (forceLayout || s !== sentShape)) plan.grow = win;
  forceLayout = false;
  if (plan.grow !== null) void callLayout(s, plan.grow);
  // Espera também um crescimento pedido por uma sequência anterior e ainda em voo.
  await layoutChain;
  if (mine !== seq) return;
  // Cartão que já tinha recorte e teve o maior recusado: fica na medida recortada.
  const shown = s === "confirm" && confirmId !== null && clipped?.id === confirmId ? fitArea(g, clipped) : g;
  docked = dock;
  applyVisual(s, shown, signal);
  if (s === "panel") focusPanel();
  await settled(islandEl, SIZE_PROPS, SIZE_MS + 80);
  if (mine !== seq) return;
  // Com o cartão contido não há o que encolher: a nova tentativa pede a medida inteira.
  if (plan.shrink !== null && shown.w === g.w && shown.h === g.h) {
    await callLayout(s, plan.shrink);
    if (mine !== seq) return;
  }
  syncMotion(s);
}

// ---- mouse: peek, clique e arrasto do mascote ----

function eligibleForPeek(): boolean {
  return !panelOpen && !confirmOn && (shape === "rest" || shape === "active" || shape === "peek");
}

function armPeek(): void {
  clearTimeout(leaveTimer);
  if (hoverOn || !eligibleForPeek()) return;
  clearTimeout(peekTimer);
  peekTimer = window.setTimeout(() => {
    if (pointerInside && eligibleForPeek()) setHover(true);
  }, PEEK_DELAY_MS);
}

function disarmPeek(): void {
  clearTimeout(peekTimer);
  if (!hoverOn) return;
  clearTimeout(leaveTimer);
  leaveTimer = window.setTimeout(() => {
    if (!pointerInside) setHover(false);
  }, PEEK_LEAVE_MS);
}

interface PointerDown {
  x: number;
  y: number;
  interactive: boolean;
}
let down: PointerDown | null = null;

// Vale também no peek: ele abre com o mouse parado sobre o mascote, justo antes de o usuário arrastar.
function canDrag(): boolean {
  return restMode === "mascot" && (shape === "rest" || shape === "active" || shape === "peek");
}

async function startDrag(): Promise<void> {
  try {
    await invoke("island_drag");
  } catch (err) {
    console.error("island_drag falhou:", err);
  }
}

export async function openByUser(): Promise<void> {
  if (panelOpen) return;
  try {
    await invoke("island_open");
  } catch (err) {
    console.error("island_open falhou:", err);
  }
  setPanelOpen(true, true);
  hooks.onOpenedByUser?.();
}

function bindPointer(): void {
  zoneEl.addEventListener("pointerenter", () => {
    pointerInside = true;
    armPeek();
  });
  zoneEl.addEventListener("pointerleave", (e) => {
    pointerInside = false;
    if (!zoneEl.hasPointerCapture(e.pointerId)) down = null;
    disarmPeek();
  });
  zoneEl.addEventListener("pointermove", (e) => {
    if (down !== null) {
      // Com o botão apertado não se abre o peek.
      if (canDrag() && !down.interactive && exceedsDrag(e.clientX - down.x, e.clientY - down.y)) {
        down = null;
        clearTimeout(peekTimer);
        zoneEl.releasePointerCapture(e.pointerId);
        void startDrag();
      }
      return;
    }
    if (!hoverOn) armPeek();
  });
  zoneEl.addEventListener("pointerdown", (e) => {
    if (e.button !== 0) return;
    clearTimeout(peekTimer);
    const target = e.target as Element;
    down = { x: e.clientX, y: e.clientY, interactive: target.closest("button, input, select, a, textarea") !== null };
    if (canDrag() && !down.interactive) zoneEl.setPointerCapture(e.pointerId);
  });
  zoneEl.addEventListener("pointercancel", () => {
    down = null;
  });
  zoneEl.addEventListener("pointerup", (e) => {
    const d = down;
    down = null;
    if (d === null || e.button !== 0 || d.interactive) return;
    if (confirmOn) return;
    if (panelOpen) {
      if (e.target === zoneEl) hooks.onClickOutside?.();
      return;
    }
    if (shape === "rest" && restMode === "hidden") return;
    void openByUser();
  });
  // O foco posto por código depois de um clique não deve desenhar anel (ver styles.css).
  document.addEventListener("pointerdown", () => (rootEl.dataset.input = "pointer"), true);
  document.addEventListener("keydown", () => (rootEl.dataset.input = "keyboard"), true);
  peekStop.addEventListener("click", () => hooks.onStop?.());
  reducedMotion.addEventListener("change", recompute);
  window.addEventListener("resize", refreshSize);
  document.addEventListener("visibilitychange", () => syncMotion(shape));
}

export function initIsland(h: IslandHooks): void {
  hooks = h;
  // Estado inicial em rest, sem animação: fixa as medidas antes da primeira chamada ao núcleo.
  const g = geometry("rest", restMode, null, 0);
  islandEl.style.width = `${g.w}px`;
  islandEl.style.height = `${g.h}px`;
  islandEl.style.borderRadius = corners(g);
  const ro = new ResizeObserver(() => refreshSize());
  for (const s of ["peek", "confirm"] as const) ro.observe(layers[s]);
  bindPointer();
}
