import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { type Appearance, DEFAULT_APPEARANCE, type RestMode, type Theme, clampOpacity, normalizeAppearance } from "./island.js";
import { saveFinished, saveStarted } from "./feedback.js";
import { initialRead } from "./state.js";

// Aparência: tema, forma em repouso (página Aparência das configurações) e sincronia com o núcleo
// (get_appearance, set_appearance, evento spark://appearance).

const OPTIONS: { value: RestMode; label: string; thumb: string }[] = [
  {
    value: "capsule",
    label: "Cápsula",
    thumb: `<rect x="31" y="7" width="34" height="9" rx="4.5" fill="var(--bg)" stroke="var(--stroke-3)"/><circle cx="37.5" cy="11.5" r="1.9" fill="var(--accent)"/>`,
  },
  {
    value: "line",
    label: "Linha",
    thumb: `<rect x="28" y="6.5" width="40" height="2.4" rx="1.2" fill="var(--accent)"/>`,
  },
  {
    value: "mascot",
    label: "Mascote",
    thumb: `<circle cx="48" cy="15" r="8" fill="#0f3a63" stroke="#269fff" stroke-width="1.4"/><path d="M48 9.6 52.7 12.3v5.4L48 20.4l-4.7-2.7v-5.4Z" fill="none" stroke="#76deff" stroke-width="1.2" stroke-linejoin="round"/><circle cx="48" cy="15" r="1.8" fill="#76deff"/>`,
  },
  {
    value: "hidden",
    label: "Oculto",
    thumb: `<rect x="31" y="7" width="34" height="9" rx="4.5" fill="none" stroke="var(--off)" stroke-width="1.2" stroke-dasharray="3 3"/>`,
  },
];

let appearance: Appearance = { ...DEFAULT_APPEARANCE };
let onChange: (a: Appearance) => void = () => undefined;
let confirmed: Appearance = { ...DEFAULT_APPEARANCE }; // último valor que o núcleo aceitou
let queued: Appearance | null = null; // ajuste esperando a gravação em curso terminar
let saving = false;
let edited = false; // já houve um ajuste nesta execução
let saved = false; // o núcleo já aceitou um ajuste

const rootEl = document.documentElement;
// Só avisa quando o Windows troca de tema: nada fica rodando em repouso.
const systemLight = window.matchMedia("(prefers-color-scheme: light)");

function paintTheme(): void {
  const { theme } = appearance;
  rootEl.dataset.theme = theme === "system" ? (systemLight.matches ? "light" : "dark") : theme;
}

function byId<T extends HTMLElement>(id: string): T {
  const node = document.getElementById(id);
  if (node === null) throw new Error(`Elemento #${id} não encontrado`);
  return node as T;
}

function errorText(err: unknown): string {
  if (typeof err === "string") return err;
  if (err instanceof Error) return err.message;
  return String(err);
}

function buildOptions(host: HTMLElement): void {
  const group = host.dataset.group ?? "x";
  host.replaceChildren();
  for (const o of OPTIONS) {
    const label = document.createElement("label");
    label.className = "rest-opt";
    label.title = o.label;
    label.innerHTML =
      `<input type="radio" name="rest-${group}" value="${o.value}" />` +
      `<span class="thumb"><svg viewBox="0 0 96 60" aria-hidden="true" focusable="false">` +
      `<rect width="96" height="60" rx="7" fill="var(--thumb)"/>` +
      `${o.thumb}</svg></span><span class="rest-name">${o.label}</span>`;
    host.append(label);
  }
}

function radios(): HTMLInputElement[] {
  return Array.from(document.querySelectorAll<HTMLInputElement>('.rest-options input[type="radio"]'));
}

function themeRadios(): HTMLInputElement[] {
  return Array.from(document.querySelectorAll<HTMLInputElement>('input[name="theme"]'));
}

function percent(v: number): number {
  return Math.round(v * 100);
}

function syncControls(): void {
  for (const r of themeRadios()) r.checked = r.value === appearance.theme;
  for (const r of radios()) r.checked = r.value === appearance.rest_mode;
  const slider = byId<HTMLInputElement>("mascot-opacity");
  slider.value = String(percent(appearance.mascot_opacity));
  slider.disabled = appearance.rest_mode !== "mascot";
  byId<HTMLElement>("mascot-opacity-val").textContent = `${percent(appearance.mascot_opacity)}%`;
  byId<HTMLElement>("opacity-row").classList.toggle("dim", appearance.rest_mode !== "mascot");
  const fs = byId<HTMLInputElement>("hide-fullscreen");
  fs.checked = appearance.hide_in_fullscreen;
}

function apply(next: Appearance): void {
  appearance = normalizeAppearance(next);
  paintTheme();
  syncControls();
  onChange(appearance);
}

export function getAppearance(): Appearance {
  return appearance;
}

// Aplica na hora e grava em seguida; ajustes feitos durante a gravação são agrupados e o último sempre vai.
function change(next: Appearance): void {
  edited = true;
  apply(next);
  saveStarted("appearance");
  queued = appearance;
  void flush();
}

async function flush(): Promise<void> {
  if (saving) return;
  saving = true;
  let failure: string | null = null;
  while (queued !== null) {
    const target: Appearance = queued;
    queued = null;
    failure = null;
    try {
      await invoke("set_appearance", { appearance: target });
      confirmed = target;
      saved = true;
    } catch (err) {
      if (queued !== null) continue; // há um valor mais novo para tentar
      apply(confirmed);
      rootEl.style.setProperty("--mascot-opacity", String(confirmed.mascot_opacity));
      failure = `Não foi possível salvar: ${errorText(err)}`;
    }
  }
  saving = false;
  saveFinished("appearance", failure);
}

export async function initAppearance(cb: (a: Appearance) => void): Promise<void> {
  onChange = cb;
  for (const host of Array.from(document.querySelectorAll<HTMLElement>(".rest-options"))) buildOptions(host);

  for (const r of radios()) {
    r.addEventListener("change", () => {
      if (r.checked) change({ ...appearance, rest_mode: r.value as RestMode });
    });
  }
  for (const r of themeRadios()) {
    r.addEventListener("change", () => {
      if (r.checked) change({ ...appearance, theme: r.value as Theme });
    });
  }
  systemLight.addEventListener("change", paintTheme);
  const slider = byId<HTMLInputElement>("mascot-opacity");
  slider.addEventListener("input", () => {
    const v = clampOpacity(Number(slider.value) / 100);
    byId<HTMLElement>("mascot-opacity-val").textContent = `${percent(v)}%`;
    rootEl.style.setProperty("--mascot-opacity", String(v)); // prévia na hora
  });
  slider.addEventListener("change", () => {
    change({ ...appearance, mascot_opacity: clampOpacity(Number(slider.value) / 100) });
  });
  byId<HTMLInputElement>("hide-fullscreen").addEventListener("change", (e) => {
    change({ ...appearance, hide_in_fullscreen: (e.target as HTMLInputElement).checked });
  });

  apply(appearance); // padrão até o núcleo responder
  await listen<Appearance>("spark://appearance", (e) => {
    // Durante a gravação o eco pode ser de um valor velho: mantém o local e só refaz o layout (o núcleo
    // reenvia o evento quando a origem muda, e a ilha precisa pedir a nova).
    if (saving) {
      onChange(appearance);
      return;
    }
    confirmed = normalizeAppearance(e.payload);
    apply(confirmed);
  });
  try {
    const read = normalizeAppearance(await invoke<Appearance>("get_appearance"));
    const what = initialRead(edited, saved, saving); // a leitura lenta não vence um ajuste
    if (what !== "ignore") confirmed = read;
    if (what === "apply") apply(read);
  } catch (err) {
    console.error("get_appearance falhou:", errorText(err));
  }
}
