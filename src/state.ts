// Regras de sessão que não dependem de DOM nem de Tauri, separadas para serem testadas.

export type ModelEvent = { id: string; downloaded: number; total: number | null; done: boolean };

// Downloads de voz: são sequenciais, então um id novo substitui o anterior. O fim do lote (com sucesso
// ou falha) chega com id vazio.
export function applyModelEvent(models: Map<string, ModelEvent>, m: ModelEvent): void {
  if (m.done) {
    if (m.id === "") models.clear();
    else models.delete(m.id);
    return;
  }
  if (!models.has(m.id)) models.clear();
  models.set(m.id, m);
}

// O que o usuário lê no lugar do id do modelo.
const MODEL_NAMES: Record<string, string> = {
  "kws-en": "ativação",
  vad: "detecção de fala",
  "asr-pt": "transcrição",
  "tts-pt": "Faber",
  "tts-pt-cadu": "Cadu",
  "tts-pt-jeff": "Jeff",
};

export function modelName(id: string): string {
  return MODEL_NAMES[id] ?? id;
}

// Um voice-turn só é adotado se for mais novo que tudo o que já foi adotado ou encerrado.
export function isNewTurn(turnId: number, floorTurnId: number): boolean {
  return turnId > floorTurnId;
}

// ---- confirmação ----

// Os ids crescem: um pedido até o maior já encerrado é duplicata atrasada.
export function isStaleConfirm(id: number, maxEndedId: number): boolean {
  return id <= maxEndedId;
}

// Reenvio do mesmo pedido de confirmação: o prazo pode encurtar, nunca aumentar.
export function reconcileDeadline(deadline: number, now: number, expiraMs: number): number {
  return Math.min(deadline, now + expiraMs);
}

// ---- indicador ----

export type ProviderId = "claude" | "codex" | "opencode" | "antigravity" | "openrouter";
export type EngineState = "starting" | "ready" | "busy" | "error" | "unavailable";
export type EngineStatus = {
  provider?: ProviderId;
  provider_name?: string;
  state: EngineState;
  model: string;
  detail: string | null;
  warning?: string | null;
};

const PROVIDER_NAMES: Record<ProviderId, string> = {
  claude: "Claude Code",
  codex: "Codex",
  opencode: "OpenCode",
  antigravity: "Antigravity",
  openrouter: "OpenRouter",
};

// Nome curto do motor e modelo para o rodapé do menu lateral.
export function engineLabel(status: EngineStatus | null): string {
  if (status === null) return "";
  const name = status.provider_name?.trim() || (status.provider ? PROVIDER_NAMES[status.provider] : "");
  const model = status.model.trim();
  if (name !== "" && model !== "") return `${name} · ${model}`;
  return name || model;
}

// Destino citado nos avisos de privacidade (visão, memória, histórico), conforme o motor em uso.
export function engineDestination(provider?: ProviderId, providerName?: string): string {
  if (provider === "openrouter") return "o OpenRouter";
  const name = providerName?.trim() || (provider ? PROVIDER_NAMES[provider] : "") || "Claude Code";
  return `o serviço de IA do ${name}`;
}

// ---- modelos do motor ----

export type ModelInfo = { id: string; name: string; detail: string | null };
export type ModelChoice = { id: string; name: string; detail: string | null; synthetic?: "default" | "saved" };

function foldText(s: string): string {
  return s.normalize("NFD").replace(/[\u0300-\u036f]/g, "").toLowerCase();
}

// Monta a lista do seletor: "Padrão do motor", modelo salvo fora da lista (se houver) e os modelos do provedor.
export function buildModelChoices(models: ModelInfo[], savedModel: string, filter: string): ModelChoice[] {
  const query = foldText(filter.trim());
  const matches = (...parts: (string | null)[]): boolean =>
    query === "" || parts.some((p) => p !== null && foldText(p).includes(query));

  const out: ModelChoice[] = [];
  if (matches("Padrão do motor")) {
    out.push({ id: "", name: "Padrão do motor", detail: null, synthetic: "default" });
  }
  const saved = savedModel.trim();
  if (saved !== "" && !models.some((m) => m.id === saved) && matches(saved, "Modelo salvo fora da lista")) {
    out.push({ id: saved, name: saved, detail: "Modelo salvo fora da lista", synthetic: "saved" });
  }
  for (const m of models) {
    if (matches(m.name, m.id, m.detail)) out.push(m);
  }
  return out;
}

export type VoiceState = "loading" | "idle" | "listening" | "transcribing" | "speaking" | "off" | "error";
// `conversation`: há sessão de voz em andamento, mesmo em "idle" (esperando o modelo ou na pausa).
// `error_source`: com `state: "error"`, de onde veio ("output" = saída de áudio, "input" = microfone).
export type VoiceStatus = {
  state: VoiceState;
  detail: string | null;
  conversation?: boolean;
  error_source?: "input" | "output" | null;
};

export type Kind =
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

export interface Indicator {
  kind: Kind;
  label: string;
  title: string;
}

export interface IndicatorInput {
  errorMsg: string | null;
  confirm: boolean;
  engine: EngineStatus | null;
  voice: VoiceStatus;
  turnActive: boolean;
  tool: string | null;
  voiceNotice: boolean; // o erro de voz ainda é um aviso novo (senão é só indisponibilidade)
}

function ind(kind: Kind, label: string, title = ""): Indicator {
  return { kind, label, title };
}

const TOOL_LABELS: Record<string, string> = {
  ver_tela: "vendo a sua tela",
  lembrar: "guardando na memória",
  esquecer: "apagando da memória",
  buscar_conversas: "procurando nas conversas",
};

// Prioridade: erro novo > ouvindo > transcrevendo > motor fora > aviso de voz > confirmação > ferramenta >
// pensando > falando > voz indisponível > pronto. `skipVoiceError`: o que se veria sem o erro de voz.
export function indicator(s: IndicatorInput, skipVoiceError = false): Indicator {
  const e = s.engine;
  const v = s.voice;
  const voiceError = v.state === "error" && !skipVoiceError ? ind("error", "erro", v.detail ?? "") : null;
  if (s.errorMsg !== null) return ind("error", "erro", s.errorMsg);
  if (!s.confirm && v.state === "listening") return ind("listening", "ouvindo");
  if (!s.confirm && v.state === "transcribing") return ind("transcribing", "transcrevendo");
  if (e?.state === "unavailable") return ind("unavailable", e.detail ?? "indisponível", e.detail ?? "");
  if (e?.state === "error") return ind("error", "erro", e.detail ?? "");
  if (voiceError !== null && s.voiceNotice) return voiceError;
  if (s.confirm) return ind("confirm", "aguardando confirmação");
  if (s.turnActive) {
    if (s.tool !== null) return ind("tool", TOOL_LABELS[s.tool] ?? `usando ferramenta ${s.tool}`);
    return ind("thinking", "pensando");
  }
  if (v.state === "speaking") return ind("speaking", "falando");
  if (e?.state === "busy") return ind("thinking", "pensando");
  if (voiceError !== null) return voiceError;
  if (e?.state === "ready" && e.warning) return ind("unavailable", "sem ferramentas", e.warning);
  if (e?.state === "ready") return ind("ready", "pronto");
  return ind("starting", "iniciando");
}

// O motivo escrito na cápsula e no peek.
export function indicatorReason(i: Indicator): string {
  return i.kind === "error" || i.kind === "unavailable" ? i.title || i.label : "";
}

/**
 * Perda da saída de áudio sem ninguém usando o Spark (o monitor descansou): não abre a cápsula. Qualquer
 * outro erro aparece, inclusive microfone e origem desconhecida, e os da carga.
 */
export function isIdleOutputError(
  source: VoiceStatus["error_source"],
  previous: VoiceState | undefined,
  inUse: boolean,
): boolean {
  return source === "output" && previous !== undefined && previous !== "loading" && !inUse;
}

// Chave do erro transitório: a mesma mensagem numa nova ocorrência ganha outros 6 s.
export function errorKey(seq: number, text: string): string {
  return `${seq}:${text}`;
}

// ---- memória ----

export type MemoryEvent = { kind: "saved" | "forgotten"; text: string };

export function memoryNote(e: MemoryEvent): string {
  return `${e.kind === "saved" ? "Guardado na memória" : "Apagado da memória"}: ${e.text}`;
}

// ---- gravações das configurações ----

export type Write<S> = { field: keyof S; patch: Partial<S> };

// Uma gravação nova do mesmo campo substitui a que ainda esperava. `first`: passa na frente das outras.
export function queueWrite<S, W extends Write<S>>(queue: W[], write: W, first: boolean): W[] {
  const rest = queue.filter((w) => w.field !== write.field);
  return first ? [write, ...rest] : [...rest, write];
}

// O que a tela mostra: o confirmado pelo núcleo mais o que ainda está a caminho, em ordem.
export function withPending<S>(confirmed: S, writes: Write<S>[]): S {
  return writes.reduce<S>((s, w) => ({ ...s, ...w.patch }), confirmed);
}

// Uma leitura só vale se nada foi gravado desde que ela foi pedida (inclusive durante a espera da fila).
export function isFreshRead(genAtRequest: number, genNow: number): boolean {
  return genAtRequest === genNow;
}

// ---- aparência ----

// O que fazer com a leitura inicial: aplicar, só guardar como valor do núcleo, ou descartar.
export function initialRead(edited: boolean, saved: boolean, saving: boolean): "apply" | "remember" | "ignore" {
  if (saved) return "ignore";
  return edited && saving ? "remember" : "apply";
}

// ---- captura de atalho (página Atalhos) ----

export type HotkeyInput = Pick<KeyboardEvent, "key" | "code" | "keyCode" | "ctrlKey" | "altKey" | "shiftKey" | "metaKey">;

// Combinação apertada, no formato do núcleo ("control+alt+KeyK"); null = só modificadores até agora.
// Letras e números saem de keyCode (o código do Windows, que respeita o layout do teclado); `code` é a posição
// física, e num teclado AZERTY trocaria A por Q. Quem decide se a combinação vale é o núcleo.
export function hotkeyFromEvent(e: HotkeyInput): string | null {
  if (["Control", "Alt", "AltGraph", "Shift", "Meta"].includes(e.key)) return null;
  let key = e.code;
  if (e.keyCode >= 65 && e.keyCode <= 90) key = `Key${String.fromCharCode(e.keyCode)}`;
  else if (e.keyCode >= 48 && e.keyCode <= 57) key = `Digit${String.fromCharCode(e.keyCode)}`;
  const mods = [e.ctrlKey && "control", e.altKey && "alt", e.shiftKey && "shift", e.metaKey && "super"];
  return [...mods.filter((m) => m !== false), key].join("+");
}
