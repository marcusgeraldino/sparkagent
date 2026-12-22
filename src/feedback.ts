// Linha de retorno curta das configurações (Salvo, erros). Fica no cabeçalho da página, sem mudar a altura.
const FEEDBACK_OK_MS = 1800;

let timer: number | undefined;

function node(): HTMLElement {
  const el = document.getElementById("settings-feedback");
  if (el === null) throw new Error("Elemento #settings-feedback não encontrado");
  return el;
}

export function showFeedback(text: string, kind: "ok" | "error"): void {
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

export function hideFeedback(): void {
  if (timer !== undefined) clearTimeout(timer);
  timer = undefined;
  node().textContent = "";
}
