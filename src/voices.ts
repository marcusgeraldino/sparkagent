import { invoke } from "@tauri-apps/api/core";
import { saveFinished, saveStarted, showFeedback } from "./feedback.js";

// Página "Voz": uma linha por voz, com um botão que baixa (se faltar) e troca. A troca não entra na fila das
// outras gravações: um download demorado não pode segurar, por exemplo, o desligar da Visão.

type VoiceOption = {
  id: string;
  name: string;
  description: string;
  size_mb: number;
  installed: boolean;
  current: boolean;
};

let voices: VoiceOption[] = [];
let changing: string | null = null; // voz sendo baixada/carregada
let seq = 0; // só a última leitura vale

function byId<T extends HTMLElement>(id: string): T {
  const node = document.getElementById(id);
  if (node === null) throw new Error(`Elemento #${id} não encontrado`);
  return node as T;
}

const listEl = byId<HTMLUListElement>("voice-list");
const testBtn = byId<HTMLButtonElement>("voice-test");

function errorText(err: unknown): string {
  return err instanceof Error ? err.message : String(err);
}

function actionText(v: VoiceOption): string {
  if (changing === v.id) return v.installed ? "Trocando…" : "Baixando…";
  return v.installed ? "Usar" : `Baixar e usar (${v.size_mb} MB)`;
}

function row(v: VoiceOption): HTMLLIElement {
  const li = document.createElement("li");
  li.className = v.current ? "card row current" : "card row";
  li.dataset.voice = v.id;

  const text = document.createElement("div");
  text.className = "row-text";
  const name = document.createElement("h3");
  name.className = "row-title";
  name.textContent = v.name;
  const help = document.createElement("p");
  help.className = "row-help";
  help.textContent = v.description;
  text.append(name, help);

  const control = document.createElement("div");
  control.className = "row-control";
  if (v.current) {
    const mark = document.createElement("span");
    mark.className = "voice-current";
    mark.tabIndex = -1; // recebe o foco do botão que sumiu
    mark.textContent = "Em uso";
    control.append(mark);
  } else {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "btn small";
    btn.textContent = actionText(v);
    btn.setAttribute("aria-label", `${v.name}: ${actionText(v)}`);
    // `disabled` tiraria o foco; o clique é ignorado em change().
    btn.setAttribute("aria-disabled", String(changing !== null));
    btn.addEventListener("click", () => void change(v.id));
    control.append(btn);
  }
  li.append(text, control);
  return li;
}

function render(): void {
  // As linhas são refeitas: o foco volta para a mesma voz.
  const active = document.activeElement;
  const focused = active !== null && listEl.contains(active) ? active.closest<HTMLElement>("[data-voice]")?.dataset.voice : undefined;
  listEl.replaceChildren(...voices.map(row));
  if (focused === undefined) return;
  const again = Array.from(listEl.children).find((li) => (li as HTMLElement).dataset.voice === focused);
  again?.querySelector<HTMLElement>("button, .voice-current")?.focus({ preventScroll: true });
}

export async function loadVoices(): Promise<void> {
  const mine = ++seq;
  try {
    const list = await invoke<VoiceOption[]>("voice_options");
    if (mine !== seq) return;
    voices = list;
    render();
  } catch (err) {
    if (mine === seq) showFeedback(`Não foi possível ler as vozes: ${errorText(err)}`, "error");
  }
}

async function change(id: string): Promise<void> {
  if (changing !== null) return;
  changing = id;
  saveStarted("voice");
  render();
  let failure: string | null = null;
  try {
    await invoke("set_voice", { id });
    voices = voices.map((v) => ({ ...v, current: v.id === id, installed: v.installed || v.id === id }));
  } catch (err) {
    failure = errorText(err);
  }
  changing = null;
  saveFinished("voice", failure);
  render();
  void loadVoices(); // o estado real: uma falha depois do download deixa a voz baixada
}

async function playCurrent(): Promise<void> {
  try {
    await invoke("test_output");
  } catch (err) {
    showFeedback(`Não foi possível falar: ${errorText(err)}`, "error");
  }
}

export function initVoices(): void {
  testBtn.addEventListener("click", () => void playCurrent());
}
