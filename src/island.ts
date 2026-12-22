// Máquina de formas da ilha: só funções puras (sem DOM, sem Tauri), para serem fáceis de testar.
// O contrato com o núcleo está em docs/INTERFACE.md.

export type RestMode = "capsule" | "line" | "mascot" | "hidden";
export type Theme = "system" | "light" | "dark";
export type Shape = "rest" | "active" | "peek" | "panel" | "confirm";
export type Appearance = {
  theme: Theme;
  rest_mode: RestMode;
  mascot_opacity: number; // 0,2 a 1
  hide_in_fullscreen: boolean;
};
export type OriginX = "left" | "center" | "right";
export type OriginY = "top" | "bottom";
export type Layout = {
  origin_x: OriginX;
  origin_y: OriginY;
  applied?: boolean; // o recorte pedido foi aplicado
  max_width?: number; // área máxima atual da janela (px lógicos)
  max_height?: number;
};
export type Size = { w: number; h: number };

// Sinal do estado mostrado na forma `active` (sem transcrição).
export type Signal = "listening" | "transcribing" | "thinking" | "tool" | "speaking" | "downloading" | "error";

export const DEFAULT_APPEARANCE: Appearance = { theme: "system", rest_mode: "capsule", mascot_opacity: 0.45, hide_in_fullscreen: true };

// Tempos (ms).
export const PEEK_DELAY_MS = 250; // mouse parado antes de abrir o peek
export const PEEK_LEAVE_MS = 400; // tolerância ao sair, para não piscar
export const LINGER_MS = 1500; // volta a rest depois do fim da interação por voz
export const ERROR_MS = 6000; // mensagem curta de erro em `active`
export const DRAG_PX = 4; // movimento mínimo para virar arrasto no mascote
export const MIN_OPACITY = 0.2;

// Medidas (px lógicos).
// O painel tem tamanho fixo: trocar de página não mexe na ilha.
export const PANEL_W = 720;
export const PANEL_H = 430;
export const PEEK_W = 372;
export const CONFIRM_W = 440;
export const MAX_H = 448; // janela (480) menos as folgas

export interface Geometry {
  w: number; // largura visível
  h: number; // altura visível
  radius: number;
  padX: number; // folga lateral (sombra / área de mouse)
  near: number; // folga do lado da borda de origem (cima ou baixo)
  far: number; // folga do lado oposto
  attached: boolean; // encostada na borda de cima: só os cantos de baixo são redondos
}

export interface ShapeInputs {
  confirm: boolean; // confirmação na tela (ou o resultado curto dela)
  panelOpen: boolean; // painel aberto pelo usuário
  hover: boolean; // mouse parado sobre a ilha (já passou a espera)
  signal: Signal | null; // sinal efetivo (erro já expirado vira null)
  lingering: boolean; // fim recente de uma interação por voz
}

// Prioridade: confirm > panel > peek > active > rest.
export function resolveShape(i: ShapeInputs): Shape {
  if (i.confirm) return "confirm";
  if (i.panelOpen) return "panel";
  if (i.hover) return "peek";
  if (i.signal !== null || i.lingering) return "active";
  return "rest";
}

export function clampHeight(contentH: number, maxH = MAX_H): number {
  if (!Number.isFinite(contentH)) return 0;
  return Math.min(Math.max(0, Math.ceil(contentH)), Math.max(0, Math.floor(maxH)));
}

function round(n: number): number {
  return Math.round(n);
}

// Largura da forma `active`: o erro leva uma linha de texto e cresce com ela, até o limite da janela.
// `textW` é a largura medida da mensagem; os 104 px são mascote, ponto e folgas.
export function activeWidth(signal: Signal | null, textW = 0): number {
  if (signal !== "error") return 196;
  return Math.min(448, Math.max(240, Math.ceil(textW) + 104));
}

// `contentH` só conta para peek e confirm (altura natural do conteúdo); `textW`, para o erro;
// `docked`, para o cartão de confirmação com o painel aberto.
export function geometry(
  shape: Shape,
  mode: RestMode,
  signal: Signal | null,
  contentH: number,
  maxH = MAX_H,
  textW = 0,
  docked = false,
): Geometry {
  // O mascote é arrastável, então a ilha dele flutua; nos outros modos ela desce da borda da tela.
  const attached = mode !== "mascot";
  const near = attached ? 0 : 8;
  switch (shape) {
    case "rest":
      switch (mode) {
        case "line":
          return { w: 120, h: 3, radius: 2, padX: 10, near: 0, far: 9, attached: false };
        case "mascot":
          return { w: 52, h: 52, radius: 26, padX: 4, near: 4, far: 4, attached };
        case "hidden":
          return { w: 84, h: 22, radius: 11, padX: 0, near: 0, far: 0, attached };
        default:
          return { w: 84, h: 22, radius: 11, padX: 4, near: 0, far: 6, attached };
      }
    case "active":
      return { w: activeWidth(signal, textW), h: 44, radius: 22, padX: 14, near, far: 18, attached };
    case "peek":
      return { w: PEEK_W, h: Math.max(64, clampHeight(contentH, maxH)), radius: 22, padX: 14, near, far: 20, attached };
    case "panel":
      return { w: PANEL_W, h: clampHeight(PANEL_H, maxH), radius: 20, padX: 16, near, far: 24, attached };
    case "confirm":
      // Com o painel aberto, o cartão aparece dentro dele, sem a ilha mudar de tamanho.
      if (docked) return geometry("panel", mode, signal, contentH, maxH);
      return { w: CONFIRM_W, h: Math.max(96, clampHeight(contentH, maxH)), radius: 20, padX: 16, near, far: 24, attached };
  }
}

// Encolhe a forma para caber na área disponível (tela baixa ou estreita), contando as folgas.
export function fitArea(g: Geometry, area: Size): Geometry {
  return {
    ...g,
    w: Math.max(0, Math.min(g.w, Math.floor(area.w - 2 * g.padX))),
    h: Math.max(0, Math.min(g.h, Math.floor(area.h - g.near - g.far))),
  };
}

// Tamanho da janela pedido ao núcleo: área visível mais as folgas. `rest` oculto não ocupa nada.
export function windowSize(g: Geometry, shape: Shape, mode: RestMode): Size {
  if (shape === "rest" && mode === "hidden") return { w: 0, h: 0 };
  return { w: round(g.w + 2 * g.padX), h: round(g.h + g.near + g.far) };
}

export interface LayoutPlan {
  grow: Size | null; // chamada antes de animar
  shrink: Size | null; // chamada depois de animar
}

// Crescer: chama, espera, anima. Encolher: anima, chama. Um tamanho misto (mais largo e mais baixo)
// faz as duas coisas, para a janela nunca ser menor que a ilha durante a animação.
// `current` é o último tamanho pedido ao núcleo (null antes da primeira chamada).
export function planLayout(current: Size | null, target: Size): LayoutPlan {
  if (current === null) return { grow: target, shrink: null };
  const big: Size = { w: Math.max(current.w, target.w), h: Math.max(current.h, target.h) };
  const grow = big.w !== current.w || big.h !== current.h ? big : null;
  const shrink = big.w !== target.w || big.h !== target.h ? target : null;
  return { grow, shrink };
}

export function exceedsDrag(dx: number, dy: number): boolean {
  return Math.hypot(dx, dy) >= DRAG_PX;
}

export function clampOpacity(v: number): number {
  if (!Number.isFinite(v)) return DEFAULT_APPEARANCE.mascot_opacity;
  return Math.min(1, Math.max(MIN_OPACITY, v));
}

export function normalizeAppearance(a: Partial<Appearance> | null | undefined): Appearance {
  const modes: RestMode[] = ["capsule", "line", "mascot", "hidden"];
  const themes: Theme[] = ["system", "light", "dark"];
  const theme = a?.theme !== undefined && themes.includes(a.theme) ? a.theme : DEFAULT_APPEARANCE.theme;
  const mode = a?.rest_mode !== undefined && modes.includes(a.rest_mode) ? a.rest_mode : DEFAULT_APPEARANCE.rest_mode;
  return {
    theme,
    rest_mode: mode,
    mascot_opacity: clampOpacity(a?.mascot_opacity ?? DEFAULT_APPEARANCE.mascot_opacity),
    hide_in_fullscreen: a?.hide_in_fullscreen ?? DEFAULT_APPEARANCE.hide_in_fullscreen,
  };
}

// Tipos de indicador do main.ts que viram sinal. `confirm` tem forma própria e não é sinal.
export function signalFromKind(kind: string, downloading: boolean): Signal | null {
  switch (kind) {
    case "listening":
    case "transcribing":
    case "thinking":
    case "tool":
    case "speaking":
      return kind;
    case "error":
    case "unavailable":
      return "error";
    default:
      return downloading ? "downloading" : null;
  }
}
