import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

// Contrato com o núcleo: ver docs/ARCHITECTURE.md.
type EngineState = "starting" | "ready" | "busy" | "error" | "unavailable";
type EngineStatus = { state: EngineState; model: string; detail: string | null };

type VoiceState = "loading" | "idle" | "listening" | "transcribing" | "speaking" | "off" | "error";
type VoiceStatus = { state: VoiceState; detail: string | null };

type DeltaEvent = { turn_id: number; text: string };
type ToolEvent = { turn_id: number; name: string };
type DoneEvent = { turn_id: number; text: string; duration_ms: number };
type ErrorEvent = { turn_id: number | null; message: string };
type VoiceLevelEvent = { level: number };
type VoiceTurnEvent = { turn_id: number; text: string };
type ModelEvent = { id: string; downloaded: number; total: number | null; done: boolean };

type Kind =
  | "starting"
  | "ready"
  | "thinking"
  | "tool"
  | "error"
  | "unavailable"
  | "listening"
  | "transcribing"
  | "speaking";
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
const speakerEl = el<HTMLElement>("speaker");
const stopBtn = el<HTMLButtonElement>("voice-stop");
const downloadEl = el<HTMLElement>("download");
const downloadText = el<HTMLElement>("download-text");
const downloadBar = el<HTMLElement>("download-bar");
const downloadFill = el<HTMLElement>("download-fill");
const modelEl = el<HTMLElement>("model");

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
}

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

// Prioridade: erro > ouvindo > transcrevendo > ferramenta > pensando > falando > pronto.
function indicator(): Indicator {
  const e = session.engine;
  const v = voiceView();
  if (session.errorMsg !== null) return ind("error", "erro", session.errorMsg);
  if (e?.state === "unavailable") return ind("unavailable", e.detail ?? "indisponível", e.detail ?? "");
  if (e?.state === "error") return ind("error", "erro", e.detail ?? "");
  if (v.state === "error") return ind("error", "erro", v.detail ?? "");
  if (v.state === "listening") return ind("listening", "ouvindo");
  if (v.state === "transcribing") return ind("transcribing", "transcrevendo");
  if (session.turnActive) {
    if (session.tool !== null) return ind("tool", `usando ferramenta ${session.tool}`);
    return ind("thinking", "pensando");
  }
  if (v.state === "speaking") return ind("speaking", "falando");
  if (e?.state === "busy") return ind("thinking", "pensando");
  if (e?.state === "ready") return ind("ready", "pronto");
  return ind("starting", "iniciando");
}

function render(): void {
  const nearBottom = answerEl.scrollHeight - answerEl.scrollTop - answerEl.clientHeight < 48;

  const i = indicator();
  statusEl.className = `status kind-${i.kind}`;
  statusEl.title = i.title;
  statusText.textContent = i.label;
  dotsEl.hidden = !(i.kind === "thinking" || i.kind === "starting" || i.kind === "transcribing");
  speakerEl.hidden = i.kind !== "speaking";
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
      downloadFill.style.width = "";
    } else {
      const pct = Math.min(100, Math.floor((first.downloaded / first.total) * 100));
      downloadText.textContent = `Baixando voz: ${first.id} ${pct}%`;
      downloadBar.classList.remove("indeterminate");
      downloadFill.style.width = `${pct}%`;
    }
  }

  const hasTurn = session.question !== "";
  emptyEl.hidden = hasTurn;
  turnEl.hidden = !hasTurn;
  questionEl.textContent = session.question;
  responseEl.textContent = session.answer;
  responseEl.classList.toggle("streaming", session.turnActive);
  errorEl.hidden = session.errorMsg === null;
  errorEl.textContent = session.errorMsg ?? "";
  modelEl.textContent = session.engine?.model ?? "";

  if (session.turnActive && nearBottom) answerEl.scrollTop = answerEl.scrollHeight;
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
      if (e.payload.state !== "listening") smoothLevel = 0;
      if (e.payload.state !== "listening" && e.payload.state !== "speaking") cancelSent = false;
      render();
    }),

    listen<VoiceLevelEvent>("spark://voice-level", (e) => {
      const target = Math.min(1, Math.max(0, e.payload.level));
      smoothLevel = smoothLevel * 0.6 + target * 0.4;
      meterEl.style.setProperty("--level", smoothLevel.toFixed(3));
    }),

    listen<VoiceTurnEvent>("spark://voice-turn", (e) => {
      adoptVoiceTurn(e.payload.turn_id, e.payload.text);
      render();
    }),

    listen<ModelEvent>("spark://models", (e) => {
      const m = e.payload;
      if (m.done) session.models.delete(m.id);
      else session.models.set(m.id, m);
      render();
    }),

    listen<null>("spark://overlay-shown", () => {
      input.focus();
      input.select();
    }),
  ]);
}

async function init(): Promise<void> {
  bindKeys();
  try {
    await subscribe();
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
  }
  render();
  input.focus();
}

void init();
