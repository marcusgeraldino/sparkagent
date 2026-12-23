// Testes das funções puras da ilha. Sem dependências: node --experimental-strip-types src/island.test.ts
// (o Node 22.6+ precisa da opção; no 24 basta `node src/island.test.ts`).
import {
  DRAG_PX,
  clampHeight,
  exceedsDrag,
  fitArea,
  geometry,
  normalizeAppearance,
  planLayout,
  resolveShape,
  signalFromKind,
  windowSize,
  type ShapeInputs,
  type Size,
} from "./island.ts";
import {
  applyModelEvent,
  buildModelChoices,
  engineDestination,
  engineLabel,
  errorKey,
  hotkeyFromEvent,
  indicator,
  indicatorReason,
  initialRead,
  isFreshRead,
  isIdleOutputError,
  isNewTurn,
  isStaleConfirm,
  queueWrite,
  reconcileDeadline,
  withPending,
  type IndicatorInput,
  type ModelEvent,
  type ModelInfo,
} from "./state.ts";

let failures = 0;
function eq(name: string, got: unknown, want: unknown): void {
  const a = JSON.stringify(got);
  const b = JSON.stringify(want);
  if (a !== b) {
    failures++;
    console.error(`FALHOU ${name}\n  obtido:   ${a}\n  esperado: ${b}`);
  }
}

const base: ShapeInputs = { confirm: false, panelOpen: false, hover: false, signal: null, lingering: false };

// Prioridade das formas
eq("rest", resolveShape(base), "rest");
eq("active por sinal", resolveShape({ ...base, signal: "listening" }), "active");
eq("active por folga", resolveShape({ ...base, lingering: true }), "active");
eq("peek sobre rest", resolveShape({ ...base, hover: true }), "peek");
eq("peek sobre active", resolveShape({ ...base, hover: true, signal: "speaking" }), "peek");
eq("panel vence peek", resolveShape({ ...base, hover: true, panelOpen: true }), "panel");
eq("confirm vence tudo", resolveShape({ ...base, panelOpen: true, hover: true, signal: "error", confirm: true }), "confirm");

// Geometria
eq("capsula", geometry("rest", "capsule", null, 0).w, 84);
eq("capsula h", geometry("rest", "capsule", null, 0).h, 22);
eq("linha", [geometry("rest", "line", null, 0).w, geometry("rest", "line", null, 0).h], [120, 3]);
eq("painel largura", geometry("panel", "capsule", null, 300).w, 720);
eq("painel tem altura fixa", geometry("panel", "capsule", null, 301.2).h, 430);
eq("ilha encostada na borda", geometry("panel", "capsule", null, 0).near, 0);
eq("mascote flutua", geometry("panel", "mascot", null, 0).near, 8);
eq("cartao dentro do painel tem o tamanho dele", geometry("confirm", "line", null, 200, 448, 0, true), geometry("panel", "line", null, 0));
eq("cartao sozinho segue o conteudo", geometry("confirm", "line", null, 210).h, 210);
eq("tema invalido vira o do Windows", normalizeAppearance({ theme: "x" as never }).theme, "system");
eq("painel altura limitada", geometry("panel", "capsule", null, 9999, 300).h, 300);
eq("erro em active e mais largo", geometry("active", "capsule", "error", 0).w > geometry("active", "capsule", "listening", 0).w, true);
eq("erro cresce com a mensagem", geometry("active", "capsule", "error", 0, 600, 300).w, 404);
eq("erro para no limite da janela", geometry("active", "capsule", "error", 0, 600, 900).w, 448);
eq("oculto nao ocupa janela", windowSize(geometry("rest", "hidden", null, 0), "rest", "hidden"), { w: 0, h: 0 });
const g = geometry("panel", "capsule", null, 300);
eq("janela inclui folgas", windowSize(g, "panel", "capsule"), { w: g.w + 2 * g.padX, h: g.h + g.near + g.far });
eq("altura invalida", clampHeight(Number.NaN), 0);

// Ordem das chamadas ao núcleo
const small: Size = { w: 100, h: 40 };
const wide: Size = { w: 400, h: 300 };
eq("primeira chamada cresce", planLayout(null, small), { grow: small, shrink: null });
eq("crescer chama antes", planLayout(small, wide), { grow: wide, shrink: null });
eq("encolher chama depois", planLayout(wide, small), { grow: null, shrink: small });
eq("igual nao chama", planLayout(wide, wide), { grow: null, shrink: null });
eq("misto: cresce a largura, depois encolhe a altura", planLayout({ w: 100, h: 300 }, { w: 400, h: 40 }), {
  grow: { w: 400, h: 300 },
  shrink: { w: 400, h: 40 },
});

// Arrasto do mascote
eq("3 px e clique", exceedsDrag(3, 0), false);
eq("limite e arrasto", exceedsDrag(DRAG_PX, 0), true);
eq("diagonal", exceedsDrag(3, 3), true);

// Aparência
eq("padrao", normalizeAppearance(null), { theme: "system", rest_mode: "capsule", mascot_opacity: 0.45, hide_in_fullscreen: true });
eq("opacidade limitada", normalizeAppearance({ mascot_opacity: 5 }).mascot_opacity, 1);
eq("opacidade minima", normalizeAppearance({ mascot_opacity: 0 }).mascot_opacity, 0.2);
eq("modo invalido", normalizeAppearance({ rest_mode: "x" as never }).rest_mode, "capsule");

// Sinais
eq("erro", signalFromKind("unavailable", false), "error");
eq("download so sem outro sinal", signalFromKind("ready", true), "downloading");
eq("ouvindo vence download", signalFromKind("listening", true), "listening");
eq("pronto", signalFromKind("ready", false), null);

// Área baixa ou estreita (achado 4)
const low = fitArea(geometry("panel", "capsule", null, 600), { w: 480, h: 400 });
eq("cabe na altura útil", low.h + low.near + low.far, 400);
eq("cabe na largura útil", fitArea(geometry("confirm", "capsule", null, 200), { w: 360, h: 640 }).w, 328);
eq("área grande não muda", fitArea(g, { w: 752, h: 480 }), g);

// Downloads de voz (achado 1): dois ids e o fim do lote com id vazio
const models = new Map<string, ModelEvent>();
const progress = (id: string): ModelEvent => ({ id, downloaded: 1, total: 2, done: false });
applyModelEvent(models, progress("vad"));
applyModelEvent(models, progress("whisper"));
eq("um download por vez", [...models.keys()], ["whisper"]);
applyModelEvent(models, { id: "", downloaded: 0, total: null, done: true });
eq("id vazio encerra o lote", models.size, 0);

// Eventos repetidos (achado 9)
eq("turno novo", isNewTurn(8, 7), true);
eq("turno repetido ou encerrado", isNewTurn(7, 7), false);
eq("reenvio não amplia o prazo", reconcileDeadline(1000, 500, 30000), 1000);
eq("reenvio pode encurtar", reconcileDeadline(1000, 500, 200), 700);

// Só a perda da saída de áudio sem uso fica quieta (N3)
eq("saída perdida em repouso não abre a cápsula", isIdleOutputError("output", "idle", false), true);
eq("saída perdida durante o uso aparece", isIdleOutputError("output", "speaking", true), false);
eq("saída perdida na carga aparece", isIdleOutputError("output", "loading", false), false);
eq("microfone em repouso aparece", isIdleOutputError("input", "idle", false), false);
eq("origem desconhecida aparece", isIdleOutputError(undefined, "idle", false), false);

// N1: desligar a Visão passa na frente; a tela mostra o confirmado mais o que está a caminho
type S = { wake: boolean; vision: boolean };
const wake = { field: "wake" as const, patch: { wake: false } };
const off = { field: "vision" as const, patch: { vision: false } };
const on = { field: "vision" as const, patch: { vision: true } };
eq("desligar passa na frente", queueWrite<S, typeof wake | typeof off>([wake], off, true).map((w) => w.field), ["vision", "wake"]);
eq("ligar espera a vez", queueWrite<S, typeof wake | typeof on>([wake], on, false).map((w) => w.field), ["wake", "vision"]);
eq("o mesmo campo só espera uma vez", queueWrite<S, typeof off | typeof on>([on], off, true), [off]);
eq("pendências por cima do confirmado", withPending<S>({ wake: true, vision: true }, [off, wake]), { wake: false, vision: false });
eq("sem pendência, o confirmado", withPending<S>({ wake: true, vision: true }, []), { wake: true, vision: true });

// N2: gravação feita durante a espera ou a leitura invalida a resposta
eq("leitura sem gravação no meio vale", isFreshRead(3, 3), true);
eq("gravação no meio invalida", isFreshRead(3, 4), false);

// N4 e N5: prioridade do indicador
const calm: IndicatorInput = {
  errorMsg: null,
  confirm: false,
  engine: { state: "ready", model: "m", detail: null },
  voice: { state: "error", detail: "sem microfone" },
  turnActive: false,
  tool: null,
  voiceNotice: false,
};
eq("erro persistente de voz aparece parado", indicator(calm).title, "sem microfone");
eq("não esconde o turno", indicator({ ...calm, turnActive: true }).kind, "thinking");
eq("não esconde a ferramenta", indicator({ ...calm, turnActive: true, tool: "WebSearch" }).kind, "tool");
eq("aviso novo aparece mesmo com turno", indicator({ ...calm, turnActive: true, voiceNotice: true }).kind, "error");
eq("sem o erro de voz sobra o estado normal", indicator(calm, true).kind, "ready");
eq(
  "motor indisponível leva o motivo",
  indicatorReason(indicator({ ...calm, engine: { state: "unavailable", model: "", detail: "claude não encontrado" } })),
  "claude não encontrado",
);
eq("aviso de ferramentas leva o texto", indicatorReason(indicator({ ...calm, voice: { state: "idle", detail: null }, engine: { state: "ready", model: "m", detail: null, warning: "sem spark-mcp" } })), "sem spark-mcp");

// N6: leitura inicial da aparência contra uma edição
eq("sem edição, aplica", initialRead(false, false, false), "apply");
eq("edição gravando: só guarda", initialRead(true, false, true), "remember");
eq("edição que falhou: volta ao real", initialRead(true, false, false), "apply");
eq("edição já salva: descarta", initialRead(true, true, false), "ignore");

// R2: duplicata atrasada de um pedido anterior
eq("id menor que o encerrado é descartado", isStaleConfirm(4, 7), true);
eq("o próprio encerrado também", isStaleConfirm(7, 7), true);
eq("pedido novo passa", isStaleConfirm(8, 7), false);

// Erro repetido (achado 6)
eq("mesma mensagem, nova ocorrência", errorKey(1, "x") !== errorKey(2, "x"), true);

// "Salvo" só sem nada a caminho nem falha em aberto, venha de onde vier (feedback.ts, com um DOM mínimo).
const line = { textContent: "", className: "" };
Object.assign(globalThis, {
  document: { getElementById: () => line },
  window: { setTimeout: () => 1 },
});
const { saveStarted, saveFinished, showFeedback, hideFeedback } = await import("./feedback.ts");
saveStarted("screen_vision");
saveStarted("appearance");
saveFinished("appearance", null);
eq("outra origem não diz Salvo com a Visão pendente", line.textContent, "");
saveFinished("screen_vision", "a captura continua ligada");
eq("falha escrita", line.textContent, "a captura continua ligada");
saveStarted("wake_display");
saveFinished("wake_display", null);
showFeedback("Lista atualizada", "ok");
hideFeedback();
eq("sucesso de outra origem não cobre a falha", line.textContent, "a captura continua ligada");
saveStarted("screen_vision");
saveFinished("screen_vision", null);
eq("a mesma origem limpa e confirma", line.textContent, "Salvo");
// Retorno de ação (lista, teste de som) também espera a gravação em curso; erro aparece na hora.
saveStarted("screen_vision");
showFeedback("Lista atualizada", "ok");
eq("sucesso de ação não aparece com gravação pendente", line.textContent, "");
showFeedback("Teste de som falhou", "error");
eq("erro de ação aparece", line.textContent, "Teste de som falhou");
saveFinished("screen_vision", null);
showFeedback("Lista atualizada", "ok");
eq("sem pendência, a ação confirma", line.textContent, "Lista atualizada");

// ---- captura de atalho ----
const keyInput = (key: string, code: string, keyCode: number, mods: object = {}) => ({
  key, code, keyCode, ctrlKey: false, altKey: false, shiftKey: false, metaKey: false, ...mods,
});
eq("só modificador: espera", hotkeyFromEvent(keyInput("Control", "ControlLeft", 17, { ctrlKey: true })), null);
eq("Ctrl+Alt+K", hotkeyFromEvent(keyInput("k", "KeyK", 75, { ctrlKey: true, altKey: true })), "control+alt+KeyK");
eq("espaço", hotkeyFromEvent(keyInput(" ", "Space", 32, { altKey: true })), "alt+Space");
eq("F9 sozinha", hotkeyFromEvent(keyInput("F9", "F9", 120)), "F9");
eq("número com Shift", hotkeyFromEvent(keyInput("!", "Digit1", 49, { ctrlKey: true, shiftKey: true })), "control+shift+Digit1");
eq("AZERTY: vale a letra, não a posição", hotkeyFromEvent(keyInput("a", "KeyQ", 65, { ctrlKey: true })), "control+KeyA");
eq("teclado numérico não vira número", hotkeyFromEvent(keyInput("1", "Numpad1", 97, { ctrlKey: true })), "control+Numpad1");

// ---- motor de IA ----
eq("rótulo: motor e modelo", engineLabel({ provider: "claude", provider_name: "Claude Code", state: "ready", model: "haiku", detail: null }), "Claude Code · haiku");
eq("rótulo: só motor quando modelo vazio", engineLabel({ provider: "codex", provider_name: "Codex", state: "ready", model: "", detail: null }), "Codex");
eq("rótulo: só modelo sem provider_name", engineLabel({ state: "ready", model: "claude-sonnet", detail: null }), "claude-sonnet");
eq("rótulo: sem estado", engineLabel(null), "");
eq("destino CLI", engineDestination("codex", "Codex"), "o serviço de IA do Codex");
eq("destino Claude padrão", engineDestination("claude", "Claude Code"), "o serviço de IA do Claude Code");
eq("destino OpenRouter", engineDestination("openrouter", "OpenRouter"), "o OpenRouter");

const sampleModels: ModelInfo[] = [
  { id: "haiku", name: "Claude Haiku", detail: "Rápido" },
  { id: "sonnet", name: "Claude Sonnet", detail: "Equilibrado" },
];
eq(
  "modelos: padrão primeiro e lista em seguida",
  buildModelChoices(sampleModels, "haiku", "").map((c) => c.id),
  ["", "haiku", "sonnet"],
);
eq(
  "modelos: salvo fora da lista continua aparecendo",
  buildModelChoices(sampleModels, "custom/meu-modelo", "").map((c) => c.id),
  ["", "custom/meu-modelo", "haiku", "sonnet"],
);
eq(
  "modelos: filtro sem acento encontra Padrão",
  buildModelChoices(sampleModels, "", "padrao").map((c) => c.id),
  [""],
);
eq(
  "modelos: filtro por id e detalhe",
  buildModelChoices(sampleModels, "", "equilibrado").map((c) => c.id),
  ["sonnet"],
);
const bigList: ModelInfo[] = Array.from({ length: 300 }, (_, i) => ({
  id: `org/model-${i}`,
  name: `Model ${i}`,
  detail: null,
}));
eq(
  "modelos: filtro em lista longa",
  buildModelChoices(bigList, "", "model-299").map((c) => c.id),
  ["org/model-299"],
);

if (failures > 0) {
  console.error(`${failures} falha(s)`);
  throw new Error("testes falharam");
}
console.log("island.ts: todos os testes passaram");
