// Só desenvolvimento (import.meta.env.DEV): simula o núcleo e abre cada forma pela URL.
// Exemplos: /?demo=listening   /?demo=panel&bg=light   /?demo=settings-audio   /?demo=rest&rest=line
// Este módulo só é importado dentro de `if (import.meta.env.DEV)` em main.ts e não entra no build.
import type { Appearance, RestMode } from "./island.js";
import * as island from "./island-view.js";
import { openSettings, type PageId } from "./settings.js";

type Handler = (args: Record<string, unknown>) => unknown;
type Win = Window & {
  __TAURI_INTERNALS__?: unknown;
  __TAURI_EVENT_PLUGIN_INTERNALS__?: unknown;
  __layoutLog?: { shape: string; width: number; height: number; t: number }[];
  __demoLog?: string[];
  __demoDone?: boolean;
  __emit?: (event: string, payload: unknown) => void;
  __calls?: { cmd: string; args: unknown }[];
};

const w = window as Win;
const params = new URLSearchParams(location.search);
const callbacks = new Map<number, (e: { event: string; id: number; payload: unknown }) => void>();
const listeners = new Map<string, number[]>();
let counter = 0;

let appearance: Appearance = {
  rest_mode: (params.get("rest") as RestMode | null) ?? "capsule",
  mascot_opacity: Number(params.get("opacity") ?? "0.45"),
  hide_in_fullscreen: true,
};
let settings = {
  output_device: null as string | null,
  input_device: null as string | null,
  wake_display: true,
  screen_vision: false,
  auto_update_check: true,
  auto_update_install: false,
};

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

function emit(event: string, payload: unknown): void {
  for (const id of listeners.get(event) ?? []) callbacks.get(id)?.({ event, id, payload });
}

const commands: Record<string, Handler> = {
  engine_status: () => ({ state: "ready", model: "claude-sonnet", detail: null }),
  voice_status: () => ({ state: "idle", detail: null }),
  get_appearance: () => appearance,
  set_appearance: (a) => {
    appearance = a.appearance as Appearance;
    window.setTimeout(() => emit("spark://appearance", appearance), 0);
    return null;
  },
  island_layout: (a) => {
    (w.__layoutLog ??= []).push({ shape: String(a.shape), width: Number(a.width), height: Number(a.height), t: Math.round(performance.now()) });
    return { origin_x: params.get("ox") ?? "center", origin_y: params.get("oy") ?? "top" };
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
  get_settings: () => settings,
  set_settings: (a) => {
    settings = a.settings as typeof settings;
    return null;
  },
  set_update_options: () => null,
  test_output: () => null,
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
      (w.__calls ??= []).push({ cmd, args });
      const h = commands[cmd];
      if (h === undefined) {
        console.warn("demo: comando sem simulação:", cmd);
        return null;
      }
      return h(args);
    },
  };
  w.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener(): void {} };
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
    default:
      if (name.startsWith("settings-")) {
        emit("spark://overlay-shown", { reason: "text" });
        await sleep(60);
        const page = name.slice("settings-".length) as PageId;
        openSettings(page);
        emit("spark://audio-device", { output: "Alto-falantes (Realtek Audio)", input: "Microfone (Realtek Audio)" });
      }
  }
  await sleep(900);
  w.__demoDone = true;
}
