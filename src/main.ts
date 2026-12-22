/// <reference types="vite/client" />
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { initNodal } from "./nodal-renderer.js";
import nodalSvg from "./nodal.svg?raw";
import { initAppearance } from "./appearance.js";
import { signalFromKind } from "./island.js";
import * as island from "./island-view.js";
import {
  type AudioInUse,
  closeSettings,
  initSettings,
  isSettingsOpen,
  onAudioDevice,
  toggleSettings,
} from "./settings.js";
import { initUpdates } from "./updates.js";

// Contrato com o núcleo: ver docs/ARCHITECTURE.md.
type EngineState = "starting" | "ready" | "busy" | "error" | "unavailable";
type EngineStatus = { state: EngineState; model: string; detail: string | null; warning?: string | null };

type VoiceState = "loading" | "idle" | "listening" | "transcribing" | "speaking" | "off" | "error";
type VoiceStatus = { state: VoiceState; detail: string | null };

type DeltaEvent = { turn_id: number; text: string };
type ToolEvent = { turn_id: number; name: string };
type DoneEvent = { turn_id: number; text: string; duration_ms: number };
type ErrorEvent = { turn_id: number | null; message: string };
type VoiceLevelEvent = { level: number };
type VoiceTurnEvent = { turn_id: number; text: string };
type ModelEvent = { id: string; downloaded: number; total: number | null; done: boolean };

// Confirmação de ação sensível (contrato com o núcleo, ver docs/ARCHITECTURE.md).
type ConfirmAction = "abrir_url" | "abrir_app" | "abrir_pasta" | "abrir_configuracoes" | "definir_volume";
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

type Kind =
  | "starting"
  | "ready"
  | "thinking"
  | "tool"
  | "error"
  | "unavailable"
  | "listening"
  | "transcribing"
  | "speaking"
  | "confirm";
interface Indicator {
  kind: Kind;
  label: string;
  title: string;
}

const TOOL_PREFIX_RE = /^mcp__spark__/;
const MAX_BUFFERED = 200;

function el<T extends HTMLElement>(id: string): T {
  const node = document.getElementById(id);
  if (node === null) throw new Error(`Elemento #${id} não encontrado`);
  return node as T;
}

const nodalEls = document.querySelectorAll<HTMLElement>(".nodal");
for (const mascot of nodalEls) if (mascot.firstElementChild === null) mascot.innerHTML = nodalSvg;
initNodal();

// The status indicator is the single source of truth; no independent state clock.
function renderNodal(kind: Kind, tool: string | null): void {
  const toolKind = /^(WebSearch|WebFetch)$/i.test(tool ?? "") ? "web" : "action";
  for (const mascot of nodalEls) {
    // Avoid restarting the entry/glitch animation on streamed text updates.
    if (mascot.dataset.state !== kind) mascot.dataset.state = kind;
    if (mascot.dataset.tool !== toolKind) mascot.dataset.tool = toolKind;
  }
  document.documentElement.style.setProperty("--voice-level", kind === "listening" ? smoothLevel.toFixed(3) : "0");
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
const confirmNoteEl = el<HTMLElement>("confirm-note");
const confirmBarEl = el<HTMLElement>("confirm-bar");
const confirmTimeEl = el<HTMLElement>("confirm-time");
const confirmNoBtn = el<HTMLButtonElement>("confirm-no");
const confirmOkBtn = el<HTMLButtonElement>("confirm-ok");
const confirmResultEl = el<HTMLElement>("confirm-result");
const appearanceQuickEl = el<HTMLElement>("appearance-quick");

const CONFIRM_LOCK_MS = 700; // Enter e os botões só depois disso (evita confirmar digitando em outro app)
const CONFIRM_RESULT_MS = 2000; // tempo em que a linha de resultado fica visível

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
  errorMsg: string | null;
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
  errorMsg: null,
  confirm: null,
};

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

// Último nível de áudio suavizado (0 a 1), para o medidor do microfone.
let smoothLevel = 0;

// Cancelamento já pedido nesta fase de voz: o próximo Esc fecha o overlay.
let cancelSent = false;

function errorText(err: unknown): string {
  if (typeof err === "string") return err;
  if (err instanceof Error) return err.message;
  return String(err);
}

function ind(kind: Kind, label: string, title = ""): Indicator {
  return { kind, label, title };
}

// Estado de voz efetivo: uma rejeição de comando de voz vale como "off" até chegar outro evento.
function voiceView(): VoiceStatus {
  if (session.voiceRejected !== null) return { state: "off", detail: session.voiceRejected };
  return session.voice ?? { state: "loading", detail: "Verificando voz…" };
}

function isVoiceBusy(state: VoiceState): boolean {
  return state === "listening" || state === "transcribing" || state === "speaking";
}

// Prioridade: erro > aguardando confirmação > ouvindo > transcrevendo > ferramenta > pensando > falando > pronto.
function indicator(): Indicator {
  const e = session.engine;
  const v = voiceView();
  if (session.errorMsg !== null) return ind("error", "erro", session.errorMsg);
  if (e?.state === "unavailable") return ind("unavailable", e.detail ?? "indisponível", e.detail ?? "");
  if (e?.state === "error") return ind("error", "erro", e.detail ?? "");
  if (v.state === "error") return ind("error", "erro", v.detail ?? "");
  if (session.confirm !== null) return ind("confirm", "aguardando confirmação");
  if (v.state === "listening") return ind("listening", "ouvindo");
  if (v.state === "transcribing") return ind("transcribing", "transcrevendo");
  if (session.turnActive) {
    if (session.tool !== null) return ind("tool", session.tool === "ver_tela" ? "vendo a sua tela" : `usando ferramenta ${session.tool}`);
    return ind("thinking", "pensando");
  }
  if (v.state === "speaking") return ind("speaking", "falando");
  if (e?.state === "busy") return ind("thinking", "pensando");
  if (e?.state === "ready" && e.warning) return ind("unavailable", "sem ferramentas", e.warning);
  if (e?.state === "ready") return ind("ready", "pronto");
  return ind("starting", "iniciando");
}

function render(): void {
  const nearBottom = answerEl.scrollHeight - answerEl.scrollTop - answerEl.clientHeight < 48;

  const i = indicator();
  renderNodal(i.kind, session.tool);
  statusEl.className = `status kind-${i.kind}`;
  statusEl.title = i.title;
  statusText.textContent = i.label;
  dotsEl.hidden = !(i.kind === "thinking" || i.kind === "starting" || i.kind === "transcribing");
  stopBtn.hidden = i.kind !== "speaking";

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
      downloadText.textContent = `Baixando voz: ${first.id}`;
      downloadBar.classList.add("indeterminate");
      downloadFill.style.transform = "";
    } else {
      const pct = Math.min(100, Math.floor((first.downloaded / first.total) * 100));
      downloadText.textContent = `Baixando voz: ${first.id} ${pct}%`;
      downloadBar.classList.remove("indeterminate");
      downloadFill.style.transform = `scaleX(${(pct / 100).toFixed(3)})`;
    }
  }

  // O painel de configurações substitui a área de resposta enquanto estiver aberto.
  const hasTurn = session.question !== "";
  const settingsOpen = isSettingsOpen();
  // Erro sem turno (motor ou voz) também aparece escrito, não só no rótulo de estado.
  const failed = i.kind === "error" || session.engine?.state === "unavailable";
  const problem = session.errorMsg ?? (failed ? i.title : "");
  emptyEl.hidden = hasTurn || problem !== "" || settingsOpen;
  turnEl.hidden = (!hasTurn && problem === "") || settingsOpen;
  questionEl.hidden = !hasTurn;
  questionEl.textContent = session.question;
  responseEl.textContent = session.answer;
  responseEl.classList.toggle("streaming", session.turnActive);
  errorEl.hidden = problem === "";
  errorEl.textContent = problem;
  modelEl.textContent = session.engine?.model ?? "";

  renderConfirm();

  appearanceQuickEl.classList.toggle("compact", hasTurn);
  if (session.turnActive && nearBottom) answerEl.scrollTop = answerEl.scrollHeight;
  syncIsland(i, first);
}

// Entrega à ilha o que ela mostra em `active` e `peek` e o que decide a forma.
function syncIsland(i: Indicator, download: ModelEvent | undefined): void {
  const signal = signalFromKind(i.kind, download !== undefined);
  const errorText = signal === "error" ? i.title || i.label : "";
  let downloadPct: number | null = null;
  if (download !== undefined && download.total !== null && download.total > 0) {
    downloadPct = Math.min(100, Math.floor((download.downloaded / download.total) * 100));
  }
  island.setContent({
    kind: i.kind,
    label: i.label,
    question: session.question,
    answer: session.answer,
    canStop: isVoiceBusy(voiceView().state),
    downloadPct,
    errorText,
  });
  island.setConfirm(session.confirm !== null || !confirmResultEl.hidden);
  island.setSignal(signal, errorText);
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
    session.errorMsg = "Aguarde a resposta atual terminar.";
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
  session.tool = null;
  session.turnActive = true;
  session.turnId = null;
  session.errorMsg = null;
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
    session.errorMsg = errorText(err);
    if (input.value === "") input.value = text;
  }
  render();
}

// Adota um turno iniciado pelo núcleo por voz, sem esperar invoke: a pergunta é o texto transcrito.
function adoptVoiceTurn(turnId: number, text: string): void {
  if (turnId < floorTurnId) return; // turno mais antigo que o atual
  if (turnId === floorTurnId && session.turnActive && session.turnId === turnId) return; // duplicado

  closeSettings(); // um turno por voz começando mostra a conversa
  ++generation;
  const pendingEvents = buffered;
  buffered = [];
  session.turnId = turnId;
  floorTurnId = turnId;
  session.turnActive = true;
  session.question = text;
  session.answer = "";
  session.tool = null;
  session.errorMsg = null;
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
    session.errorMsg = null;
  } catch (err) {
    session.errorMsg = errorText(err);
  }
  render();
}

async function hideOverlay(): Promise<void> {
  try {
    await invoke("hide_overlay");
    closeSettings();
    island.collapse();
  } catch (err) {
    session.errorMsg = errorText(err);
    render();
  }
}

async function cancelVoice(): Promise<void> {
  cancelSent = true;
  try {
    await invoke("voice_cancel");
  } catch (err) {
    session.errorMsg = errorText(err);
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
  confirmUnlockTimer = window.setTimeout(() => {
    confirmUnlockTimer = undefined;
    if (session.confirm !== pending) return;
    pending.unlocked = true;
    render();
    // O foco só pode ir para Cancelar agora: o botão fica desabilitado até a janela de 700 ms acabar.
    if (!pending.sent) confirmNoBtn.focus();
  }, CONFIRM_LOCK_MS);
  render();
}

// Confirm-end com o mesmo id esconde o cartão; id diferente é ignorado.
function closeConfirm(id: number, aprovado: boolean, motivo: ConfirmEndEvent["motivo"]): void {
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
      if (e.key === "Escape") {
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
  window.addEventListener("blur", () => {
    enterHeld = false;
  });
  document.addEventListener("visibilitychange", () => {
    enterHeld = false;
  });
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

  micBtn.addEventListener("click", () => void onMicClick());
  stopBtn.addEventListener("click", () => void cancelVoice());
}

async function subscribe(): Promise<void> {
  await Promise.all([
    listen<EngineStatus>("spark://status", (e) => {
      session.engine = e.payload;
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
        session.errorMsg = p.message;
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
      session.voice = e.payload;
      session.voiceRejected = null;
      if (isVoiceBusy(e.payload.state)) closeSettings(); // voz começando mostra a conversa
      if (e.payload.state !== "listening") {
        smoothLevel = 0;
        island.resetLevels();
      }
      if (e.payload.state !== "listening" && e.payload.state !== "speaking") cancelSent = false;
      render();
    }),

    listen<VoiceLevelEvent>("spark://voice-level", (e) => {
      const target = Number.isFinite(e.payload.level) ? Math.min(1, Math.max(0, e.payload.level)) : 0;
      smoothLevel = smoothLevel * 0.6 + target * 0.4;
      meterEl.style.setProperty("--level", smoothLevel.toFixed(3));
      if (voiceView().state === "listening") island.pushLevel(smoothLevel);
      if (voiceView().state === "listening") {
        document.documentElement.style.setProperty("--voice-level", smoothLevel.toFixed(3));
      }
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

    listen<ModelEvent>("spark://models", (e) => {
      const m = e.payload;
      if (m.done) session.models.delete(m.id);
      else session.models.set(m.id, m);
      render();
    }),

    listen<AudioInUse>("spark://audio-device", (e) => {
      onAudioDevice(e.payload);
    }),

    listen<{ reason: "text" | "voice" | "confirm" } | null>("spark://overlay-shown", (e) => {
      const reason = e.payload?.reason ?? "text";
      if (reason === "text") island.setPanelOpen(true, true);
      else if (reason === "voice") island.pulse();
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
  });
  void initUpdates();
  void initAppearance((a) => island.setRestMode(a));
  try {
    await subscribe();
    island.startIsland();
    try {
      const status = await invoke<EngineStatus>("engine_status");
      // Um spark://status recebido antes desta resposta é mais recente.
      if (session.engine === null) session.engine = status;
    } catch (err) {
      session.engine = { state: "unavailable", model: "", detail: errorText(err) };
    }
    try {
      const voice = await invoke<VoiceStatus>("voice_status");
      if (session.voice === null) session.voice = voice;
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
