// Só desenvolvimento (import.meta.env.DEV): simula o núcleo e abre cada forma pela URL.
// Exemplos: /?demo=listening   /?demo=panel&bg=light   /?demo=settings-audio   /?demo=rest&rest=line
// Sequências com verificação (resultado em window.__seq): /?demo=seq-download, seq-settings, seq-confirm,
// seq-transition, seq-error, seq-duplicates, seq-idle-error, seq-privacy, seq-persistent, seq-appearance,
// seq-clip, seq-card, seq-source, seq-side, seq-hotkey, seq-memory, seq-engine. `maxh=400` simula uma área útil baixa.
// Este módulo só é importado dentro de `if (import.meta.env.DEV)` em main.ts e não entra no build.
import type { Appearance, RestMode } from "./island.js";
import * as island from "./island-view.js";
import { closeSettings, openSettings, selectPage, type PageId } from "./settings.js";

type Handler = (args: Record<string, unknown>) => unknown;
type Win = Window & {
  __TAURI_INTERNALS__?: unknown;
  __TAURI_EVENT_PLUGIN_INTERNALS__?: unknown;
  __layoutLog?: {
    shape: string;
    width: number;
    height: number;
    confirmId: number | null;
    applied: boolean;
    t: number;
  }[];
  __demoLog?: string[];
  __demoDone?: boolean;
  __seq?: { name: string; ok: boolean; extra: string }[];
  __emit?: (event: string, payload: unknown) => void;
  __calls?: { cmd: string; args: unknown }[];
};

const w = window as Win;
const params = new URLSearchParams(location.search);
const callbacks = new Map<number, (e: { event: string; id: number; payload: unknown }) => void>();
const listeners = new Map<string, number[]>();
let counter = 0;

let appearance: Appearance = {
  theme: (params.get("theme") as Appearance["theme"] | null) ?? "dark",
  rest_mode: (params.get("rest") as RestMode | null) ?? "capsule",
  mascot_opacity: Number(params.get("opacity") ?? "0.45"),
  hide_in_fullscreen: true,
};
let settings = {
  output_device: null as string | null,
  input_device: null as string | null,
  wake_display: true,
  screen_vision: false,
  memory: true,
  history: false,
  auto_update_check: true,
  auto_update_install: false,
};

let voiceOptions = [
  { id: "tts-pt", name: "Faber", description: "Masculina. A voz padrão do Spark.", size_mb: 67, installed: true, current: true },
  { id: "tts-pt-cadu", name: "Cadu", description: "Masculina.", size_mb: 67, installed: true, current: false },
  { id: "tts-pt-jeff", name: "Jeff", description: "Masculina.", size_mb: 67, installed: false, current: false },
];

type DemoProviderId = "claude" | "codex" | "opencode" | "antigravity" | "openrouter";
type DemoEngineProvider = {
  id: DemoProviderId;
  name: string;
  kind: "cli" | "api";
  available: boolean;
  detail: string | null;
  model: string;
};

const OPENROUTER_NO_KEY = "Adicione uma chave do OpenRouter para usar este motor.";
const openRouterReadyParam = params.get("openrouter") === "1";

let engineCurrent: DemoProviderId = openRouterReadyParam ? "openrouter" : "claude";
let engineProviders: DemoEngineProvider[] = [
  { id: "claude", name: "Claude Code", kind: "cli", available: true, detail: null, model: "haiku" },
  { id: "codex", name: "Codex", kind: "cli", available: false, detail: "Codex não encontrado no computador.", model: "" },
  { id: "opencode", name: "OpenCode", kind: "cli", available: true, detail: null, model: "" },
  { id: "antigravity", name: "Antigravity", kind: "cli", available: true, detail: null, model: "modelo-antigo-fora-da-lista" },
  {
    id: "openrouter",
    name: "OpenRouter",
    kind: "api",
    available: openRouterReadyParam,
    detail: openRouterReadyParam ? null : OPENROUTER_NO_KEY,
    model: openRouterReadyParam ? "openrouter/auto" : "",
  },
];

const openRouterCatalog = [
  { id: "openrouter/auto", name: "Auto (OpenRouter)", detail: "Escolhe o melhor modelo automaticamente" },
  { id: "anthropic/claude-sonnet-4", name: "Claude Sonnet 4", detail: "Anthropic" },
  { id: "anthropic/claude-haiku-4.5", name: "Claude Haiku 4.5", detail: "Anthropic" },
  { id: "openai/gpt-4.1-mini", name: "GPT-4.1 Mini", detail: "OpenAI" },
  { id: "google/gemini-2.5-flash", name: "Gemini 2.5 Flash", detail: "Google" },
  ...Array.from({ length: 245 }, (_, i) => {
    const vendors = ["openai", "anthropic", "google", "meta-llama", "mistralai", "deepseek", "qwen"];
    const v = vendors[i % vendors.length];
    return {
      id: `${v}/modelo-catalogo-${String(i + 1).padStart(3, "0")}`,
      name: `${v.toUpperCase()} Modelo ${i + 1}`,
      detail: i % 3 === 0 ? "Rápido" : null,
    };
  }),
];

const engineCatalog: Record<DemoProviderId, { id: string; name: string; detail: string | null }[]> = {
  claude: [
    { id: "haiku", name: "Claude Haiku", detail: "Rápido, padrão do Spark" },
    { id: "sonnet", name: "Claude Sonnet", detail: "Equilibrado" },
    { id: "opus", name: "Claude Opus", detail: "Mais capaz" },
  ],
  codex: [
    { id: "gpt-5-codex", name: "GPT-5 Codex", detail: null },
  ],
  opencode: [
    { id: "opencode/big-pickle", name: "Big Pickle", detail: "Gratuito" },
    { id: "anthropic/claude-sonnet-4", name: "Claude Sonnet 4", detail: null },
    { id: "openai/gpt-4.1", name: "GPT-4.1", detail: null },
  ],
  antigravity: [
    { id: "gemini-2.5-pro", name: "Gemini 2.5 Pro", detail: null },
    { id: "gemini-2.5-flash", name: "Gemini 2.5 Flash", detail: null },
  ],
  openrouter: openRouterCatalog,
};

function currentEngineStatus(): {
  provider: DemoProviderId;
  provider_name: string;
  state: "ready" | "unavailable";
  model: string;
  detail: string | null;
} {
  const cur = engineProviders.find((p) => p.id === engineCurrent) ?? engineProviders[0];
  return {
    provider: cur.id,
    provider_name: cur.name,
    state: cur.available ? "ready" : "unavailable",
    model: cur.model,
    detail: cur.available ? null : cur.detail,
  };
}

function engineOptionsSnapshot(): { current: DemoProviderId; providers: DemoEngineProvider[] } {
  return { current: engineCurrent, providers: engineProviders.map((p) => ({ ...p })) };
}

let historyCount = 128;
let facts = [
  { id: 1, text: "Prefere respostas curtas e diretas.", created: "20/12/2026" },
  { id: 2, text: "Trabalha num assistente de voz em Rust chamado Spark.", created: "21/12/2026" },
  { id: 4, text: "Faz reunião de equipe toda segunda-feira às nove.", created: "22/12/2026" },
];

let hotkey = { label: "Ctrl+Espaço", is_default: true, registered: params.get("hotkey") !== "taken" };

const withUpdate = params.get("update") === "1";
const updateStatus = {
  current: "0.1.5",
  phase: withUpdate ? "available" : "idle",
  version: withUpdate ? "0.2.0" : null,
  notes: null,
  banner: withUpdate,
  waiting: false,
  downloaded: 0,
  total: null,
  up_to_date: !withUpdate,
  message: null,
};

let pendingConfirm: number | null = null; // como o núcleo: só aplica o cartão do pedido pendente
const held = new Map<string, (() => void)[]>(); // comandos segurados: a resposta só sai em release()
const delays = new Map<string, number>(); // atraso, em ms, da resposta de um comando
const failures = new Set<string>(); // comandos que falham
let refusals = 0; // próximos recortes de cartão recusados (applied=false)
let areaH: number | null = null; // área útil informada no lugar de `maxh`
let areaW: number | null = null; // idem para `maxw`
let originY: string | null = null; // canto informado no lugar de `oy`
let clipLimit = { w: Infinity, h: Infinity }; // recorte de cartão maior que isto é recusado...
let limitRefusals = 0; // ...este número de vezes

function hold(cmd: string): void {
  held.set(cmd, []);
}

function release(cmd: string): void {
  const waiting = held.get(cmd) ?? [];
  held.delete(cmd);
  for (const go of waiting) go();
}

function emit(event: string, payload: unknown): void {
  if (event === "spark://confirm") pendingConfirm = (payload as { id: number }).id;
  if (event === "spark://confirm-end" && (payload as { id: number }).id === pendingConfirm) pendingConfirm = null;
  for (const id of listeners.get(event) ?? []) callbacks.get(id)?.({ event, id, payload });
}

const commands: Record<string, Handler> = {
  engine_status: () => currentEngineStatus(),
  engine_options: () => engineOptionsSnapshot(),
  engine_models: (a) => {
    const provider = a.provider as DemoProviderId;
    if (!(provider in engineCatalog)) throw "Motor desconhecido.";
    return engineCatalog[provider].map((m) => ({ ...m }));
  },
  set_engine: (a) => {
    const provider = a.provider as DemoProviderId;
    const model = String(a.model ?? "").trim();
    const target = engineProviders.find((p) => p.id === provider);
    if (target === undefined) throw "Motor desconhecido.";
    if (!target.available) throw target.detail ?? "Motor indisponível.";
    engineCurrent = provider;
    engineProviders = engineProviders.map((p) => (p.id === provider ? { ...p, model } : p));
    window.setTimeout(() => emit("spark://status", currentEngineStatus()), 0);
    return engineOptionsSnapshot();
  },
  set_api_key: (a) => {
    const provider = a.provider as DemoProviderId;
    if (provider !== "openrouter") throw "Este motor não usa chave de API.";
    const key = a.key as string | null;
    if (key !== null) {
      if (key.trim() === "" || key === "chave-invalida") throw "O OpenRouter não aceitou a chave.";
      engineProviders = engineProviders.map((p) => (p.id === "openrouter" ? { ...p, available: true, detail: null } : p));
    } else {
      engineProviders = engineProviders.map((p) =>
        p.id === "openrouter" ? { ...p, available: false, detail: OPENROUTER_NO_KEY } : p,
      );
    }
    if (engineCurrent === "openrouter") {
      window.setTimeout(() => emit("spark://status", currentEngineStatus()), 0);
    }
    return engineOptionsSnapshot();
  },
  voice_status: () => ({ state: "idle", detail: null, conversation: false, error_source: null }),
  get_appearance: () => appearance,
  set_appearance: (a) => {
    appearance = a.appearance as Appearance;
    window.setTimeout(() => emit("spark://appearance", appearance), 0);
    return null;
  },
  island_layout: (a) => {
    // Regra do núcleo (layout_allowed): o cartão só vale para o pedido pendente; o resto, sem pendência.
    let applied = a.shape === "confirm" ? (a.confirmId ?? null) === pendingConfirm : pendingConfirm === null;
    if (a.shape === "confirm" && a.confirmId !== null && refusals > 0) {
      refusals--;
      applied = false; // como o Windows recusando o recorte
    }
    const over = Number(a.width) > clipLimit.w || Number(a.height) > clipLimit.h;
    if (a.shape === "confirm" && over && limitRefusals > 0) {
      limitRefusals--;
      applied = false;
    }
    (w.__layoutLog ??= []).push({
      shape: String(a.shape),
      width: Number(a.width),
      height: Number(a.height),
      confirmId: (a.confirmId as number | null) ?? null,
      applied,
      t: Math.round(performance.now()),
    });
    return {
      origin_x: params.get("ox") ?? "center",
      origin_y: originY ?? params.get("oy") ?? "top",
      applied,
      max_width: areaW ?? Number(params.get("maxw") ?? "752"),
      max_height: areaH ?? Number(params.get("maxh") ?? "480"),
    };
  },
  island_open: () => null,
  island_drag: () => {
    (w.__demoLog ??= []).push("island_drag");
    return null;
  },
  hide_overlay: () => {
    window.setTimeout(() => emit("spark://island-rest", null), 0);
    return null;
  },
  audio_devices: () => ({
    outputs: [
      { id: "o1", label: "Alto-falantes (Realtek Audio)", is_default: true },
      { id: "o2", label: "Fones de ouvido (USB)", is_default: false },
    ],
    inputs: [
      { id: "i1", label: "Microfone (Realtek Audio)", is_default: true },
      { id: "i2", label: "Headset (USB)", is_default: false },
    ],
  }),
  get_settings: () => ({ ...settings }),
  set_settings: (a) => {
    settings = { ...settings, ...(a.settings as Partial<typeof settings>) }; // objeto parcial
    return null;
  },
  audio_in_use: () => ({ output: "Alto-falantes (Realtek Audio)", input: "Microfone (Realtek Audio)" }),
  set_update_options: () => null,
  test_output: () => null,
  voice_options: () => voiceOptions.map((v) => ({ ...v })),
  set_voice: (a) => {
    voiceOptions = voiceOptions.map((v) => ({ ...v, current: v.id === a.id, installed: v.installed || v.id === a.id }));
    return null;
  },
  history_info: () => ({ count: historyCount, since: historyCount > 0 ? "03/12/2026" : null }),
  history_clear: () => {
    historyCount = 0;
    return null;
  },
  memory_list: () => facts.map((f) => ({ ...f })),
  memory_forget: (a) => {
    facts = facts.filter((f) => f.id !== a.id);
    return null;
  },
  memory_clear: () => {
    facts = [];
    return null;
  },
  hotkey_status: () => ({ ...hotkey }),
  hotkey_capture: () => null,
  set_hotkey: (a) => {
    const text = a.hotkey as string | null;
    if (text === "control+KeyC") throw "Ctrl+C já tem uso em quase todos os programas. Escolha outra."; // como o núcleo
    hotkey = { label: text ?? "Ctrl+Espaço", is_default: text === null, registered: true };
    return { ...hotkey };
  },
  update_status: () => updateStatus,
  update_check: () => ({ ...updateStatus, up_to_date: true }),
  update_dismiss: () => ({ ...updateStatus, banner: false }),
  update_install: () => ({ ...updateStatus, phase: "downloading", downloaded: 4, total: 10 }),
  ask: () => 1,
  voice_listen: () => null,
  voice_cancel: () => null,
  reset_conversation: () => null,
  confirm_action: (a) => {
    window.setTimeout(() => emit("spark://confirm-end", { id: a.id, aprovado: a.aprovado, motivo: "usuario" }), 0);
    return null;
  },
};

export function installMock(): void {
  w.__TAURI_INTERNALS__ = {
    transformCallback(cb: (e: { event: string; id: number; payload: unknown }) => void): number {
      const id = ++counter;
      callbacks.set(id, cb);
      return id;
    },
    unregisterCallback(id: number): void {
      callbacks.delete(id);
    },
    metadata: { currentWindow: { label: "overlay" }, currentWebview: { label: "overlay" } },
    async invoke(cmd: string, args: Record<string, unknown> = {}): Promise<unknown> {
      if (cmd === "plugin:event|listen") {
        const ev = String(args.event);
        listeners.set(ev, [...(listeners.get(ev) ?? []), Number(args.handler)]);
        return ++counter;
      }
      if (cmd.startsWith("plugin:event|")) return null;
      (w.__calls ??= []).push({ cmd, args: structuredClone(args) });
      const h = commands[cmd];
      if (h === undefined) {
        console.warn("demo: comando sem simulação:", cmd);
        return null;
      }
      if (failures.has(cmd)) throw new Error(`falha simulada em ${cmd}`);
      const result = h(args); // o valor é o do momento do pedido, como numa resposta lenta
      const queue = held.get(cmd);
      if (queue !== undefined) await new Promise<void>((resolve) => queue.push(resolve));
      const wait = delays.get(cmd);
      if (wait !== undefined) await sleep(wait);
      return result;
    },
  };
  w.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener(): void {} };
  if (params.get("demo") === "seq-appearance") hold("get_appearance");
  w.__emit = emit; // para testar eventos do núcleo pelo console
  installBackdrop();
}

function installBackdrop(): void {
  const dark = params.get("bg") !== "light";
  const style = document.createElement("style");
  // `.zone` tem o tamanho pedido a `island_layout`: cortar nela mostra o mesmo recorte reto da janela real.
  style.textContent = `
    .zone{overflow:hidden}
    .demo-bg{position:fixed;inset:0;background:${dark ? "#15171c" : "#e6e9ef"}}
    .demo-bg .win{position:absolute;left:20px;right:20px;top:34px;bottom:20px;border-radius:10px;background:${dark ? "#20232a" : "#ffffff"};box-shadow:0 0 0 1px ${dark ? "rgba(255,255,255,.07)" : "rgba(0,0,0,.1)"}}
    .demo-bg .bar{position:absolute;left:0;right:0;top:0;height:34px;border-radius:10px 10px 0 0;background:${dark ? "#2a2d35" : "#eef1f6"}}
    .demo-bg .l{position:absolute;left:24px;height:9px;border-radius:5px;background:${dark ? "#343842" : "#dde2ea"}}
  `;
  document.head.append(style);
  const bg = document.createElement("div");
  bg.className = "demo-bg";
  let lines = '<div class="bar"></div>';
  for (let i = 0; i < 14; i++) {
    lines += `<div class="l" style="top:${56 + i * 26}px;width:${40 + ((i * 37) % 45)}%"></div>`;
  }
  bg.innerHTML = `<div class="win">${lines}</div>`;
  document.body.prepend(bg);
}

const sleep = (ms: number): Promise<void> => new Promise((r) => window.setTimeout(r, ms));

const QUESTION = "Qual é a capital da Austrália?";
const ANSWER =
  "A capital da Austrália é Camberra, e não Sydney, como muita gente imagina. A cidade foi planejada no começo do século 20 justamente para encerrar a disputa entre Sydney e Melbourne.";

async function conversation(): Promise<void> {
  emit("spark://voice-turn", { turn_id: 1, text: QUESTION });
  emit("spark://delta", { turn_id: 1, text: ANSWER });
  emit("spark://done", { turn_id: 1, text: ANSWER, duration_ms: 1800 });
  await sleep(50);
}

function startLevelPump(): void {
  let t = 0;
  window.setInterval(() => {
    t += 1;
    emit("spark://voice-level", { level: 0.15 + 0.7 * Math.abs(Math.sin(t * 0.55) * Math.cos(t * 0.21)) });
  }, 60);
}

const LONG_HOST = ["www", "wwwwwwwwmmmmmmmmwwwwwwwwmmmmmmmm", "mmmmmmmmwwwwwwwwmmmmmmmmwwwwwwww", "wwwwwwwwmmmmmmmmwwwwwwww", "exemplo"].join(".");

function confirmRequest(id: number, over: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    id,
    turn_id: 1,
    acao: "definir_volume",
    titulo: "Mudar o volume para 40%?",
    detalhe: "volume: 40",
    expira_ms: 15000,
    ...over,
  };
}

// ---- sequências da revisão ----

const $ = <T extends HTMLElement>(id: string): T => document.getElementById(id) as T;
const shapeNow = (): string => $("island").dataset.shape ?? "";

function check(name: string, ok: boolean, extra: unknown = ""): void {
  (w.__seq ??= []).push({ name, ok, extra: typeof extra === "string" ? extra : JSON.stringify(extra) });
}

const last = <T>(list: T[] | undefined): T | undefined => (list === undefined ? undefined : list[list.length - 1]);

function calls(cmd: string): Record<string, unknown>[] {
  return (w.__calls ?? []).filter((c) => c.cmd === cmd).map((c) => c.args as Record<string, unknown>);
}

const voice = (state: string, conversation = false, detail: string | null = null, source: string | null = null): void =>
  emit("spark://voice", { state, detail, conversation, error_source: source });

async function seqDownload(): Promise<void> {
  const model = (id: string, downloaded: number, done = false): void =>
    emit("spark://models", { id, downloaded, total: 100, done });
  for (const failed of [false, true]) {
    const end = failed ? "falha" : "sucesso";
    voice("loading");
    model("vad", 40);
    await sleep(100);
    model("whisper", 10);
    await sleep(100);
    check(`download (${end}): mostra o modelo atual`, $("download-text").textContent?.includes("whisper 10%") === true, $("download-text").textContent);
    model("", 0, true); // fim do lote: id vazio
    if (failed) voice("error", false, "Voz indisponível: sem conexão");
    else voice("idle");
    await sleep(2200);
    check(`download (${end}): a faixa some`, Boolean($("download").hidden));
    if (failed) {
      check("download (falha): o motivo aparece", shapeNow() === "active" && $("sig-error").textContent === "Voz indisponível: sem conexão", `${shapeNow()} ${$("sig-error").textContent}`);
      await sleep(5000);
    }
    check(`download (${end}): volta a rest`, shapeNow() === "rest", shapeNow());
  }
}

async function seqSettings(): Promise<void> {
  settings.screen_vision = true;
  hold("audio_devices"); // a enumeração demora
  emit("spark://overlay-shown", { reason: "text" });
  await sleep(200);
  openSettings("vision");
  await sleep(300);
  const box = $<HTMLInputElement>("screen-vision");
  check("visão: preferências chegam antes da enumeração", box.checked && !box.disabled);
  box.click(); // desliga
  await sleep(100);
  release("audio_devices");
  await sleep(200);
  check("visão: continua desligada após o fim da enumeração", !box.checked && !settings.screen_vision);
  $<HTMLInputElement>("wake-display").click();
  await sleep(100);
  const sent = last(calls("set_settings"))?.settings;
  check("gravação parcial: só o campo alterado", JSON.stringify(sent) === '{"wake_display":false}', sent);
  check("visão: não foi religada por outra gravação", !settings.screen_vision);
  hold("get_settings"); // leitura iniciada antes de uma gravação
  settings.screen_vision = false;
  $("audio-refresh").click();
  await sleep(100);
  box.click(); // liga enquanto a leitura antiga não voltou
  await sleep(100);
  release("get_settings");
  await sleep(200);
  check("leitura antiga descartada após gravação", box.checked && settings.screen_vision);
}

async function seqMemory(): Promise<void> {
  emit("spark://overlay-shown", { reason: "text" });
  await sleep(200);
  openSettings("memory");
  await sleep(200);
  const rows = (): HTMLButtonElement[] => Array.from($("memory-list").querySelectorAll("button"));
  const clear = $<HTMLButtonElement>("memory-clear");
  check("memória: lista os fatos", rows().length === 3 && $("memory-empty").hidden === true, rows().length);
  rows()[1].focus();
  rows()[1].click();
  await sleep(150);
  check("memória: apaga só o escolhido e mantém o foco", rows().length === 2 && facts.every((f) => f.id !== 2) && document.activeElement === rows()[1]);
  failures.add("memory_forget");
  rows()[0].click();
  await sleep(150);
  check("memória: falha aparece e a linha fica", rows().length === 2 && $("settings-feedback").className.includes("error"));
  failures.delete("memory_forget");
  clear.focus();
  clear.click();
  await sleep(50);
  check("memória: apagar tudo pede um segundo clique", rows().length === 2 && clear.textContent === "Apagar tudo mesmo?", clear.textContent);
  clear.blur();
  check("memória: sair do botão desiste", clear.textContent === "Apagar tudo", clear.textContent);
  clear.focus();
  clear.click();
  clear.click();
  await sleep(150);
  check("memória: vazia", rows().length === 0 && $("memory-empty").hidden === false && clear.disabled);
  const box = $<HTMLInputElement>("memory-on");
  box.click();
  await sleep(100);
  check("memória: desligar grava só esse campo", settings.memory === false && JSON.stringify(last(calls("set_settings"))) === '{"settings":{"memory":false}}', last(calls("set_settings")));
  const hist = $<HTMLButtonElement>("history-clear");
  check("histórico: desligado, com o que já foi guardado", $<HTMLInputElement>("history-on").checked === false && $("history-info").textContent === "128 perguntas guardadas desde 03/12/2026.", $("history-info").textContent);
  $<HTMLInputElement>("history-on").click();
  await sleep(100);
  check("histórico: ligar grava só esse campo", JSON.stringify(last(calls("set_settings"))) === '{"settings":{"history":true}}');
  hist.focus();
  hist.click();
  check("histórico: apagar pede um segundo clique", historyCount === 128 && hist.textContent === "Apagar mesmo?");
  hist.click();
  await sleep(150);
  check("histórico: apagado", historyCount === 0 && hist.disabled && $("history-info").textContent === "Nenhuma conversa guardada.");
  closeSettings();
  emit("spark://voice-turn", { turn_id: 1, text: "Lembra que eu moro em Recife" });
  emit("spark://tool", { turn_id: 1, name: "mcp__spark__lembrar" });
  await sleep(50);
  check("memória: o estado diz o que faz", $("status-text").textContent === "guardando na memória", $("status-text").textContent);
  emit("spark://memory", { kind: "saved", text: "Mora em Recife." });
  emit("spark://done", { turn_id: 1, text: "Pode deixar.", duration_ms: 900 });
  await sleep(50);
  check("memória: a conversa mostra o que foi guardado", $("memory-note").textContent === "Guardado na memória: Mora em Recife.", $("memory-note").textContent);
  emit("spark://voice-turn", { turn_id: 2, text: "Que horas são?" });
  await sleep(50);
  check("memória: o aviso some no turno seguinte", $("memory-note").hidden === true);
}

async function seqHotkey(): Promise<void> {
  emit("spark://overlay-shown", { reason: "text" });
  await sleep(200);
  openSettings("shortcuts");
  await sleep(200);
  const btn = $<HTMLButtonElement>("hotkey-change");
  const key = (type: string, init: KeyboardEventInit): boolean =>
    btn.dispatchEvent(new KeyboardEvent(type, { bubbles: true, cancelable: true, ...init }));
  const press = async (init: KeyboardEventInit): Promise<void> => {
    btn.focus();
    btn.click();
    key("keydown", { key: "Control", ctrlKey: true });
    key("keydown", init);
    key("keyup", init);
    await sleep(100);
  };
  await press({ key: "k", code: "KeyK", keyCode: 75, ctrlKey: true, altKey: true } as KeyboardEventInit);
  check("atalho: envia a combinação", last(calls("set_hotkey"))?.hotkey === "control+alt+KeyK", calls("set_hotkey"));
  check("atalho: a dica da conversa acompanha", document.querySelector("[data-hotkey]")?.textContent === hotkey.label);
  check("atalho: a captura termina", last(calls("hotkey_capture"))?.active === false);
  await press({ key: "c", code: "KeyC", keyCode: 67, ctrlKey: true } as KeyboardEventInit);
  check("atalho recusado: mostra o motivo e mantém o atual", !$("hotkey-row-status").hidden && btn.textContent === hotkey.label, btn.textContent);
  const sent = calls("set_hotkey").length;
  btn.click();
  key("keydown", { key: "Escape", code: "Escape" });
  await sleep(100);
  check("atalho: Esc cancela sem fechar a página", calls("set_hotkey").length === sent && !$("page-shortcuts").hidden && !$("settings").hidden);
  btn.click();
  emit("spark://hotkey-pressed", null);
  await sleep(100);
  check("atalho: apertar o atual mantém", calls("set_hotkey").length === sent && btn.textContent === hotkey.label);
  $("hotkey-reset").click();
  await sleep(100);
  check("atalho: restaura o padrão", hotkey.is_default && $<HTMLButtonElement>("hotkey-reset").disabled);
}

async function seqConfirm(): Promise<void> {
  for (const [label, detail] of [["mesma altura", "volume: 40"], ["altura diferente", "linha 1\nlinha 2\nlinha 3\nlinha 4"]]) {
    const a = label === "mesma altura" ? 11 : 21;
    emit("spark://confirm", confirmRequest(a));
    await sleep(1400);
    emit("spark://confirm-end", { id: a, aprovado: true, motivo: "usuario" });
    await sleep(100); // o resultado ainda está encolhendo
    emit("spark://confirm", confirmRequest(a + 1, { detalhe: detail }));
    await sleep(600);
    const sent = last(w.__layoutLog);
    const h = Math.round($("island").getBoundingClientRect().height);
    check(`A → resultado → B (${label}): B pede a própria medida`, sent?.confirmId === a + 1 && sent.applied && sent.height === h + 24, { sent, h });
    await sleep(600);
    check(`A → resultado → B (${label}): B destrava`, !$<HTMLButtonElement>("confirm-no").disabled);
    emit("spark://confirm-end", { id: a + 1, aprovado: false, motivo: "cancelado" });
    await sleep(600);
  }
}

async function seqTransition(): Promise<void> {
  // Crescimento em voo: nada é desenhado antes de o núcleo responder.
  voice("idle");
  emit("spark://voice-turn", { turn_id: 1, text: QUESTION });
  emit("spark://tool", { turn_id: 1, name: "mcp__spark__abrir_url" });
  await sleep(700);
  delays.set("island_layout", 500);
  emit("spark://confirm", confirmRequest(31));
  emit("spark://done", { turn_id: 1, text: ANSWER, duration_ms: 10 });
  await sleep(200);
  check("crescimento em voo: a forma espera o núcleo", shapeNow() === "active", shapeNow());
  await sleep(900);
  delays.delete("island_layout");
  check("crescimento em voo: cartão aplicado depois", shapeNow() === "confirm", shapeNow());
  emit("spark://confirm-end", { id: 31, aprovado: false, motivo: "cancelado" });
  await sleep(2500);

  // Redução em curso interrompida por outro sinal do mesmo tamanho.
  emit("spark://overlay-shown", { reason: "text" });
  await sleep(600);
  voice("listening");
  await sleep(100);
  w.__layoutLog = [];
  island.collapse(); // como o clique fora: painel → active
  await sleep(50);
  voice("transcribing");
  await sleep(40);
  const h = $("island").getBoundingClientRect().height;
  check("redução em curso: recorte ainda não encolheu", (w.__layoutLog?.length ?? 0) === 0 || h < 46, { h, log: w.__layoutLog });
  await sleep(700);
  check("redução em curso: encolhe no fim", last(w.__layoutLog)?.shape === "active" && last(w.__layoutLog)?.height === 62, last(w.__layoutLog));

  // Falha do IPC não fica registrada como enviada.
  voice("idle");
  await sleep(2400);
  failures.add("island_layout");
  emit("spark://overlay-shown", { reason: "text" });
  await sleep(600);
  failures.delete("island_layout");
  w.__layoutLog = [];
  emit("spark://status", { state: "ready", model: "claude-sonnet", detail: null });
  await sleep(600);
  check("falha do IPC: a próxima atualização reenvia", last(w.__layoutLog)?.shape === "panel", w.__layoutLog);
}

async function seqError(): Promise<void> {
  emit("spark://error", { turn_id: null, message: "Não entendi o áudio." });
  await sleep(6500);
  check("erro: some depois de 6 s", shapeNow() === "rest", shapeNow());
  emit("spark://overlay-shown", { reason: "voice" });
  voice("listening");
  await sleep(2200);
  check("erro antigo não esconde a escuta nova", shapeNow() === "active" && $("signal").dataset.signal === "listening", `${shapeNow()} ${$("signal").dataset.signal}`);
  voice("idle");
  await sleep(2200);
  emit("spark://error", { turn_id: null, message: "Falhou." });
  await sleep(6500);
  emit("spark://error", { turn_id: null, message: "Falhou." });
  await sleep(500);
  check("erro repetido ganha outros 6 s", shapeNow() === "active" && $("signal").dataset.signal === "error", shapeNow());
}

async function seqDuplicates(): Promise<void> {
  const ok = $<HTMLButtonElement>("confirm-ok");
  const no = $<HTMLButtonElement>("confirm-no");
  emit("spark://confirm", confirmRequest(41));
  await sleep(1500);
  no.focus();
  const before = $("confirm-time").textContent;
  emit("spark://confirm", confirmRequest(41, { expira_ms: 60000 }));
  check("reenvio do mesmo id não retrava nem move o foco", !no.disabled && !ok.disabled && document.activeElement === no);
  await sleep(300);
  check("reenvio não amplia o prazo", Number($("confirm-time").textContent?.replace(/\D/g, "")) <= Number(before?.replace(/\D/g, "")), `${before} → ${$("confirm-time").textContent}`);
  emit("spark://confirm-end", { id: 41, aprovado: true, motivo: "voz" });
  emit("spark://confirm", confirmRequest(41));
  await sleep(100);
  check("reenvio de pedido encerrado é ignorado", Boolean($("confirm-card").hidden));
  await sleep(2600);

  emit("spark://voice-turn", { turn_id: 7, text: QUESTION });
  emit("spark://done", { turn_id: 7, text: ANSWER, duration_ms: 10 });
  emit("spark://voice-turn", { turn_id: 7, text: QUESTION });
  await sleep(100);
  check("voice-turn repetido não ressuscita o turno", $("response").textContent === ANSWER && !$("response").classList.contains("streaming"));

  emit("spark://overlay-shown", { reason: "text" });
  await sleep(700);
  const input = $<HTMLInputElement>("prompt");
  input.value = "rascunho";
  input.focus();
  input.setSelectionRange(8, 8);
  emit("spark://overlay-shown", { reason: "text" });
  await sleep(500);
  check("overlay-shown repetido não seleciona o rascunho", input.selectionStart === 8 && input.selectionEnd === 8, `${input.selectionStart}-${input.selectionEnd}`);
}

async function seqIdleError(): Promise<void> {
  const lost = "Saída de áudio desconectada";
  const signalNow = (): string => $("signal").dataset.signal ?? "";
  voice("idle");
  await sleep(200);
  voice("error", false, lost, "output"); // monitor em descanso, ninguém usando
  await sleep(900);
  const restState = document.querySelector<HTMLElement>(".nodal-rest")?.dataset.state;
  check("erro sem uso: a cápsula não abre", shapeNow() === "rest" && restState !== "error", `${shapeNow()} ${restState}`);
  check("erro sem uso: fica no peek", $("peek-error").textContent === lost && !$("peek-error").hidden, $("peek-error").textContent);
  emit("spark://voice-turn", { turn_id: 1, text: QUESTION });
  await sleep(700);
  check("erro sem uso não esconde o turno", shapeNow() === "active" && signalNow() === "thinking", `${shapeNow()} ${signalNow()}`);
  emit("spark://done", { turn_id: 1, text: ANSWER, duration_ms: 10 });
  await sleep(2500);
  check("erro sem uso: volta a rest", shapeNow() === "rest", shapeNow());
  emit("spark://overlay-shown", { reason: "voice" });
  await sleep(700);
  check("chamado por voz: o erro aparece", shapeNow() === "active" && signalNow() === "error", `${shapeNow()} ${signalNow()}`);
  voice("idle");
  await sleep(2500);
  voice("speaking", true);
  await sleep(300);
  voice("error", false, lost, "output");
  await sleep(700);
  check("erro durante o uso aparece", shapeNow() === "active" && signalNow() === "error", `${shapeNow()} ${signalNow()}`);
  voice("idle");
  await sleep(2500);
  voice("loading");
  await sleep(100);
  voice("error", false, "Voz indisponível: falha ao baixar os modelos (sem rede)");
  await sleep(700);
  check("falha de download aparece", shapeNow() === "active" && signalNow() === "error", `${shapeNow()} ${signalNow()}`);
}

const vision = (): { box: HTMLInputElement; status: HTMLElement; header: HTMLElement } => ({
  box: $<HTMLInputElement>("screen-vision"),
  status: $("screen-vision-status"),
  header: $("settings-feedback"),
});

// N1 e N2: o que a tela diz sobre gravações em fila.
async function seqPrivacy(): Promise<void> {
  settings.screen_vision = true;
  emit("spark://overlay-shown", { reason: "text" });
  await sleep(300);
  openSettings("vision");
  await sleep(400);
  const { box, status, header } = vision();
  w.__calls = [];
  hold("set_settings");
  $<HTMLInputElement>("wake-display").click(); // A, lenta
  $<HTMLInputElement>("audio-output").value = "o2";
  $("audio-output").dispatchEvent(new Event("change")); // B, na fila
  box.click(); // desligar a Visão
  await sleep(100);
  check("Visão pendente diz que está desligando", status.textContent === "Desligando…" && !box.checked, status.textContent);
  release("set_settings"); // só a primeira
  hold("set_settings");
  await sleep(100);
  const second = calls("set_settings")[1]?.settings;
  check("desligar passa na frente da fila", JSON.stringify(second) === '{"screen_vision":false}', calls("set_settings"));
  check("outro campo salvo não diz Salvo com a Visão pendente", header.textContent !== "Salvo" && status.textContent === "Desligando…", header.textContent);
  failures.add("set_settings"); // B (dispositivo) já está na fila: a próxima chamada falha
  release("set_settings");
  await sleep(100);
  failures.delete("set_settings");
  await sleep(300);
  check("Visão confirmada: sem pendência e desligada", status.hidden === true && !box.checked, status.textContent);
  check("falha de outro campo fica escrita", header.classList.contains("error") && header.textContent !== "", header.textContent);
  $<HTMLInputElement>("wake-display").click();
  await sleep(200);
  check("o sucesso de um campo não cobre a falha de outro", header.classList.contains("error"), header.textContent);

  // falha ao desligar
  box.click(); // liga
  await sleep(200);
  failures.add("set_settings");
  box.click(); // desliga, e falha
  await sleep(200);
  failures.delete("set_settings");
  check("falha ao desligar: o interruptor volta", box.checked, box.checked);
  check("falha ao desligar: diz que continua ligada", status.textContent?.includes("continua ligada") === true, status.textContent);
  $<HTMLInputElement>("wake-display").click();
  selectPage("audio");
  selectPage("vision");
  await sleep(200);
  check("a falha da Visão sobrevive a outro sucesso e à troca de página", header.textContent?.includes("continua ligada") === true && status.textContent?.includes("continua ligada") === true, header.textContent);
  box.click();
  await sleep(200);
  check("desligar de novo limpa a falha", !box.checked && status.hidden === true && !header.textContent?.includes("continua"), header.textContent);

  // "Salvo" de outra origem com a Visão pendente
  $<HTMLInputElement>("audio-output").value = "o2";
  $("audio-output").dispatchEvent(new Event("change")); // limpa a falha do dispositivo, de lá de cima
  await sleep(200);
  const appear = (mode: string): void =>
    document.querySelector<HTMLInputElement>(`input[name="rest-page"][value="${mode}"]`)?.click();
  box.click(); // liga
  await sleep(2200);
  delays.set("set_appearance", 300);
  appear("line"); // Aparência começa antes
  hold("set_settings");
  box.click(); // desliga a Visão
  await sleep(700); // a Aparência termina primeiro
  check("Aparência salva não diz Salvo com a Visão pendente", header.textContent !== "Salvo" && status.textContent === "Desligando…", header.textContent);
  delays.delete("set_appearance");
  appear("capsule"); // e outra, começada depois
  await sleep(300);
  check("nem uma Aparência começada depois", header.textContent !== "Salvo", header.textContent);
  release("set_settings");
  await sleep(200);
  check("com tudo confirmado, Salvo", header.textContent === "Salvo" && status.hidden === true && !box.checked, header.textContent);

  // N2: gravação feita enquanto a leitura espera a fila
  closeSettings();
  await sleep(200);
  openSettings("updates");
  await sleep(400);
  hold("set_update_options");
  $<HTMLInputElement>("update-auto-check").click(); // A, lenta
  $("audio-refresh").click(); // leitura que espera a fila
  await sleep(100);
  $<HTMLInputElement>("update-auto-install").click(); // B, durante a espera
  release("set_update_options");
  hold("set_update_options");
  await sleep(200);
  check("leitura durante a fila não repõe o valor antigo", $<HTMLInputElement>("update-auto-install").checked, "");
  release("set_update_options");
  await sleep(200);
  w.__calls = [];
  $<HTMLInputElement>("update-auto-check").click();
  await sleep(200);
  const sent = last(calls("set_update_options"));
  check("Verificar não reenvia Instalar velho", sent?.autoInstall === true && sent.autoCheck === true, sent);
}

// N4 e N5: erro de voz persistente e motor indisponível.
async function seqPersistent(): Promise<void> {
  const signalNow = (): string => $("signal").dataset.signal ?? "";
  voice("loading");
  await sleep(100);
  voice("error", false, "Voz indisponível: falha ao baixar os modelos (sem rede)");
  await sleep(6600);
  check("depois do aviso a cápsula recolhe", shapeNow() === "rest", shapeNow());
  emit("spark://voice-turn", { turn_id: 1, text: QUESTION });
  await sleep(600);
  check("erro persistente não esconde o turno", shapeNow() === "active" && signalNow() === "thinking", `${shapeNow()} ${signalNow()}`);
  emit("spark://tool", { turn_id: 1, name: "mcp__spark__abrir_url" });
  await sleep(600);
  check("nem a ferramenta", signalNow() === "tool", signalNow());
  emit("spark://delta", { turn_id: 1, text: ANSWER });
  emit("spark://done", { turn_id: 1, text: ANSWER, duration_ms: 10 });
  await sleep(2500);
  check("depois do turno não avisa de novo", shapeNow() === "rest", `${shapeNow()} ${signalNow()}`);
  check("a indisponibilidade segue escrita no peek", $("peek-error").textContent?.includes("falha ao baixar") === true, $("peek-error").textContent);

  voice("idle");
  await sleep(200);
  voice("error", false, "Não consegui abrir o microfone.", "input"); // como na partida, sem microfone
  await sleep(700);
  check("microfone indisponível em repouso avisa", shapeNow() === "active" && signalNow() === "error", `${shapeNow()} ${signalNow()}`);
  await sleep(6000);
  check("e avisa uma vez só", shapeNow() === "rest", shapeNow());

  voice("idle");
  await sleep(200);
  emit("spark://error", { turn_id: null, message: "Falha antiga do turno." });
  await sleep(6500);
  voice("error", false, "O microfone foi desconectado.", "input");
  await sleep(700);
  check("erro antigo de turno não esconde o aviso do microfone", $("sig-error").textContent === "O microfone foi desconectado.", $("sig-error").textContent);
  const both = (): string => $("peek-error").textContent ?? "";
  check("o erro do turno continua escrito junto do de voz", both().includes("Falha antiga do turno.") && both().includes("microfone") && $("error").textContent === both(), both());
  await sleep(6000);
  check("o erro do turno não volta à cápsula depois do aviso", shapeNow() === "rest", `${shapeNow()} ${$("sig-error").textContent}`);
  voice("idle");
  await sleep(200);
  check("recuperado o microfone, a explicação do turno fica", both() === "Falha antiga do turno.", both());

  voice("idle");
  await sleep(2500);
  emit("spark://status", { state: "ready", model: "claude-sonnet", detail: null, warning: "Sem ferramentas: spark-mcp.exe não encontrado" });
  await sleep(800);
  check("aviso de ferramentas: cápsula com o texto", shapeNow() === "active" && $("sig-error").textContent?.includes("spark-mcp") === true, $("sig-error").textContent);
  await sleep(6000);
  emit("spark://voice-turn", { turn_id: 2, text: QUESTION });
  await sleep(300);
  emit("spark://done", { turn_id: 2, text: ANSWER, duration_ms: 10 });
  await sleep(2500);
  check("o mesmo aviso não reabre a cápsula depois de um turno", shapeNow() === "rest", `${shapeNow()} ${signalNow()}`);

  emit("spark://status", { state: "unavailable", model: "", detail: "Claude Code não encontrado" });
  await sleep(800);
  check("motor indisponível: motivo na cápsula", shapeNow() === "active" && $("sig-error").textContent === "Claude Code não encontrado", $("sig-error").textContent);
  check("motor indisponível: motivo no peek", $("peek-error").textContent === "Claude Code não encontrado" && !$("peek-error").hidden, $("peek-error").textContent);
}

// N6: a leitura inicial da aparência chega depois de uma edição.
async function seqAppearance(): Promise<void> {
  emit("spark://overlay-shown", { reason: "text" });
  await sleep(400);
  delays.set("set_appearance", 900);
  document.querySelector<HTMLInputElement>('input[name="rest-page"][value="mascot"]')?.click();
  await sleep(100);
  release("get_appearance"); // a leitura antiga (Cápsula) chega durante a gravação
  await sleep(1400);
  delays.delete("set_appearance");
  const checked = document.querySelector<HTMLInputElement>('input[name="rest-page"]:checked')?.value;
  check("leitura inicial atrasada não vence a edição", checked === "mascot" && $("island").dataset.rest === "mascot", `${checked} ${$("island").dataset.rest}`);
}

// R1 e R2: recorte recusado, falha do IPC e duplicata antiga.
async function seqClip(): Promise<void> {
  const ok = $<HTMLButtonElement>("confirm-ok");
  const no = $<HTMLButtonElement>("confirm-no");
  const tries = (id: number): number => (w.__layoutLog ?? []).filter((l) => l.confirmId === id).length;

  w.__layoutLog = [];
  refusals = 2;
  emit("spark://confirm", confirmRequest(51));
  await sleep(350);
  check("recorte recusado: a trava não começa", no.disabled && ok.disabled, tries(51));
  await sleep(2000);
  check("tenta de novo e, aplicado, destrava", !no.disabled && tries(51) >= 3 && document.activeElement === no, tries(51));
  emit("spark://confirm-end", { id: 51, aprovado: false, motivo: "cancelado" });
  await sleep(700);

  w.__layoutLog = [];
  w.__calls = [];
  refusals = 99;
  emit("spark://confirm", confirmRequest(52));
  await sleep(3500);
  const n = tries(52);
  await sleep(1000);
  check("recusa permanente: tentativas limitadas", n >= 2 && n <= 4 && tries(52) === n, `${n} → ${tries(52)}`);
  check("sem recorte os botões não destravam", no.disabled && ok.disabled);
  document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
  await sleep(300);
  const sent = calls("confirm_action");
  check("Esc recusa mesmo sem recorte", sent.length === 1 && sent[0].aprovado === false, sent);
  refusals = 0;
  await sleep(2600);

  failures.add("island_layout");
  emit("spark://confirm", confirmRequest(53));
  await sleep(300);
  failures.delete("island_layout");
  await sleep(2000);
  check("falha do IPC: tenta de novo e destrava", !no.disabled, no.disabled);
  emit("spark://confirm-end", { id: 53, aprovado: false, motivo: "cancelado" });
  await sleep(300);

  emit("spark://confirm", confirmRequest(54));
  await sleep(200);
  emit("spark://confirm-end", { id: 54, aprovado: false, motivo: "cancelado" });
  await sleep(200);
  emit("spark://confirm", confirmRequest(52)); // duplicata bem antiga
  await sleep(300);
  check("duplicata de pedido antigo é descartada", Boolean($("confirm-card").hidden));
}

// Invariante: cartão na tela e recorte aplicado => a trava começa e os botões destravam, venha de onde
// vier e seja qual for o atraso do núcleo. Rodar também com movimento reduzido.
async function seqCard(): Promise<void> {
  const no = $<HTMLButtonElement>("confirm-no");
  const tall = `${ANSWER}\n\n`.repeat(6);
  let turn = 0;
  let id = 60;
  const conversationOf = async (text: string): Promise<void> => {
    emit("spark://voice-turn", { turn_id: ++turn, text: QUESTION });
    emit("spark://delta", { turn_id: turn, text });
    emit("spark://done", { turn_id: turn, text, duration_ms: 10 });
    emit("spark://overlay-shown", { reason: "text" });
  };
  const origins: [string, () => Promise<void> | void][] = [
    ["painel alto", () => conversationOf(tall)],
    ["painel baixo", () => conversationOf("Sim.")],
    ["repouso", () => undefined],
    ["cápsula ativa", () => voice("speaking")],
    ["espiada", () => island.setHover(true)],
    [
      "outro cartão",
      async () => {
        emit("spark://confirm", confirmRequest(++id, { detalhe: "linha\n".repeat(8) }));
        await sleep(400);
      },
    ],
  ];
  for (const latency of [0, 60, 450]) {
    for (const [name, prepare] of origins) {
      voice("idle");
      island.collapse();
      await sleep(500);
      await prepare();
      await sleep(700);
      const before = Math.round($("island").getBoundingClientRect().height);
      if (latency > 0) delays.set("island_layout", latency);
      emit("spark://confirm", confirmRequest(++id));
      // Pior caso: os dois tetos de 500 ms da entrada do cartão (quadros parados) mais os 700 ms da trava.
      await sleep(latency * 2 + 2200);
      const after = Math.round($("island").getBoundingClientRect().height);
      check(`${name} → cartão, núcleo em ${latency} ms: destrava`, !no.disabled && document.activeElement === no, `${before} → ${after} px`);
      delays.delete("island_layout");
      emit("spark://confirm-end", { id, aprovado: false, motivo: "cancelado" });
      await sleep(400);
    }
  }
  // Outras ordens, sempre a partir do painel alto.
  const orders: [string, () => Promise<void>][] = [
    ["recorte recusado duas vezes", async () => {
      refusals = 2;
      emit("spark://confirm", confirmRequest(++id));
    }],
    ["troca de cartão com o anterior em voo", async () => {
      delays.set("island_layout", 300);
      emit("spark://confirm", confirmRequest(++id, { detalhe: "linha\n".repeat(8) }));
      await sleep(100);
      emit("spark://confirm", confirmRequest(++id));
    }],
    ["aparência reaplicada no meio", async () => {
      delays.set("island_layout", 200);
      emit("spark://confirm", confirmRequest(++id));
      await sleep(50);
      emit("spark://appearance", appearance);
      await sleep(250);
      emit("spark://appearance", appearance);
    }],
  ];
  for (const [name, run] of orders) {
    voice("idle");
    island.collapse();
    await sleep(500);
    await conversationOf(tall);
    await sleep(700);
    await run();
    await sleep(2400);
    check(`${name}: destrava`, !no.disabled && document.activeElement === no);
    delays.delete("island_layout");
    emit("spark://confirm-end", { id, aprovado: false, motivo: "cancelado" });
    await sleep(400);
  }

  // B chega com a linha de resultado de A na tela e o painel é pedido 100 ms depois: os 700 ms contam do
  // cartão de B desenhado por inteiro.
  const islandH = (): number => $("island").getBoundingClientRect().height;
  voice("idle");
  island.collapse();
  await sleep(500);
  emit("spark://confirm", confirmRequest(++id));
  await sleep(1500);
  emit("spark://confirm-end", { id, aprovado: true, motivo: "usuario" });
  await sleep(600);
  const resultH = Math.round(islandH());
  delays.set("island_layout", 450);
  // Instantes exatos, por evento: a altura posta no DOM, o fim da transição dela e o desbloqueio.
  const heights: { t: number; h: number }[] = [];
  let grownAt = 0;
  let unlockedAt = -Infinity;
  const box = $("island");
  const t0 = performance.now();
  const onGrown = (e: TransitionEvent): void => {
    if (e.target === box && e.propertyName === "height") grownAt = performance.now() - t0;
  };
  emit("spark://confirm", confirmRequest(++id, { detalhe: "linha\n".repeat(8) }));
  const styled = new MutationObserver(() => heights.push({ t: performance.now() - t0, h: parseFloat(box.style.height) }));
  styled.observe(box, { attributes: true, attributeFilter: ["style"] });
  const unlocked = new MutationObserver(() => {
    if (!no.disabled && unlockedAt < 0) unlockedAt = performance.now() - t0;
  });
  unlocked.observe(no, { attributes: true, attributeFilter: ["disabled"] });
  box.addEventListener("transitionend", onGrown);
  window.setTimeout(() => emit("spark://overlay-shown", { reason: "text" }), 100);
  await sleep(4000);
  styled.disconnect();
  unlocked.disconnect();
  box.removeEventListener("transitionend", onGrown);
  delays.delete("island_layout");
  const fullH = last(heights)?.h ?? 0;
  const styledAt = heights[heights.map((x) => x.h !== fullH).lastIndexOf(true) + 1]?.t ?? Infinity;
  const drawnAt = Math.max(styledAt, grownAt);
  check(
    "resultado de A → B: nunca destrava antes de 700 ms do cartão inteiro",
    resultH < fullH && unlockedAt - drawnAt >= 700,
    `resultado ${resultH} px, cartão ${Math.round(fullH)} px desenhado aos ${Math.round(drawnAt)} ms, destravou aos ${Math.round(unlockedAt)} ms: ${Math.round(unlockedAt - drawnAt)} ms`,
  );
  emit("spark://confirm-end", { id, aprovado: false, motivo: "cancelado" });
  await sleep(2600);

  // O cartão recortado cresce (a área útil aumentou) e o núcleo recusa o recorte maior.
  const long = { detalhe: "linha\n".repeat(30) };
  const inside = (): boolean => {
    const box = $("island").getBoundingClientRect();
    return [no, $("confirm-ok")].every((b) => b.getBoundingClientRect().bottom <= box.bottom + 1);
  };
  const applied = (): number => last((w.__layoutLog ?? []).filter((l) => l.confirmId === id && l.applied))?.height ?? 0;
  for (const times of [2, Infinity]) {
    const name = times === Infinity ? "recorte maior sempre recusado" : "recorte maior recusado duas vezes";
    voice("idle");
    island.collapse();
    areaH = 300;
    emit("spark://overlay-shown", { reason: "text" }); // o recorte do painel leva a área nova
    await sleep(700);
    emit("spark://confirm", confirmRequest(++id, long));
    await sleep(2200);
    const clip = applied();
    const small = islandH();
    check(`${name}: antes, cartão destravado na área baixa`, !no.disabled && small <= 300 && inside(), `${small} px, recorte ${clip}`);
    w.__layoutLog = w.__layoutLog?.slice(-1);
    clipLimit = { w: Infinity, h: clip };
    limitRefusals = times;
    areaH = 480;
    let overflow = 0; // quanto a ilha passou do recorte aplicado
    let hidden = 0; // amostras com botão fora da ilha enquanto o recorte maior não foi aceito
    let relocked = 0;
    emit("spark://appearance", appearance);
    for (let k = 0; k < 150; k++) {
      await sleep(20);
      overflow = Math.max(overflow, islandH() + 24 - Math.max(clip, applied()));
      if (applied() <= clip && !inside()) hidden++; // depois de aceito, a ilha cresce animando
      if (no.disabled) relocked++;
    }
    const refused = (w.__layoutLog ?? []).filter((l) => l.confirmId === id && !l.applied).length;
    check(`${name}: nada é desenhado fora do recorte`, overflow <= 1 && hidden === 0, `excesso ${Math.round(overflow)} px, ${hidden} amostras cortadas`);
    check(`${name}: o cartão destravado continua utilizável`, relocked === 0 && inside(), `${relocked} amostras travado`);
    if (times === Infinity) check(`${name}: tentou de novo e parou`, refused >= 4 && refused <= 6 && islandH() <= small + 1, `${refused} recusas, ${islandH()} px`);
    else check(`${name}: as tentativas seguem até crescer`, refused === 2 && islandH() > small + 50 && applied() > clip, `${refused} recusas, ${small} → ${islandH()} px`);
    limitRefusals = 0;
    emit("spark://appearance", appearance);
    await sleep(900);
    check(`${name}: aceito de novo, o cartão cresce`, islandH() > small + 50 && !no.disabled && inside(), `${islandH()} px`);
    areaH = null;
    emit("spark://confirm-end", { id, aprovado: false, motivo: "cancelado" });
    await sleep(2600);
  }

  // A área alarga e o núcleo recusa o recorte maior: a camada continua na largura recortada.
  {
    voice("idle");
    island.collapse();
    areaW = 360;
    emit("spark://overlay-shown", { reason: "text" });
    await sleep(700);
    emit("spark://confirm", confirmRequest(++id, long));
    await sleep(2200);
    const clip = last((w.__layoutLog ?? []).filter((l) => l.confirmId === id && l.applied))?.width ?? 0;
    check("largura: antes, cartão destravado na área estreita", !no.disabled && clip <= 360, `recorte ${clip}`);
    clipLimit = { w: clip, h: Infinity };
    limitRefusals = Infinity;
    areaW = 752;
    let excess = 0;
    emit("spark://appearance", appearance);
    for (let k = 0; k < 150; k++) {
      await sleep(20);
      const box = $("island").getBoundingClientRect();
      for (const el of [document.querySelector('[data-layer="confirm"]') as HTMLElement, no, $("confirm-ok")]) {
        const r = el.getBoundingClientRect();
        excess = Math.max(excess, box.left - r.left, r.right - box.right);
      }
    }
    const refused = (w.__layoutLog ?? []).filter((l) => l.confirmId === id && !l.applied).length;
    check("largura recusada: camada e botões dentro do recorte", excess <= 1 && refused >= 4 && inside(), `excesso ${Math.round(excess)} px, ${refused} recusas`);
    limitRefusals = 0;
    emit("spark://appearance", appearance);
    await sleep(900);
    const full = $("island").getBoundingClientRect().width;
    check("largura aceita: o cartão alarga", full > 420 && !no.disabled && inside(), `${Math.round(full)} px`);
    areaW = null;
    emit("spark://confirm-end", { id, aprovado: false, motivo: "cancelado" });
    await sleep(2600);
  }

  // O núcleo muda o canto ou a área e não recorta: o recorte antigo não vale mais.
  const acceptedAt = (): number => last((w.__layoutLog ?? []).filter((l) => l.confirmId === id && l.applied))?.t ?? 0;
  let openedAt = 0;
  const watch = new MutationObserver(() => {
    if (!no.disabled) openedAt = performance.now();
  });
  watch.observe(no, { attributes: true, attributeFilter: ["disabled"] });

  // Canto novo durante os 700 ms: a contagem em curso é cancelada.
  voice("idle");
  island.collapse();
  await sleep(500);
  emit("spark://confirm", confirmRequest(++id));
  await sleep(350);
  originY = "bottom";
  refusals = Infinity;
  emit("spark://appearance", appearance);
  await sleep(2500);
  check("canto mudou sem recorte, na contagem: não destrava", no.disabled && $<HTMLButtonElement>("confirm-ok").disabled);
  refusals = 0;
  emit("spark://appearance", appearance);
  await sleep(1800);
  check(
    "canto: aceito depois, destrava 700 ms após o recorte",
    !no.disabled && document.activeElement === no && openedAt - acceptedAt() >= 700,
    `${Math.round(openedAt - acceptedAt())} ms`,
  );
  emit("spark://confirm-end", { id, aprovado: false, motivo: "cancelado" });
  originY = null;
  await sleep(2600);

  // Área nova com o cartão já destravado e duas recusas: volta a travar e destrava sozinho.
  emit("spark://confirm", confirmRequest(++id));
  await sleep(2000);
  const wasOpen = !no.disabled;
  let locked = 0;
  const relock = new MutationObserver(() => {
    if (no.disabled) locked++;
  });
  relock.observe(no, { attributes: true, attributeFilter: ["disabled"] });
  openedAt = 0;
  areaH = 620;
  refusals = 2;
  emit("spark://appearance", appearance);
  await sleep(2500);
  check("área mudou sem recorte: o cartão destravado volta a travar", wasOpen && locked > 0, `${locked}`);
  check(
    "área: a tentativa seguinte destrava de novo, 700 ms após o recorte",
    !no.disabled && document.activeElement === no && openedAt - acceptedAt() >= 700,
    `${Math.round(openedAt - acceptedAt())} ms`,
  );
  relock.disconnect();
  watch.disconnect();
  areaH = null;
  emit("spark://confirm-end", { id, aprovado: false, motivo: "cancelado" });
  await sleep(600);
}

// error_source: a saída perdida em repouso não encerra nem substitui um aviso de microfone. Sem
// overlay-shown aqui, para nada contar como ação recente.
async function seqSource(): Promise<void> {
  const mic = "O microfone foi desconectado.";
  const lost = "Saída de áudio desconectada";
  voice("idle");
  await sleep(200);
  voice("error", false, mic, "input");
  await sleep(1000);
  voice("error", false, lost, "output");
  await sleep(700);
  check("saída silenciada não encerra o aviso do microfone", shapeNow() === "active" && $("signal").dataset.signal === "error", shapeNow());
  check("nem o substitui", $("sig-error").textContent === mic && $("peek-error").textContent === mic, $("sig-error").textContent);
  await sleep(5000);
  check("o aviso dura os mesmos 6 s", shapeNow() === "rest", shapeNow());
  voice("error", false, `${lost} (de novo)`, "output");
  await sleep(500);
  check("depois do aviso o problema do microfone segue escrito", $("peek-error").textContent === mic && shapeNow() === "rest", $("peek-error").textContent);
  voice("idle"); // o microfone voltou
  await sleep(300);
  voice("error", false, lost, "output");
  await sleep(700);
  check("sem problema de microfone, a saída fica só escrita", shapeNow() === "rest" && $("peek-error").textContent === lost, `${shapeNow()} ${$("peek-error").textContent}`);
  voice("error", false, mic, "input");
  await sleep(700);
  check("microfone depois da saída avisa", shapeNow() === "active" && $("sig-error").textContent === mic, $("sig-error").textContent);
}

// Menu lateral: tamanho fixo entre as páginas, teclado, tema e o cartão dentro do painel.
async function seqSide(): Promise<void> {
  const box = (): string => {
    const r = $("island").getBoundingClientRect();
    return `${Math.round(r.width)}x${Math.round(r.height)}`;
  };
  const key = (k: string): boolean => (document.activeElement ?? document.body).dispatchEvent(new KeyboardEvent("keydown", { key: k, bubbles: true }));
  await conversation();
  emit("spark://overlay-shown", { reason: "text" });
  await sleep(900);
  const size = box();
  check("painel: tamanho fixo e foco no campo", size === "720x430" && document.activeElement === $("prompt"), size);
  w.__layoutLog = [];
  for (const [id, title] of [
    ["engine", "Motor"],
    ["appearance", "Aparência"],
    ["audio", "Áudio"],
    ["voice", "Voz"],
    ["vision", "Visão"],
    ["memory", "Memória"],
    ["shortcuts", "Atalhos"],
    ["updates", "Atualizações"],
  ]) {
    $(`tab-${id}`).click();
    await sleep(80);
    check(`menu: ${title}`, $("page-title").textContent === title && !$(`page-${id}`).hidden && Boolean($("chat-view").hidden) && box() === size, box());
  }
  const nav = document.querySelector(".nav") as HTMLElement;
  check("menu: os 9 itens cabem sem rolagem em 720x430", nav.scrollHeight <= nav.clientHeight + 1, `${nav.scrollHeight}/${nav.clientHeight}`);
  check("trocar de página não pede recorte ao núcleo", w.__layoutLog.length === 0, w.__layoutLog);
  key("ArrowDown"); // da última volta à Conversa
  check("seta: dá a volta até a Conversa e fica no menu", !$("chat-view").hidden && document.activeElement === $("tab-chat"), document.activeElement?.id);
  key("ArrowDown");
  check("seta: segue para Motor", !$("page-engine").hidden && document.activeElement === $("tab-engine"), document.activeElement?.id);
  key("ArrowDown");
  check("seta: segue para Aparência", !$("page-appearance").hidden && document.activeElement === $("tab-appearance"), document.activeElement?.id);
  for (const theme of ["light", "dark"] as const) {
    document.querySelector<HTMLInputElement>(`input[name="theme"][value="${theme}"]`)?.click();
    await sleep(60);
    check(`tema ${theme}: aplica e grava`, document.documentElement.dataset.theme === theme && (last(calls("set_appearance"))?.appearance as Appearance).theme === theme);
  }
  emit("spark://confirm", confirmRequest(61));
  await sleep(500);
  check("cartão no painel: travado no começo", $<HTMLButtonElement>("confirm-ok").disabled);
  await sleep(1200);
  const panel = document.querySelector('[data-layer="panel"]') as HTMLElement;
  const card = $("confirm-card").getBoundingClientRect();
  check("cartão no painel: a ilha não muda de tamanho", box() === size && card.width <= 408 && card.height < 430, `${box()} ${card.width}x${card.height}`);
  check("cartão no painel: o painel fica visível e inerte atrás", !panel.hidden && panel.inert && panel.classList.contains("on"));
  check("cartão no painel: destrava com foco em Cancelar", !$<HTMLButtonElement>("confirm-ok").disabled && document.activeElement === $("confirm-no"), document.activeElement?.id);
  $("confirm-ok").click();
  await sleep(2700);
  check("fim do cartão: volta ao painel, na mesma página, com o foco", shapeNow() === "panel" && !panel.inert && !$("page-appearance").hidden && panel.contains(document.activeElement), `${shapeNow()} ${document.activeElement?.id}`);
  key("Escape");
  check("Esc nas configurações volta à Conversa", !$("chat-view").hidden && document.activeElement === $("prompt"), document.activeElement?.id);
  const input = $<HTMLInputElement>("prompt");
  input.value = "teste";
  $("send").click();
  await sleep(100);
  check("botão enviar pergunta", last(calls("ask"))?.text === "teste" && input.value === "");
  $("panel-close").click();
  await sleep(900);
  check("botão recolher fecha o painel", shapeNow() !== "panel" && calls("hide_overlay").length === 1, shapeNow());
}

async function seqVoices(): Promise<void> {
  const button = (id: string): HTMLButtonElement | null => document.querySelector(`[data-voice="${id}"] button`);
  emit("spark://overlay-shown", { reason: "text" });
  await sleep(200);
  openSettings("voice");
  await sleep(300);
  check("vozes: a atual não tem botão", button("tts-pt") === null && document.querySelectorAll("[data-voice]").length === 3);
  check("vozes: a que falta diz o tamanho", button("tts-pt-jeff")?.textContent === "Baixar e usar (67 MB)" && button("tts-pt-cadu")?.textContent === "Usar");
  hold("set_voice");
  button("tts-pt-jeff")?.focus();
  button("tts-pt-jeff")?.click();
  await sleep(100);
  check("troca: mostra o download e mantém o foco", button("tts-pt-jeff")?.textContent === "Baixando…" && document.activeElement === button("tts-pt-jeff"));
  button("tts-pt-cadu")?.click();
  await sleep(50);
  check("troca: outra não começa junto", calls("set_voice").length === 1, calls("set_voice"));
  hold("set_settings");
  $<HTMLInputElement>("screen-vision").click();
  await sleep(50);
  check("troca: não segura as outras gravações", calls("set_settings").length === 1);
  release("set_settings");
  release("set_voice");
  await sleep(200);
  check("troca: a nova fica em uso, com o foco", button("tts-pt-jeff") === null && button("tts-pt")?.textContent === "Usar" && document.activeElement?.className === "voice-current", document.activeElement?.className);
  failures.add("set_voice");
  button("tts-pt-cadu")?.click();
  await sleep(200);
  check("falha: a anterior continua e o motivo aparece", button("tts-pt-jeff") === null && button("tts-pt-cadu") !== null && $("settings-feedback").className.includes("error"), $("settings-feedback").textContent);
}

async function seqEngine(): Promise<void> {
  const card = (id: DemoProviderId): HTMLElement => document.querySelector(`[data-engine="${id}"]`) as HTMLElement;
  const useBtn = (id: DemoProviderId): HTMLButtonElement => card(id).querySelector(".engine-use") as HTMLButtonElement;
  const expandBtn = (id: DemoProviderId): HTMLButtonElement => card(id).querySelector(".engine-expand") as HTMLButtonElement;

  emit("spark://overlay-shown", { reason: "text" });
  await sleep(200);
  // Abrir outra página não busca engine_models antes da hora.
  openSettings("audio");
  await sleep(200);
  check("motor: abrir Áudio não busca modelos", calls("engine_models").length === 0, calls("engine_models"));

  // Ao abrir Motor, lista os cinco e busca modelos só do atual (claude).
  selectPage("engine", true);
  await sleep(200);
  check("motor: lista os cinco motores", document.querySelectorAll("[data-engine]").length === 5);
  check(
    "motor: indisponível mostra o motivo e não oferece Usar",
    card("codex").querySelector(".engine-detail")?.textContent === "Codex não encontrado no computador." && Boolean(useBtn("codex").hidden),
  );
  check(
    "motor: busca modelos só do motor em uso",
    calls("engine_models").length === 1 && calls("engine_models")[0].provider === "claude",
    calls("engine_models"),
  );
  check("motor: rodapé mostra motor e modelo", $("model").textContent === "Claude Code · haiku", $("model").textContent);

  // Modelo salvo fora da lista (antigravity) continua aparecendo ao expandir.
  expandBtn("antigravity").click();
  await sleep(200);
  const savedOpt = card("antigravity").querySelector('[data-model="modelo-antigo-fora-da-lista"]');
  check("motor: modelo salvo fora da lista aparece selecionado", savedOpt?.getAttribute("aria-selected") === "true");

  // Erro ao listar modelos mostra motivo e "Tentar de novo" recupera.
  failures.add("engine_models");
  expandBtn("opencode").click();
  await sleep(200);
  const errWrap = card("opencode").querySelector(".engine-model-error") as HTMLElement;
  check("motor: erro de modelos aparece com Tentar de novo", !errWrap.hidden && errWrap.textContent?.includes("falha simulada") === true);
  failures.delete("engine_models");
  (card("opencode").querySelector(".engine-model-retry") as HTMLButtonElement).click();
  await sleep(200);
  check("motor: Tentar de novo carrega os modelos", Boolean(errWrap.hidden) && card("opencode").querySelectorAll(".model-opt").length === 4);

  // Uma troca por vez + foco vai para "Em uso" + textos de privacidade atualizam.
  hold("set_engine");
  useBtn("opencode").focus();
  useBtn("opencode").click();
  await sleep(100);
  check("motor: troca mostra Trocando… e bloqueia outra junto", useBtn("opencode").textContent === "Trocando…");
  useBtn("antigravity").click();
  await sleep(50);
  check("motor: segunda troca simultânea ignorada", calls("set_engine").length === 1, calls("set_engine"));
  release("set_engine");
  await sleep(200);
  check(
    "motor: novo motor fica em uso com foco e atualiza destino",
    card("opencode").classList.contains("current") &&
      document.activeElement === card("opencode").querySelector(".engine-current") &&
      $("screen-vision-help").textContent?.includes("o serviço de IA do OpenCode") === true &&
      $("memory-on-help").textContent?.includes("o serviço de IA do OpenCode") === true &&
      $("history-on-help").textContent?.includes("o serviço de IA do OpenCode") === true,
    $("screen-vision-help").textContent,
  );
  check("motor: rodapé sem modelo escolhido mostra só o motor", $("model").textContent === "OpenCode", $("model").textContent);

  // Trocar o modelo do motor em uso recria a lista, mas o foco do teclado fica na opção escolhida.
  const nextModel = Array.from(card("opencode").querySelectorAll<HTMLButtonElement>(".model-opt")).pop()!;
  const nextId = nextModel.dataset.model;
  nextModel.focus();
  nextModel.click();
  await sleep(200);
  const focusedOpt = document.activeElement as HTMLElement;
  check(
    "motor: trocar de modelo mantém o foco na opção escolhida",
    focusedOpt.dataset.model === nextId && focusedOpt.getAttribute("aria-selected") === "true" && focusedOpt.tabIndex === 0,
    focusedOpt.tagName,
  );

  // Chave do OpenRouter: recusada mantém o campo; aceita limpa o campo e libera o motor.
  const keyInput = card("openrouter").querySelector(".engine-key-input") as HTMLInputElement;
  const keySave = card("openrouter").querySelector(".engine-key-save") as HTMLButtonElement;
  const keyDel = card("openrouter").querySelector(".engine-key-delete") as HTMLButtonElement;
  check("openrouter: campo de senha com autocomplete off", keyInput.type === "password" && keyInput.autocomplete === "off" && keyDel.disabled);
  keyInput.value = "chave-invalida";
  keySave.click();
  await sleep(200);
  check("openrouter: chave recusada mostra erro", $("settings-feedback").classList.contains("error") && card("openrouter").classList.contains("unavailable"));
  selectPage("audio");
  check("openrouter: sair da página apaga a chave recusada do campo", keyInput.value === "");
  selectPage("engine");
  const secret = "sk-or-v1-demo-segredo";
  keyInput.value = secret;
  keySave.click();
  await sleep(200);
  check(
    "openrouter: chave aceita limpa o campo, libera e não vaza no DOM",
    keyInput.value === "" && !card("openrouter").classList.contains("unavailable") && !document.body.innerHTML.includes(secret) && !keyDel.disabled,
  );

  // Resposta atrasada de engine_models de um motor não aparece em outro; lista longa com filtro funciona.
  hold("engine_models");
  expandBtn("openrouter").click();
  await sleep(100);
  check("openrouter: mostra Carregando… enquanto busca", !(card("openrouter").querySelector(".engine-model-state") as HTMLElement).hidden);
  // Enquanto o OpenRouter busca, OpenCode (em uso) continua exibindo os próprios modelos.
  const openCodeBefore = Array.from(card("opencode").querySelectorAll<HTMLElement>(".model-opt")).map((b) => b.dataset.model);
  release("engine_models");
  await sleep(200);
  const openCodeAfter = Array.from(card("opencode").querySelectorAll<HTMLElement>(".model-opt")).map((b) => b.dataset.model);
  check("motor: resposta atrasada do OpenRouter não altera modelos do OpenCode", JSON.stringify(openCodeBefore) === JSON.stringify(openCodeAfter));
  const initialOpts = card("openrouter").querySelectorAll(".model-opt").length;
  check("openrouter: lista longa renderiza em lotes sem travar", initialOpts === 60 && !(card("openrouter").querySelector(".model-more") as HTMLElement).hidden, initialOpts);
  const filter = card("openrouter").querySelector(".engine-filter") as HTMLInputElement;
  filter.focus();
  filter.value = "modelo-catalogo-240";
  filter.dispatchEvent(new Event("input"));
  await sleep(50);
  const filteredOpts = card("openrouter").querySelectorAll(".model-opt");
  check("openrouter: filtro encontra item no fim da lista mantendo o foco", filteredOpts.length === 1 && document.activeElement === filter, filteredOpts.length);
  (filteredOpts[0] as HTMLButtonElement).click();
  useBtn("openrouter").click();
  await sleep(200);
  check(
    "openrouter: em uso atualiza rodapé e privacidade para o OpenRouter",
    $("model").textContent === "OpenRouter · anthropic/modelo-catalogo-240" &&
      $("screen-vision-help").textContent?.includes("para o OpenRouter apenas") === true &&
      $("memory-on-help").textContent?.includes("para o OpenRouter no começo") === true &&
      $("history-on-help").textContent?.includes("para o OpenRouter só quando") === true,
    `${$("model").textContent} | ${$("screen-vision-help").textContent}`,
  );

  // Apagar chave pede confirmação, cancela ao sair do foco e deixa o motor indisponível.
  keyDel.focus();
  keyDel.click();
  check("openrouter: apagar chave pede confirmação", keyDel.textContent === "Apagar chave mesmo?");
  keyDel.blur();
  check("openrouter: sair do foco cancela confirmação", keyDel.textContent === "Apagar chave");
  keyDel.focus();
  keyDel.click();
  keyDel.click();
  await sleep(200);
  check("openrouter: chave apagada deixa o motor indisponível", card("openrouter").classList.contains("unavailable") && keyDel.disabled);

  // Evento spark://status atualiza a página de motor.
  emit("spark://status", { provider: "claude", provider_name: "Claude Code", state: "ready", model: "sonnet", detail: null });
  await sleep(100);
  check("motor: spark://status atualiza o motor em uso", card("claude").classList.contains("current") && $("model").textContent === "Claude Code · sonnet", $("model").textContent);
}

const SEQUENCES: Record<string, () => Promise<void>> = {
  "seq-download": seqDownload,
  "seq-settings": seqSettings,
  "seq-confirm": seqConfirm,
  "seq-transition": seqTransition,
  "seq-error": seqError,
  "seq-duplicates": seqDuplicates,
  "seq-idle-error": seqIdleError,
  "seq-privacy": seqPrivacy,
  "seq-persistent": seqPersistent,
  "seq-appearance": seqAppearance,
  "seq-clip": seqClip,
  "seq-card": seqCard,
  "seq-source": seqSource,
  "seq-side": seqSide,
  "seq-hotkey": seqHotkey,
  "seq-voices": seqVoices,
  "seq-memory": seqMemory,
  "seq-engine": seqEngine,
};

export async function start(): Promise<void> {
  const name = params.get("demo") ?? "rest";
  const log = (w.__demoLog ??= []);
  log.push(`demo=${name}`);
  await sleep(120);
  switch (name) {
    case "rest":
      break;
    case "listening":
      emit("spark://overlay-shown", { reason: "voice" });
      emit("spark://voice", { state: "listening", detail: null });
      startLevelPump();
      break;
    case "transcribing":
      emit("spark://overlay-shown", { reason: "voice" });
      emit("spark://voice", { state: "transcribing", detail: null });
      break;
    case "thinking":
      emit("spark://overlay-shown", { reason: "voice" });
      emit("spark://voice-turn", { turn_id: 1, text: QUESTION });
      break;
    case "tool":
      emit("spark://overlay-shown", { reason: "voice" });
      emit("spark://voice-turn", { turn_id: 1, text: QUESTION });
      emit("spark://tool", { turn_id: 1, name: "mcp__spark__ver_tela" });
      break;
    case "speaking":
      emit("spark://overlay-shown", { reason: "voice" });
      await conversation();
      emit("spark://voice", { state: "speaking", detail: null });
      break;
    case "downloading":
      emit("spark://models", { id: "voz-pt-br", downloaded: 42_000_000, total: 100_000_000, done: false });
      break;
    case "error":
      emit("spark://error", { turn_id: null, message: "Não consegui usar o microfone. Verifique a permissão." });
      break;
    case "peek-error":
      emit("spark://error", { turn_id: null, message: "Não foi possível falar com o Claude Code. Confira se ele está instalado e conectado." });
      island.setHover(true);
      break;
    case "confirm-result":
      emit("spark://confirm", { id: 7, turn_id: 1, acao: "abrir_app", titulo: "Abrir a calculadora?", detalhe: "calc.exe", expira_ms: 15000 });
      await sleep(900);
      emit("spark://confirm-end", { id: 7, aprovado: false, motivo: "tempo" });
      break;
    case "peek":
      await conversation();
      island.setHover(true);
      break;
    case "peek-empty":
      island.setHover(true);
      break;
    case "peek-speaking":
      emit("spark://voice", { state: "speaking", detail: null });
      await conversation();
      island.setHover(true);
      break;
    case "panel-empty":
      emit("spark://overlay-shown", { reason: "text" });
      break;
    case "vision-pending":
    case "vision-error":
      settings.screen_vision = true;
      emit("spark://overlay-shown", { reason: "text" });
      await sleep(300);
      openSettings("vision");
      await sleep(400);
      if (name === "vision-pending") hold("set_settings");
      else failures.add("set_settings");
      $("screen-vision").click();
      break;
    case "confirm-blocked":
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true })); // Enter de antes
      emit("spark://confirm", confirmRequest(8));
      await sleep(1500);
      window.dispatchEvent(new Event("blur")); // soltou fora: o keyup não chega
      break;
    case "panel":
      await conversation();
      emit("spark://overlay-shown", { reason: "text" });
      break;
    case "panel-long":
      emit("spark://voice-turn", { turn_id: 1, text: QUESTION });
      emit("spark://delta", { turn_id: 1, text: `${ANSWER}\n\n${ANSWER}\n\n${ANSWER}` });
      emit("spark://done", { turn_id: 1, text: `${ANSWER}\n\n${ANSWER}\n\n${ANSWER}`, duration_ms: 2400 });
      emit("spark://overlay-shown", { reason: "text" });
      break;
    case "panel-error":
      emit("spark://error", { turn_id: null, message: "Não foi possível falar com o Claude Code. Confira se ele está instalado e conectado." });
      emit("spark://overlay-shown", { reason: "text" });
      break;
    case "panel-download":
      emit("spark://models", { id: "voz-pt-br", downloaded: 42_000_000, total: 100_000_000, done: false });
      await conversation();
      emit("spark://overlay-shown", { reason: "text" });
      break;
    case "confirm":
      emit("spark://overlay-shown", { reason: "confirm" });
      emit("spark://confirm", {
        id: 7,
        turn_id: 1,
        acao: "abrir_url",
        titulo: "Abrir o site exemplo.com?",
        detalhe: "https://exemplo.com/caminho/muito/longo/para/testar/quebra-de-linha/?q=teste&ref=demo",
        expira_ms: 15000,
      });
      break;
    case "confirm-long":
      emit("spark://confirm", {
        ...confirmRequest(8, { acao: "abrir_url" }),
        titulo: `Abrir o site ${LONG_HOST}?`,
        detalhe: `https://${LONG_HOST}/caminho/muito/longo/para/testar/quebra-de-linha/?q=teste&ref=demo&mais=parametros`,
      });
      break;
    case "peek-conversation":
      emit("spark://voice-turn", { turn_id: 1, text: QUESTION });
      voice("idle", true); // esperando o modelo, com a sessão de voz aberta
      island.setHover(true);
      break;
    default:
      if (name in SEQUENCES) {
        await SEQUENCES[name]();
        break;
      }
      if (name.startsWith("settings-")) {
        emit("spark://overlay-shown", { reason: "text" });
        await sleep(60);
        const page = name.slice("settings-".length) as PageId;
        openSettings(page);
      }
  }
  await sleep(900);
  w.__demoDone = true;
}
