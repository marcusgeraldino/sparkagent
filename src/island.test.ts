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
import { applyModelEvent, errorKey, isIdleVoiceError, isNewTurn, reconcileDeadline, type ModelEvent } from "./state.ts";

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
eq("painel largura", geometry("panel", "capsule", null, 300).w, 440);
eq("painel altura segue o conteudo", geometry("panel", "capsule", null, 301.2).h, 302);
eq("painel altura limitada", geometry("panel", "capsule", null, 9999, 600).h, 600);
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
eq("padrao", normalizeAppearance(null), { rest_mode: "capsule", mascot_opacity: 0.45, hide_in_fullscreen: true });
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
eq("área grande não muda", fitArea(g, { w: 480, h: 640 }), g);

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

// Erro de voz sem ninguém usando (saída de áudio some com o monitor em descanso)
eq("erro parado não abre a cápsula", isIdleVoiceError("idle", false), true);
eq("erro durante o uso aparece", isIdleVoiceError("speaking", true), false);
eq("erro na carga (download) aparece", isIdleVoiceError("loading", false), false);
eq("erro já presente ao abrir aparece", isIdleVoiceError(undefined, false), false);

// Erro repetido (achado 6)
eq("mesma mensagem, nova ocorrência", errorKey(1, "x") !== errorKey(2, "x"), true);

if (failures > 0) {
  console.error(`${failures} falha(s)`);
  throw new Error("testes falharam");
}
console.log("island.ts: todos os testes passaram");
