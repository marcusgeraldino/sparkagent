import { invoke } from "@tauri-apps/api/core";
import { saveFinished, saveStarted, showFeedback } from "./feedback.js";

// Página "Memória": os fatos que o Spark guardou, com um botão para apagar cada um. Ligar e desligar entra na
// fila das outras configurações (settings.ts). Embaixo, o histórico das conversas: quanto há e apagar.

type Fact = { id: number; text: string; created: string };
type HistoryInfo = { count: number; since: string | null };

function byId<T extends HTMLElement>(id: string): T {
  const node = document.getElementById(id);
  if (node === null) throw new Error(`Elemento #${id} não encontrado`);
  return node as T;
}

const listEl = byId<HTMLUListElement>("memory-list");
const emptyEl = byId<HTMLElement>("memory-empty");
const clearBtn = byId<HTMLButtonElement>("memory-clear");

let facts: Fact[] = [];
let known = false; // lida ao menos uma vez: antes disso não se diz que está vazia
let seq = 0; // só a última leitura vale
let confirming = false; // "Apagar tudo" pede um segundo clique

function errorText(err: unknown): string {
  return err instanceof Error ? err.message : String(err);
}

function row(f: Fact): HTMLLIElement {
  const li = document.createElement("li");
  li.className = "card row";
  const text = document.createElement("div");
  text.className = "row-text";
  const fact = document.createElement("p");
  fact.className = "memory-text";
  fact.textContent = f.text;
  const when = document.createElement("p");
  when.className = "row-help";
  when.textContent = `Guardado em ${f.created}`;
  text.append(fact, when);
  const control = document.createElement("div");
  control.className = "row-control";
  const btn = document.createElement("button");
  btn.type = "button";
  btn.className = "btn small";
  btn.textContent = "Apagar";
  btn.setAttribute("aria-label", `Apagar: ${f.text}`);
  btn.addEventListener("click", () => void remove("memory_forget", { id: f.id }));
  control.append(btn);
  li.append(text, control);
  return li;
}

function render(): void {
  // As linhas são refeitas: o foco vai para o botão que ficou no mesmo lugar.
  const buttons = (): HTMLButtonElement[] => Array.from(listEl.querySelectorAll("button"));
  const at = buttons().findIndex((b) => b === document.activeElement);
  listEl.replaceChildren(...facts.map(row));
  emptyEl.hidden = !known || facts.length > 0;
  clearBtn.disabled = facts.length === 0;
  clearBtn.textContent = confirming ? "Apagar tudo mesmo?" : "Apagar tudo";
  if (at < 0) return;
  const left = buttons();
  (left[Math.min(at, left.length - 1)] ?? byId<HTMLElement>("memory-on")).focus({ preventScroll: true });
}

export async function loadMemory(): Promise<void> {
  const mine = ++seq;
  try {
    const list = await invoke<Fact[]>("memory_list");
    if (mine !== seq) return;
    facts = list;
    known = true;
    render();
  } catch (err) {
    if (mine === seq) showFeedback(`Não foi possível ler a memória: ${errorText(err)}`, "error");
  }
}

async function remove(cmd: "memory_forget" | "memory_clear", args: { id?: number } = {}): Promise<void> {
  confirming = false;
  saveStarted("memory-list");
  let failure: string | null = null;
  try {
    await invoke(cmd, args);
  } catch (err) {
    failure = errorText(err);
  }
  saveFinished("memory-list", failure);
  await loadMemory(); // o estado real, inclusive depois de uma falha
}

function setConfirming(on: boolean): void {
  if (confirming === on) return;
  confirming = on;
  render();
}

// ---- histórico das conversas ----

const historyInfoEl = byId<HTMLElement>("history-info");
const historyBtn = byId<HTMLButtonElement>("history-clear");
let historySeq = 0;

function setHistoryConfirming(on: boolean): void {
  historyBtn.dataset.confirming = String(on);
  historyBtn.textContent = on ? "Apagar mesmo?" : "Apagar histórico";
}

export async function loadHistory(): Promise<void> {
  const mine = ++historySeq;
  try {
    const { count, since } = await invoke<HistoryInfo>("history_info");
    if (mine !== historySeq) return;
    historyInfoEl.textContent =
      count === 0 ? "Nenhuma conversa guardada." : `${count} ${count === 1 ? "pergunta guardada" : "perguntas guardadas"} desde ${since}.`;
    historyBtn.disabled = count === 0;
  } catch (err) {
    if (mine !== historySeq) return;
    historyInfoEl.textContent = errorText(err);
    historyBtn.disabled = false; // ilegível também pode ser apagado
  }
}

async function clearHistory(): Promise<void> {
  setHistoryConfirming(false);
  saveStarted("history-files");
  let failure: string | null = null;
  try {
    await invoke("history_clear");
  } catch (err) {
    failure = errorText(err);
  }
  saveFinished("history-files", failure);
  await loadHistory();
}

export function initMemory(): void {
  historyBtn.addEventListener("click", () => {
    if (historyBtn.dataset.confirming === "true") void clearHistory();
    else setHistoryConfirming(true);
  });
  historyBtn.addEventListener("blur", () => setHistoryConfirming(false));
  clearBtn.addEventListener("click", () => {
    if (confirming) void remove("memory_clear");
    else setConfirming(true);
  });
  clearBtn.addEventListener("blur", () => setConfirming(false));
}
