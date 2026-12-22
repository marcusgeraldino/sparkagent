import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { saveFinished, saveStarted } from "./feedback.js";
import { hotkeyFromEvent } from "./state.js";

// Página "Atalhos": o botão mostra o atalho global e, clicado, espera a combinação nova. O núcleo valida,
// registra no Windows e grava; se recusar, o atalho anterior continua valendo.

type HotkeyStatus = { label: string; is_default: boolean; registered: boolean };

function byId<T extends HTMLElement>(id: string): T {
  const node = document.getElementById(id);
  if (node === null) throw new Error(`Elemento #${id} não encontrado`);
  return node as T;
}

const changeBtn = byId<HTMLButtonElement>("hotkey-change");
const resetBtn = byId<HTMLButtonElement>("hotkey-reset");
const statusEl = byId<HTMLElement>("hotkey-row-status");

let status: HotkeyStatus = { label: "Ctrl+Espaço", is_default: true, registered: true };
let capturing = false;
let combo: string | null = null; // apertada, esperando soltar
let saving = false;
let error = "";
let seq = 0; // uma leitura pedida antes de uma troca é descartada

function errorText(err: unknown): string {
  return err instanceof Error ? err.message : String(err);
}

function render(): void {
  changeBtn.textContent = capturing ? "Aperte as teclas…" : status.label;
  changeBtn.classList.toggle("capturing", capturing);
  changeBtn.setAttribute(
    "aria-label",
    capturing ? "Aperte a nova combinação. Esc cancela." : `Atalho para chamar o Spark: ${status.label}. Trocar`,
  );
  resetBtn.disabled = status.is_default;
  const text =
    error !== "" ? error : status.registered ? "" : `${status.label} está em uso por outro programa. Escolha outro atalho.`;
  statusEl.textContent = text;
  statusEl.hidden = text === "";
  statusEl.classList.toggle("error", text !== "");
  for (const el of Array.from(document.querySelectorAll<HTMLElement>("[data-hotkey]"))) el.textContent = status.label;
}

function setCapturing(on: boolean): void {
  if (capturing === on) return;
  capturing = on;
  combo = null;
  if (on) error = "";
  // Enquanto espera, o atalho atual não abre nem fecha o painel.
  invoke("hotkey_capture", { active: on }).catch((err) => console.error("hotkey_capture falhou:", errorText(err)));
  render();
}

export function cancelCapture(): void {
  setCapturing(false);
}

export async function loadHotkey(): Promise<void> {
  const mine = ++seq;
  try {
    const current = await invoke<HotkeyStatus>("hotkey_status");
    if (mine !== seq) return;
    status = current;
    render();
  } catch (err) {
    console.error("hotkey_status falhou:", errorText(err));
  }
}

async function save(hotkey: string | null): Promise<void> {
  if (saving) return;
  saving = true;
  seq++;
  error = "";
  saveStarted("hotkey");
  try {
    status = await invoke<HotkeyStatus>("set_hotkey", { hotkey });
  } catch (err) {
    error = errorText(err); // o motivo fica no cartão; no cabeçalho cabe pouco
  }
  saving = false;
  saveFinished("hotkey", error === "" ? null : "Atalho não alterado");
  render();
}

function onKeyDown(e: KeyboardEvent): void {
  if (!capturing) {
    if (e.repeat) e.preventDefault(); // tecla da combinação ainda segurada: não clica de novo
    return;
  }
  // Tab sozinho sai do botão, como sempre (o blur cancela).
  if (e.key === "Tab" && !e.ctrlKey && !e.altKey) return;
  e.preventDefault();
  e.stopPropagation();
  if (e.repeat) return;
  if (e.key === "Escape") cancelCapture();
  else combo = hotkeyFromEvent(e) ?? combo;
}

// Só troca ao soltar: registrado com as teclas ainda apertadas, o atalho novo poderia disparar na hora.
function onKeyUp(e: KeyboardEvent): void {
  if (!capturing) return;
  e.preventDefault();
  if (combo === null) return;
  const chosen = combo;
  setCapturing(false);
  void save(chosen);
}

export function initHotkey(): void {
  changeBtn.addEventListener("click", () => {
    if (!saving) setCapturing(!capturing);
  });
  changeBtn.addEventListener("keydown", onKeyDown);
  changeBtn.addEventListener("keyup", onKeyUp);
  changeBtn.addEventListener("blur", cancelCapture);
  resetBtn.addEventListener("click", () => void save(null));
  // O Windows não entrega à interface as teclas do atalho atual: apertá-lo é manter o que já vale.
  void listen<null>("spark://hotkey-pressed", cancelCapture);
  render();
  void loadHotkey();
}
