// Linha de retorno curta das configurações (Salvo, erros). Fica no cabeçalho da página, sem mudar a altura.
const FEEDBACK_OK_MS = 1800;

let timer: number | undefined;

function node(): HTMLElement {
  const el = document.getElementById("settings-feedback");
  if (el === null) throw new Error("Elemento #settings-feedback não encontrado");
  return el;
}

// Cada origem de gravação (um campo das configurações ou a aparência) avisa quando começa e quando
// termina. "Salvo" só sai sem nada a caminho nem falha em aberto, venham de onde vierem; uma falha fica
// escrita até a mesma origem gravar de novo.
const pending = new Set<string>();
const failed = new Map<string, string>();

function paint(text: string, kind: "ok" | "error"): void {
  if (timer !== undefined) clearTimeout(timer);
  timer = undefined;
  const el = node();
  el.textContent = text;
  el.className = `settings-feedback ${kind}`;
  // Confirmação curta some sozinha; erro fica até a próxima ação.
  if (kind === "ok") {
    timer = window.setTimeout(() => {
      timer = undefined;
      el.textContent = "";
    }, FEEDBACK_OK_MS);
  }
}

// Retorno de ações que não gravam (teste de som, lista, atualização). Sucesso não aparece com gravação
// a caminho nem falha em aberto.
export function showFeedback(text: string, kind: "ok" | "error"): void {
  if (kind === "ok" && (pending.size > 0 || failed.size > 0)) return;
  paint(text, kind);
}

export function saveStarted(origin: string): void {
  pending.add(origin);
  failed.delete(origin);
  hideFeedback();
}

export function saveFinished(origin: string, error: string | null): void {
  pending.delete(origin);
  if (error !== null) {
    failed.delete(origin);
    failed.set(origin, error);
    paint(error, "error");
  } else if (pending.size === 0 && failed.size === 0) paint("Salvo", "ok");
}

export function hideFeedback(): void {
  if (timer !== undefined) clearTimeout(timer);
  timer = undefined;
  node().textContent = "";
  const last = Array.from(failed.values()).pop();
  if (last !== undefined) paint(last, "error");
}
