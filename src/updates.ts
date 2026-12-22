import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

// Atualizações automáticas. Contrato com o núcleo (comandos Tauri e evento spark://update):
// docs/ARCHITECTURE.md, seção "Atualizações". Este módulo cuida da faixa do overlay e distribui o
// estado para o painel de configurações (settings.ts).

export type UpdatePhase = "idle" | "checking" | "available" | "downloading" | "ready" | "installing";
export type UpdateStatus = {
  current: string;
  phase: UpdatePhase;
  version: string | null;
  notes: string | null;
  banner: boolean;
  waiting: boolean;
  downloaded: number;
  total: number | null;
  up_to_date: boolean;
  message: string | null;
};

type Listener = (status: UpdateStatus) => void;

function byId<T extends HTMLElement>(id: string): T {
  const node = document.getElementById(id);
  if (node === null) throw new Error(`Elemento #${id} não encontrado`);
  return node as T;
}

const bannerEl = byId<HTMLElement>("update");
const textEl = byId<HTMLElement>("update-text");
const barEl = byId<HTMLElement>("update-bar");
const fillEl = byId<HTMLElement>("update-fill");
const nowBtn = byId<HTMLButtonElement>("update-now");
const laterBtn = byId<HTMLButtonElement>("update-later");

let current: UpdateStatus | null = null;
const listeners = new Set<Listener>();

export function updateStatus(): UpdateStatus | null {
  return current;
}

export function onUpdate(fn: Listener): void {
  listeners.add(fn);
  if (current !== null) fn(current);
}

function percent(s: UpdateStatus): number | null {
  if (s.total === null || s.total <= 0) return null;
  return Math.min(100, Math.floor((s.downloaded * 100) / s.total));
}

// Texto da faixa para o estado atual.
export function describe(s: UpdateStatus): string {
  const v = s.version ?? "";
  switch (s.phase) {
    case "downloading": {
      const pct = percent(s);
      return pct === null ? `Baixando o Spark v${v}…` : `Baixando o Spark v${v}… ${pct}%`;
    }
    case "ready":
      return s.waiting
        ? `Spark v${v} baixado. Reinicia quando você terminar o que está fazendo.`
        : `Instalando o Spark v${v}…`;
    case "installing":
      return `Instalando o Spark v${v}… ele reabre sozinho.`;
    default:
      return s.message !== null ? s.message : `Spark v${v} disponível`;
  }
}

function renderBanner(s: UpdateStatus): void {
  const show = s.banner;
  bannerEl.hidden = !show;
  if (!show) return;
  textEl.textContent = describe(s);
  const progressing = s.phase === "downloading" || s.phase === "ready" || s.phase === "installing";
  nowBtn.hidden = progressing;
  laterBtn.hidden = progressing;
  nowBtn.textContent = s.message !== null ? "Tentar de novo" : "Atualizar agora";
  barEl.hidden = s.phase !== "downloading";
  const pct = percent(s);
  barEl.classList.toggle("indeterminate", pct === null);
  fillEl.style.transform = pct === null ? "" : `scaleX(${(pct / 100).toFixed(3)})`;
}

function apply(s: UpdateStatus): void {
  current = s;
  renderBanner(s);
  for (const fn of listeners) fn(s);
}

export async function checkNow(): Promise<UpdateStatus> {
  const s = await invoke<UpdateStatus>("update_check");
  apply(s);
  return s;
}

export async function installNow(): Promise<void> {
  try {
    apply(await invoke<UpdateStatus>("update_install"));
  } catch {
    // O núcleo registra a falha; a faixa segue o estado publicado.
  }
}

export async function initUpdates(): Promise<void> {
  nowBtn.addEventListener("click", () => void installNow());
  laterBtn.addEventListener("click", () => {
    void invoke<UpdateStatus>("update_dismiss").then(apply, () => undefined);
  });
  await listen<UpdateStatus>("spark://update", (e) => apply(e.payload));
  try {
    // Um spark://update recebido antes desta resposta é mais recente.
    const s = await invoke<UpdateStatus>("update_status");
    if (current === null) apply(s);
  } catch {
    // Sem núcleo de atualização: a faixa simplesmente não aparece.
  }
}
