/// <reference types="vite/client" />
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { initNodal } from "./nodal-renderer.js";
import nodalSvg from "./nodal.svg?raw";
import { initAppearance } from "./appearance.js";
import { ERROR_MS, signalFromKind } from "./island.js";
import * as island from "./island-view.js";
import {
  type EngineStatus,
  type Indicator,
  type Kind,
  type MemoryEvent,
  type ModelEvent,
  type VoiceState,
  type VoiceStatus,
  applyModelEvent,
  engineLabel,
  errorKey,
  indicator,
  indicatorReason,
  memoryNote,
  isIdleOutputError,
  isNewTurn,
  isStaleConfirm,
  modelName,
  reconcileDeadline,
} from "./state.js";
import {
  type AudioInUse,
  closeSettings,
  initSettings,
  isSettingsOpen,
  onAudioDevice,
  toggleSettings,
} from "./settings.js";
import { onEngineStatus, updateEngineDestinations } from "./engines.js";
import { loadMemory } from "./memory.js";
import { initUpdates } from "./updates.js";

// Contrato com o núcleo: ver docs/ARCHITECTURE.md (EngineStatus e VoiceStatus estão em state.ts).
type DeltaEvent = { turn_id: number; text: string };
type ToolEvent = { turn_id: number; name: string };
type DoneEvent = { turn_id: number; text: string; duration_ms: number };
type ErrorEvent = { turn_id: number | null; message: string };
type VoiceLevelEvent = { level: number };
type VoiceTurnEvent = { turn_id: number; text: string };

// Confirmação de ação sensível (contrato com o núcleo, ver docs/ARCHITECTURE.md).
type ConfirmAction = "abrir_url" | "abrir_app" | "abrir_pasta" | "abrir_configuracoes" | "definir_volume" | "ver_tela" | "lembrar" | "esquecer" | "buscar_conversas";
type ConfirmRequest = {
  id: number;
  turn_id: number;
  acao: ConfirmAction;
  titulo: string;
  detalhe: string;
  expira_ms: number;
};
type ConfirmEndEvent = {
  id: number;
  aprovado: boolean;
  motivo: "usuario" | "voz" | "tempo" | "cancelado";
};

const TOOL_PREFIX_RE = /^mcp__spark__/;
const MAX_BUFFERED = 200;

function el<T extends HTMLElement>(id: string): T {
  const node = document.getElementById(id);
  if (node === null) throw new Error(`Elemento #${id} não encontrado`);
  return node as T;
}

const nodalEls = document.querySelectorAll<HTMLElement>(".nodal");
for (const mascot of nodalEls) if (mascot.firstElementChild === null) mascot.innerHTML = nodalSvg;
// Último nível de áudio suavizado (0 a 1), para o medidor do microfone e o mascote.
let smoothLevel = 0;
let paintedLevel = "";

// Um só relógio: o quadro do mascote também avança as animações CSS e desenha o nível da voz.
const stillClock = window.matchMedia("(prefers-reduced-motion: reduce)"); // sem relógio: desenha no evento
initNodal(document, (now) => {
  paintLevel();
  island.tick(now);
});

function paintLevel(): void {
  const value = smoothLevel.toFixed(3);
  if (value === paintedLevel) return;
  paintedLevel = value;
  el<HTMLElement>("meter").style.setProperty("--level", value);
  for (const mascot of nodalEls) mascot.style.setProperty("--voice-level", value);
}

// The status indicator is the single source of truth; no independent state clock.
function renderNodal(kind: Kind, restKind: Kind, tool: string | null): void {
  const toolKind = /^(WebSearch|WebFetch)$/i.test(tool ?? "") ? "web" : "action";
  for (const mascot of nodalEls) {
    const state = mascot.classList.contains("nodal-rest") ? restKind : kind;
    // Avoid restarting the entry/glitch animation on streamed text updates.
    if (mascot.dataset.state !== state) mascot.dataset.state = state;
    if (mascot.dataset.tool !== toolKind) mascot.dataset.tool = toolKind;
  }
}

const input = el<HTMLInputElement>("prompt");
const micBtn = el<HTMLButtonElement>("mic");
const meterEl = el<HTMLElement>("meter");
const answerEl = el<HTMLElement>("answer");
const emptyEl = el<HTMLElement>("empty");
const turnEl = el<HTMLElement>("turn");
const questionEl = el<HTMLElement>("question");
const responseEl = el<HTMLElement>("response");
const errorEl = el<HTMLElement>("error");
const statusEl = el<HTMLElement>("status");
const statusText = el<HTMLElement>("status-text");
const dotsEl = el<HTMLElement>("dots");
const stopBtn = el<HTMLButtonElement>("voice-stop");
const downloadEl = el<HTMLElement>("download");
const downloadText = el<HTMLElement>("download-text");
const downloadBar = el<HTMLElement>("download-bar");
const downloadFill = el<HTMLElement>("download-fill");
const modelEl = el<HTMLElement>("model");
const confirmCardEl = el<HTMLElement>("confirm-card");
const confirmTitleEl = el<HTMLElement>("confirm-title");
const confirmDetailEl = el<HTMLElement>("confirm-detail");
const memoryNoteEl = el<HTMLElement>("memory-note");
const confirmNoteEl = el<HTMLElement>("confirm-note");
const confirmBarEl = el<HTMLElement>("confirm-bar");
const confirmTimeEl = el<HTMLElement>("confirm-time");
const confirmNoBtn = el<HTMLButtonElement>("confirm-no");
const confirmOkBtn = el<HTMLButtonElement>("confirm-ok");
const confirmBlockedEl = el<HTMLElement>("confirm-blocked");
const confirmResultEl = el<HTMLElement>("confirm-result");
const sendBtn = el<HTMLButtonElement>("send");
const closeBtn = el<HTMLButtonElement>("panel-close");

const CONFIRM_LOCK_MS = 700; // Enter e os botões só depois disso (evita confirmar digitando em outro app)
const CONFIRM_RESULT_MS = 2000; // tempo em que a linha de resultado fica visível
const BLOCKED_HELD = "Solte o Enter para liberar Confirmar.";
const BLOCKED_AWAY = "Confirmar bloqueado: pressione Shift+Tab e depois Enter.";

interface Session {
  engine: EngineStatus | null;
  voice: VoiceStatus | null;
  voiceRejected: string | null; // comando de voz rejeitado: voz mostrada como indisponível
  models: Map<string, ModelEvent>; // downloads de modelos em andamento (done = false)
  turnActive: boolean; // true desde o envio (ou voice-turn) até done/error
  turnId: number | null; // null enquanto o turno é desconhecido
  tool: string | null; // ferramenta em uso no turno atual
  question: string;
  answer: string;
  memoryNotes: string[]; // o que o turno guardou ou apagou da memória
  errorMsg: string | null;
  errorSeq: number; // muda a cada ocorrência, para a ilha mostrar de novo um erro repetido
  errorInCapsule: boolean; // o erro do turno ainda é o aviso da cápsula (um de voz mais novo o tira de lá)
  confirm: PendingConfirm | null; // cartão de confirmação aberto (só um por vez)
}

// Cartão aberto: `sent` após o clique/tecla (uma vez só); `unlocked` após a janela de 700 ms.
interface PendingConfirm {
  req: ConfirmRequest;
  deadline: number; // epoch ms em que expira (Date.now() + expira_ms)
  sent: boolean;
  unlocked: boolean;
  // Aprovação exige uma pressão nova: true se Enter não estava pressionado ao abrir, ou após um keyup de Enter.
  approveArmed: boolean;
}

// Enter pressionado agora (keydown visto e keyup não). Usado para não aprovar com Enter segurado de antes.
let enterHeld = false;

const session: Session = {
  engine: null,
  voice: null,
  voiceRejected: null,
  models: new Map(),
  turnActive: false,
  turnId: null,
  tool: null,
  question: "",
  answer: "",
  memoryNotes: [],
  errorMsg: null,
  errorSeq: 0,
  errorInCapsule: false,
  confirm: null,
};

function setError(message: string): void {
  session.errorMsg = message;
  session.errorSeq++;
  session.errorInCapsule = true;
}

// Houve download de voz nesta execução: se a voz cair depois, o motivo aparece.
let downloadSeen = false;

// Geração: incrementa a cada envio por texto, a cada voice-turn e a cada reset bem-sucedido.
// Um invoke("ask") só aplica seu resultado se a geração ainda for a dele.
let generation = 0;

// Maior turn_id já conhecido como nosso. Eventos com ID até esse piso são de turnos antigos.
let floorTurnId = 0;

// Eventos de turnos ainda não adotados (ID desconhecido), reprocessados quando o ID chega.
interface BufferedEvent {
  turnId: number;
  apply: () => void;
}
let buffered: BufferedEvent[] = [];

// Cancelamento já pedido nesta fase de voz: o próximo Esc fecha o overlay.
let cancelSent = false;

function errorText(err: unknown): string {
  if (typeof err === "string") return err;
  if (err instanceof Error) return err.message;
  return String(err);
}

// Estado de voz efetivo: uma rejeição de comando de voz vale como "off" até chegar outro evento.
function voiceView(): VoiceStatus {
  if (session.voiceRejected !== null) return { state: "off", detail: session.voiceRejected };
  return session.voice ?? { state: "loading", detail: "Verificando voz…" };
}

function isVoiceBusy(state: VoiceState): boolean {
  return state === "listening" || state === "transcribing" || state === "speaking";
}

// Uma ação da pessoa conta como uso por alguns segundos (ver isIdleOutputError).
const RECENT_ACTION_MS = 10_000;
let lastActionAt = -RECENT_ACTION_MS;
const markAction = (): void => {
  lastActionAt = performance.now();
};
for (const type of ["pointerdown", "keydown"]) document.addEventListener(type, markAction, { capture: true });

// Aviso de erro de voz: ocupa a cápsula por ERROR_MS a partir da chegada. Depois é só indisponibilidade,
// que aparece no peek e no painel sem cobrir turno, ferramenta ou resposta.
let voiceNoticeUntil = 0;
let voiceNoticeTimer: number | undefined;

function endVoiceNotice(): void {
  voiceNoticeUntil = 0;
  clearTimeout(voiceNoticeTimer);
}

function startVoiceNotice(): void {
  endVoiceNotice();
  session.errorSeq++; // nova ocorrência, mesmo com o mesmo texto
  // O aviso mais novo ocupa a cápsula; a mensagem do turno continua no painel e no peek.
  session.errorInCapsule = false;
  voiceNoticeUntil = Date.now() + ERROR_MS;
  voiceNoticeTimer = window.setTimeout(render, ERROR_MS + 20);
}

// Todo status de voz passa por aqui (evento ou leitura inicial).
function takeVoiceStatus(status: VoiceStatus): void {
  // Voz que caiu depois de um download é um erro de voz como os outros (não toma o lugar do erro do turno).
  const lost = status.state === "off" && downloadSeen && status.detail !== null;
  const next: VoiceStatus = lost ? { ...status, state: "error" } : status;
  const previous = session.voice;
  const before = previous?.state;
  if (next.state !== "error") {
    endVoiceNotice();
  } else if (before !== "error" || previous?.detail !== next.detail) {
    const inUse =
      previous?.conversation === true ||
      next.conversation === true ||
      (before !== undefined && isVoiceBusy(before)) ||
      session.turnActive ||
      session.confirm !== null ||
      island.isPanelOpen() ||
      performance.now() - lastActionAt < RECENT_ACTION_MS;
    if (!isIdleOutputError(next.error_source, before, inUse)) startVoiceNotice();
    else if (previous !== null && previous.state === "error" && previous.error_source === "input") {
      // A saída silenciada não encerra nem substitui o problema do microfone, que continua valendo.
      session.voice = { ...previous, conversation: next.conversation };
      session.voiceRejected = null;
      return;
    } else endVoiceNotice();
  }
  session.voice = next;
  session.voiceRejected = null;
}

// O que o painel e o peek mostram (`capsule` falso) ou o que a cápsula mostraria: sem aviso novo, ela
// segue como se o erro de voz não existisse, e sem o erro de turno que um aviso mais novo substituiu.
function currentIndicator(capsule = false): Indicator {
  const notice = Date.now() < voiceNoticeUntil;
  return indicator(
    {
      errorMsg: capsule && !session.errorInCapsule ? null : session.errorMsg,
      confirm: session.confirm !== null,
      engine: session.engine,
      voice: voiceView(),
      turnActive: session.turnActive,
      tool: session.tool,
      voiceNotice: notice,
    },
    capsule && !notice,
  );
}

// "Parar" encerra a voz (inclusive a conversa contínua em espera); não interrompe o turno do motor.
function canStopVoice(): boolean {
  const v = voiceView();
  return v.state === "speaking" || v.conversation === true;
}

function render(): void {
  const nearBottom = answerEl.scrollHeight - answerEl.scrollTop - answerEl.clientHeight < 48;

  const i = currentIndicator();
  const calm = currentIndicator(true); // cápsula e mascote em repouso
  renderNodal(i.kind, calm.kind, session.tool);
  statusEl.className = `status kind-${i.kind}`;
  statusEl.title = i.title;
  statusText.textContent = i.label;
  dotsEl.hidden = !(i.kind === "thinking" || i.kind === "starting" || i.kind === "transcribing");
  stopBtn.hidden = !canStopVoice();

  // Microfone: desabilitado em loading/off/error; cancela quando há voz ativa.
  const v = voiceView();
  const micEnabled = !(v.state === "loading" || v.state === "off" || v.state === "error");
  const busy = isVoiceBusy(v.state);
  const micLabel = busy ? "Cancelar voz" : "Falar com o Spark";
  micBtn.disabled = !micEnabled;
  micBtn.classList.toggle("active", busy);
  micBtn.classList.toggle("listening", v.state === "listening");
  micBtn.setAttribute("aria-label", micLabel);
  micBtn.title = micEnabled ? micLabel : (v.detail ?? "Voz indisponível");
  meterEl.hidden = v.state !== "listening";

  // Download de modelos (primeiro em andamento).
  const first: ModelEvent | undefined = Array.from(session.models.values())[0];
  if (first === undefined) {
    downloadEl.hidden = true;
  } else {
    downloadEl.hidden = false;
    if (first.total === null || first.total <= 0) {
      downloadText.textContent = `Baixando voz: ${modelName(first.id)}`;
      downloadBar.classList.add("indeterminate");
      downloadFill.style.transform = "";
    } else {
      const pct = Math.min(100, Math.floor((first.downloaded / first.total) * 100));
      downloadText.textContent = `Baixando voz: ${modelName(first.id)} ${pct}%`;
      downloadBar.classList.remove("indeterminate");
      downloadFill.style.transform = `scaleX(${(pct / 100).toFixed(3)})`;
    }
  }

  // O painel de configurações substitui a área de resposta enquanto estiver aberto.
  const hasTurn = session.question !== "";
  const settingsOpen = isSettingsOpen();
  // Erro sem turno (motor ou voz) também aparece escrito, não só no rótulo de estado.
  const failed = i.kind === "error" || session.engine?.state === "unavailable";
  const problem = turnProblem() || (failed ? i.title : "");
  emptyEl.hidden = hasTurn || problem !== "" || settingsOpen;
  turnEl.hidden = (!hasTurn && problem === "") || settingsOpen;
  questionEl.hidden = !hasTurn;
  questionEl.textContent = session.question;
  responseEl.textContent = session.answer;
  responseEl.classList.toggle("streaming", session.turnActive);
  memoryNoteEl.hidden = session.memoryNotes.length === 0;
  memoryNoteEl.textContent = session.memoryNotes.join("\n");
  errorEl.hidden = problem === "";
  errorEl.textContent = problem;
  const label = engineLabel(session.engine);
  modelEl.textContent = label;
  modelEl.title = label;
  updateEngineDestinations(session.engine?.provider, session.engine?.provider_name);

  renderConfirm();

  if (session.turnActive && nearBottom) answerEl.scrollTop = answerEl.scrollHeight;
  syncIsland(i, calm, first);
}

// Erro de turno e voz indisponível aparecem juntos: um não apaga nem substitui o outro.
function turnProblem(): string {
  if (session.errorMsg === null) return "";
  const v = voiceView();
  return [session.errorMsg, v.state === "error" ? v.detail : null].filter(Boolean).join("\n");
}

// Entrega à ilha o que ela mostra em `active` e `peek` e o que decide a forma.
function syncIsland(i: Indicator, calm: Indicator, download: ModelEvent | undefined): void {
  const signal = signalFromKind(calm.kind, download !== undefined);
  const noticeText = indicatorReason(calm);
  let downloadPct: number | null = null;
  if (download !== undefined && download.total !== null && download.total > 0) {
    downloadPct = Math.min(100, Math.floor((download.downloaded / download.total) * 100));
  }
  island.setContent({
    kind: i.kind,
    label: i.label,
    question: session.question,
    answer: [session.answer, ...session.memoryNotes].filter(Boolean).join("\n"),
    canStop: isVoiceBusy(voiceView().state) || canStopVoice(),
    downloadPct,
    errorText: turnProblem() || indicatorReason(i),
    noticeText,
  });
  island.setConfirm(session.confirm !== null || !confirmResultEl.hidden, session.confirm?.req.id ?? null);
  island.setSignal(signal, errorKey(session.errorSeq, noticeText));
}

// Roteia um evento de turno. `apply` só muta o estado da sessão.
// - Turno ativo com ID conhecido: aplica só se o ID for o dele.
// - Caso contrário: IDs até o piso são de turnos antigos e são descartados; os demais
//   ficam no buffer até o ID ser adotado (ask resolvido ou voice-turn).
function routeTurnEvent(turnId: number, apply: () => void): void {
  if (session.turnActive && session.turnId !== null) {
    if (turnId === session.turnId) apply();
    return;
  }
  if (turnId <= floorTurnId) return;
  buffered.push({ turnId, apply });
  if (buffered.length > MAX_BUFFERED) buffered.splice(0, buffered.length - MAX_BUFFERED);
}

// Reprocessa, em ordem, só os eventos do ID adotado; descarta o resto.
function drainBuffer(turnId: number): void {
  const pending = buffered;
  buffered = [];
  for (const ev of pending) {
    if (ev.turnId === turnId && session.turnActive) ev.apply();
  }
}

async function sendQuestion(): Promise<void> {
  const text = input.value.trim();
  if (text === "") return;

  if (session.turnActive) {
    setError("Aguarde a resposta atual terminar.");
    render();
    return;
  }

  closeSettings(); // um turno começando mostra a conversa
  const gen = ++generation;
  const previous = { question: session.question, answer: session.answer };
  buffered = [];
  input.value = "";
  session.question = text;
  session.answer = "";
  session.memoryNotes = [];
  session.tool = null;
  session.turnActive = true;
  session.turnId = null;
  session.errorMsg = null;
  endVoiceNotice(); // o turno novo vence um aviso antigo de voz
  render();
  answerEl.scrollTop = 0;

  try {
    const turnId = await invoke<number>("ask", { text });
    if (gen !== generation) return; // um reset, voice-turn ou outro envio venceu enquanto esperávamos
    session.turnId = turnId;
    floorTurnId = turnId;
    drainBuffer(turnId);
  } catch (err) {
    if (gen !== generation) return;
    buffered = [];
    session.turnActive = false;
    session.turnId = null;
    session.tool = null;
    session.question = previous.question;
    session.answer = previous.answer;
    setError(errorText(err));
    if (input.value === "") input.value = text;
  }
  render();
}

// Adota um turno iniciado pelo núcleo por voz, sem esperar invoke: a pergunta é o texto transcrito.
function adoptVoiceTurn(turnId: number, text: string): void {
  if (!isNewTurn(turnId, floorTurnId)) return; // antigo, repetido ou já encerrado

  closeSettings(); // um turno por voz começando mostra a conversa
  ++generation;
  const pendingEvents = buffered;
  buffered = [];
  session.turnId = turnId;
  floorTurnId = turnId;
  session.turnActive = true;
  session.question = text;
  session.answer = "";
  session.memoryNotes = [];
  session.tool = null;
  session.errorMsg = null;
  endVoiceNotice();
  answerEl.scrollTop = 0;
  buffered = pendingEvents;
  drainBuffer(turnId);
}

async function resetConversation(): Promise<void> {
  try {
    await invoke("reset_conversation");
    generation++;
    buffered = [];
    session.turnActive = false;
    session.turnId = null;
    session.tool = null;
    session.question = "";
    session.answer = "";
    session.memoryNotes = [];
    session.errorMsg = null;
  } catch (err) {
    setError(errorText(err));
  }
  render();
}

async function hideOverlay(): Promise<void> {
  try {
    await invoke("hide_overlay");
    closeSettings();
    island.collapse();
  } catch (err) {
    setError(errorText(err));
    render();
  }
}

async function cancelVoice(): Promise<void> {
  cancelSent = true;
  try {
    await invoke("voice_cancel");
  } catch (err) {
    console.error("voice_cancel falhou:", err);
    if (session.errorMsg === null) setError(errorText(err)); // não substitui o erro do turno
  }
  render();
}

async function onMicClick(): Promise<void> {
  if (isVoiceBusy(voiceView().state)) {
    await cancelVoice();
    return;
  }
  try {
    await invoke("voice_listen");
  } catch (err) {
    session.voiceRejected = errorText(err);
    render();
  }
}

// ---- Cartão de confirmação de ação sensível ----

let confirmUnlockTimer: number | undefined;
let confirmResultTimer: number | undefined;
let confirmTickTimer: number | undefined;
let shownConfirmId: number | null = null; // id cujos textos já estão no cartão
let maxEndedConfirmId = 0; // duplicata atrasada de pedido encerrado é ignorada

function confirmResultText(aprovado: boolean, motivo: ConfirmEndEvent["motivo"]): string | null {
  if (aprovado) return motivo === "voz" ? "Confirmado por voz" : "Confirmado";
  switch (motivo) {
    case "usuario":
      return "Cancelado";
    case "voz":
      return "Cancelado por voz";
    case "tempo":
      return "Tempo esgotado, ação não executada";
    case "cancelado":
      return null; // cancelamento interno (ex.: Esc/voz encerrou a sessão): só some
  }
}

function showConfirmResult(text: string): void {
  if (confirmResultTimer !== undefined) clearTimeout(confirmResultTimer);
  confirmResultEl.textContent = text;
  confirmResultEl.hidden = false;
  confirmResultTimer = window.setTimeout(() => {
    confirmResultTimer = undefined;
    confirmResultEl.hidden = true;
    render();
  }, CONFIRM_RESULT_MS);
}

function hideConfirmResult(): void {
  if (confirmResultTimer !== undefined) clearTimeout(confirmResultTimer);
  confirmResultTimer = undefined;
  confirmResultEl.hidden = true;
}

function stopConfirmTimers(): void {
  if (confirmUnlockTimer !== undefined) clearTimeout(confirmUnlockTimer);
  if (confirmTickTimer !== undefined) clearInterval(confirmTickTimer);
  confirmUnlockTimer = undefined;
  confirmTickTimer = undefined;
}

function updateCountdown(): void {
  const c = session.confirm;
  if (c === null) return;
  const total = Math.max(1, c.req.expira_ms);
  const left = Math.max(0, c.deadline - Date.now());
  confirmBarEl.style.transform = `scaleX(${Math.min(1, left / total).toFixed(4)})`;
  confirmTimeEl.textContent = `Expira em ${Math.ceil(left / 1000)} s`;
}

// Sincroniza o cartão com session.confirm. Os textos só são trocados quando o id muda.
function renderConfirm(): void {
  const c = session.confirm;
  // Confirmar travado por falta de uma pressão nova de Enter: diz o que fazer (perder o foco não libera).
  const blocked = c !== null && c.unlocked && !c.approveArmed && !c.sent;
  const hint = !blocked ? "" : enterHeld ? BLOCKED_HELD : BLOCKED_AWAY;
  if (confirmBlockedEl.textContent !== hint) confirmBlockedEl.textContent = hint;
  confirmBlockedEl.hidden = hint === "";
  if (c === null) {
    confirmCardEl.hidden = true;
    shownConfirmId = null;
    return;
  }
  if (shownConfirmId !== c.req.id) {
    shownConfirmId = c.req.id;
    confirmTitleEl.textContent = c.req.titulo;
    confirmDetailEl.textContent = c.req.detalhe;
    confirmNoteEl.hidden = c.req.acao !== "abrir_url";
    confirmCardEl.hidden = false;
    updateCountdown();
  }
  confirmNoBtn.disabled = c.sent || !c.unlocked;
  confirmOkBtn.disabled = c.sent || !c.unlocked || !c.approveArmed;
}

function openConfirm(req: ConfirmRequest): void {
  if (isStaleConfirm(req.id, maxEndedConfirmId)) return;
  const current = session.confirm;
  if (current !== null && current.req.id === req.id) {
    // Reenvio do mesmo pedido: preserva decisão, trava e foco; o prazo não aumenta.
    current.deadline = reconcileDeadline(current.deadline, Date.now(), req.expira_ms);
    updateCountdown();
    return;
  }
  stopConfirmTimers(); // um novo pedido substitui o anterior
  hideConfirmResult();
  const pending: PendingConfirm = {
    req,
    deadline: Date.now() + req.expira_ms,
    sent: false,
    unlocked: false,
    approveArmed: !enterHeld,
  };
  session.confirm = pending;
  confirmTickTimer = window.setInterval(updateCountdown, 250);
  render();
}

// A ilha avisa quando o cartão está de fato legível: os 700 ms contam daí (nunca antes da chegada).
function startConfirmLock(id: number): void {
  const pending = session.confirm;
  if (pending === null || pending.req.id !== id || pending.unlocked || confirmUnlockTimer !== undefined) return;
  confirmUnlockTimer = window.setTimeout(() => {
    confirmUnlockTimer = undefined;
    if (session.confirm !== pending) return;
    pending.unlocked = true;
    render();
    // O foco só pode ir para Cancelar agora: o botão fica desabilitado até a janela de 700 ms acabar.
    if (!pending.sent) confirmNoBtn.focus({ preventScroll: true });
  }, CONFIRM_LOCK_MS);
}

// O cartão pode ter ficado fora do recorte: cancela a contagem e trava de novo até ele ser reapresentado.
function relockConfirm(id: number): void {
  const pending = session.confirm;
  if (pending === null || pending.req.id !== id) return;
  if (confirmUnlockTimer !== undefined) clearTimeout(confirmUnlockTimer);
  confirmUnlockTimer = undefined;
  if (!pending.unlocked) return;
  pending.unlocked = false;
  pending.approveArmed &&= !enterHeld;
  renderConfirm();
}

// Confirm-end com o mesmo id esconde o cartão; id diferente é ignorado.
function closeConfirm(id: number, aprovado: boolean, motivo: ConfirmEndEvent["motivo"]): void {
  maxEndedConfirmId = Math.max(maxEndedConfirmId, id);
  const c = session.confirm;
  if (c === null || c.req.id !== id) return;
  stopConfirmTimers();
  session.confirm = null;
  const text = confirmResultText(aprovado, motivo);
  if (text !== null) showConfirmResult(text);
  render();
}

// Envia a decisão uma vez só. Aprovar exige a janela de 700 ms e uma pressão nova; recusar (Esc) vale sempre.
async function sendConfirm(aprovado: boolean): Promise<void> {
  const c = session.confirm;
  if (c === null || c.sent) return;
  if (aprovado && (!c.unlocked || !c.approveArmed)) return;
  c.sent = true;
  render();
  try {
    await invoke<void>("confirm_action", { id: c.req.id, aprovado });
  } catch (err) {
    console.error("confirm_action falhou:", errorText(err));
  }
}

// Com o cartão aberto, Esc e Enter são do cartão (nada de voice_cancel, fechar ou envio de pergunta).
// Usa captura no document para interceptar antes do input e do listener de Esc.
function bindConfirmKeys(): void {
  document.addEventListener(
    "keydown",
    (e) => {
      if (e.key === "Enter" && !e.isComposing) enterHeld = true;
      if (session.confirm === null || e.isComposing) return;
      // Nova conversa e configurações não agem com o cartão aberto.
      if (e.ctrlKey && (e.key.toLowerCase() === "l" || e.key === ",")) {
        e.preventDefault();
        e.stopPropagation();
      } else if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        void sendConfirm(false);
      } else if (e.key === "Enter") {
        // Enter age sobre o botão focado: Cancelar recusa, Confirmar aprova, outro foco não faz nada.
        // Repetição automática (Enter segurado) nunca decide.
        e.preventDefault();
        e.stopPropagation();
        if (e.repeat) return;
        const focused = document.activeElement;
        if (focused === confirmNoBtn) void sendConfirm(false);
        else if (focused === confirmOkBtn) void sendConfirm(true);
      }
    },
    true,
  );
  // Um keyup de Enter depois da abertura arma a aprovação (vale também para o clique em Confirmar).
  document.addEventListener("keyup", (e) => {
    if (e.key !== "Enter") return;
    enterHeld = false;
    const c = session.confirm;
    if (c !== null && !c.approveArmed) {
      c.approveArmed = true;
      render();
    }
  });
  // Sem foco o keyup de Enter nunca chega: zera o estado para o próximo cartão não nascer travado.
  // (Não reabre aprovação por repetição: `e.repeat` continua ignorado.)
  const forgetEnter = (): void => {
    enterHeld = false;
    if (session.confirm !== null) renderConfirm();
  };
  window.addEventListener("blur", forgetEnter);
  document.addEventListener("visibilitychange", forgetEnter);
  confirmNoBtn.addEventListener("click", () => void sendConfirm(false));
  confirmOkBtn.addEventListener("click", () => void sendConfirm(true));
}

function bindKeys(): void {
  input.addEventListener("keydown", (e) => {
    if (e.key === "Enter" && !e.shiftKey && !e.isComposing) {
      e.preventDefault();
      void sendQuestion();
    }
  });

  document.addEventListener("keydown", (e) => {
    if (e.isComposing) return;
    if (e.key === "Escape") {
      e.preventDefault();
      // Com o painel aberto, Esc só fecha o painel: não cancela voz nem esconde o overlay.
      if (isSettingsOpen()) {
        closeSettings();
        return;
      }
      const state = voiceView().state;
      const voiceVisible =
        state === "listening" || state === "transcribing" || state === "speaking";
      // Esc SEMPRE encerra a sessão de voz no núcleo (inclusive a conversa contínua, que pode estar
      // na pausa entre respostas ou esperando o modelo, com o estado publicado em "idle").
      // Se a voz estava visivelmente ativa, só isso; o Esc seguinte fecha o overlay.
      if (voiceVisible && !cancelSent) void cancelVoice();
      else {
        void cancelVoice();
        void hideOverlay();
      }
    } else if (e.ctrlKey && !e.altKey && !e.metaKey && e.key.toLowerCase() === "l") {
      e.preventDefault();
      void resetConversation();
    } else if (e.ctrlKey && !e.altKey && !e.metaKey && e.key === ",") {
      e.preventDefault();
      toggleSettings();
    }
  });

  sendBtn.addEventListener("click", () => void sendQuestion());
  closeBtn.addEventListener("click", () => void hideOverlay());
  micBtn.addEventListener("click", () => void onMicClick());
  stopBtn.addEventListener("click", () => void cancelVoice());
}

async function subscribe(): Promise<void> {
  await Promise.all([
    listen<EngineStatus>("spark://status", (e) => {
      session.engine = e.payload;
      onEngineStatus(e.payload);
      render();
    }),

    listen<DeltaEvent>("spark://delta", (e) => {
      const { turn_id, text } = e.payload;
      routeTurnEvent(turn_id, () => {
        session.answer += text;
      });
      render();
    }),

    listen<ToolEvent>("spark://tool", (e) => {
      const { turn_id, name } = e.payload;
      routeTurnEvent(turn_id, () => {
        session.tool = name.replace(TOOL_PREFIX_RE, "");
      });
      render();
    }),

    listen<DoneEvent>("spark://done", (e) => {
      const { turn_id, text } = e.payload;
      routeTurnEvent(turn_id, () => {
        session.answer = text;
        session.turnActive = false;
        session.tool = null;
        session.errorMsg = null;
      });
      render();
    }),

    listen<ErrorEvent>("spark://error", (e) => {
      const p = e.payload;
      const fail = (): void => {
        session.turnActive = false;
        session.tool = null;
        setError(p.message);
      };
      // Erro sem turn_id vale sempre; com turn_id segue as regras de roteamento.
      if (p.turn_id === null) {
        fail();
      } else {
        routeTurnEvent(p.turn_id, fail);
      }
      render();
    }),

    listen<VoiceStatus>("spark://voice", (e) => {
      const before = session.voice?.state;
      const state = e.payload.state;
      takeVoiceStatus(e.payload);
      // Só a entrada na captura mostra a conversa: "Testar som" fala sem fechar as configurações, e um
      // evento que só muda `conversation` não mexe em nada.
      if (state !== before && (state === "listening" || state === "transcribing")) closeSettings();
      if (state === "listening" && before !== "listening") session.errorMsg = null; // erro antigo não esconde a escuta
      if (e.payload.state !== "listening") {
        smoothLevel = 0;
        paintLevel();
        island.resetLevels();
      }
      if (e.payload.state !== "listening" && e.payload.state !== "speaking") cancelSent = false;
      render();
    }),

    listen<VoiceLevelEvent>("spark://voice-level", (e) => {
      const target = Number.isFinite(e.payload.level) ? Math.min(1, Math.max(0, e.payload.level)) : 0;
      if (voiceView().state !== "listening") return;
      // Só guarda: quem desenha é o relógio (no máximo 20 vezes por segundo).
      smoothLevel = smoothLevel * 0.6 + target * 0.4;
      island.pushLevel(smoothLevel);
      if (stillClock.matches) paintLevel();
    }),

    listen<VoiceTurnEvent>("spark://voice-turn", (e) => {
      adoptVoiceTurn(e.payload.turn_id, e.payload.text);
      render();
    }),

    listen<ConfirmRequest>("spark://confirm", (e) => {
      openConfirm(e.payload);
    }),

    listen<ConfirmEndEvent>("spark://confirm-end", (e) => {
      const p = e.payload;
      closeConfirm(p.id, p.aprovado, p.motivo);
    }),

    listen<MemoryEvent>("spark://memory", (e) => {
      if (session.turnActive) session.memoryNotes.push(memoryNote(e.payload));
      if (isSettingsOpen()) void loadMemory();
      render();
    }),

    listen<ModelEvent>("spark://models", (e) => {
      if (!e.payload.done) downloadSeen = true;
      applyModelEvent(session.models, e.payload);
      render();
    }),

    listen<AudioInUse>("spark://audio-device", (e) => {
      onAudioDevice(e.payload);
    }),

    listen<{ reason: "text" | "voice" | "confirm" } | null>("spark://overlay-shown", (e) => {
      const reason = e.payload?.reason ?? "text";
      if (reason !== "confirm") markAction();
      if (reason === "text") island.setPanelOpen(true, true);
      else if (reason === "voice") {
        // Chamaram o Spark por voz: a voz indisponível volta a ser avisada.
        if (voiceView().state === "error") startVoiceNotice();
        island.pulse();
        render();
      }
    }),

    listen<null>("spark://island-rest", () => {
      // Com confirmação pendente a ilha não recolhe: quem decide é o núcleo (nega ao recolher).
      if (session.confirm !== null) return;
      closeSettings();
      island.collapse();
    }),
  ]);
}

async function init(): Promise<void> {
  // Só em `vite dev` com ?demo=...: simula o núcleo, antes de qualquer `invoke`. O bloco inteiro sai do
  // build de produção.
  let demo: { start: () => Promise<void> } | null = null;
  if (import.meta.env.DEV && new URLSearchParams(location.search).has("demo")) {
    const mod = await import("./demo.js");
    mod.installMock();
    demo = mod;
  }
  bindKeys();
  bindConfirmKeys();
  initSettings({ onToggle: render });
  island.initIsland({
    onStop: () => void cancelVoice(),
    onClickOutside: () => void hideOverlay(),
    onConfirmShown: startConfirmLock,
    onConfirmHidden: relockConfirm,
  });
  void initUpdates();
  void initAppearance((a) => island.setRestMode(a));
  try {
    await subscribe();
    island.startIsland();
    try {
      const status = await invoke<EngineStatus>("engine_status");
      // Um spark://status recebido antes desta resposta é mais recente.
      if (session.engine === null) {
        session.engine = status;
        onEngineStatus(status);
      }
    } catch (err) {
      session.engine = { state: "unavailable", model: "", detail: errorText(err) };
    }
    try {
      const voice = await invoke<VoiceStatus>("voice_status");
      if (session.voice === null) takeVoiceStatus(voice);
    } catch (err) {
      session.voiceRejected = errorText(err);
    }
  } catch (err) {
    session.engine = { state: "unavailable", model: "", detail: errorText(err) };
    island.startIsland(); // sem ouvintes, a ilha ainda precisa aparecer
  }
  render();
  if (import.meta.env.DEV && demo !== null) await demo.start();
}

void init();
