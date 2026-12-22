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

// Um voice-turn só é adotado se for mais novo que tudo o que já foi adotado ou encerrado.
export function isNewTurn(turnId: number, floorTurnId: number): boolean {
  return turnId > floorTurnId;
}

// Reenvio do mesmo pedido de confirmação: o prazo pode encurtar, nunca aumentar.
export function reconcileDeadline(deadline: number, now: number, expiraMs: number): number {
  return Math.min(deadline, now + expiraMs);
}

// Chave do erro transitório: a mesma mensagem numa nova ocorrência ganha outros 6 s.
/**
 * Erro de voz sem ninguém usando o Spark (ex.: a saída de áudio some quando o monitor descansa): não abre
 * a cápsula, fica no peek e no painel. Na carga (`loading`: download, inicialização) sempre aparece.
 */
export function isIdleVoiceError(previous: string | undefined, inUse: boolean): boolean {
  return previous !== undefined && previous !== "loading" && !inUse;
}

export function errorKey(seq: number, text: string): string {
  return `${seq}:${text}`;
}
