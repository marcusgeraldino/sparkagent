import { invoke } from "@tauri-apps/api/core";
import { saveFinished, saveStarted, showFeedback } from "./feedback.js";
import {
  buildModelChoices,
  engineDestination,
  type EngineStatus,
  type ModelChoice,
  type ModelInfo,
  type ProviderId,
} from "./state.js";

// Página "Motor": escolha do motor de IA (CLI ou OpenRouter), do modelo e da chave de API.
// Cada operação de gravação roda uma por vez; a lista de modelos só é pedida quando a página precisa dela,
// e cada motor guarda a sua própria sequência para que uma resposta atrasada nunca apareça em outro.

export type EngineProvider = {
  id: ProviderId;
  name: string;
  kind: "cli" | "api";
  available: boolean;
  detail: string | null;
  model: string;
};

export type EngineOptions = {
  current: ProviderId;
  providers: EngineProvider[];
};

type ModelsState =
  | { kind: "idle" }
  | { kind: "loading" }
  | { kind: "ready"; items: ModelInfo[]; version: number }
  | { kind: "error"; message: string };

type BusyAction =
  | { kind: "switch"; provider: ProviderId }
  | { kind: "save-key"; provider: ProviderId }
  | { kind: "delete-key"; provider: ProviderId };

interface CardRefs {
  li: HTMLLIElement;
  title: HTMLHeadingElement;
  help: HTMLParagraphElement;
  detail: HTMLParagraphElement;
  expandBtn: HTMLButtonElement;
  currentMark: HTMLSpanElement;
  unavailableMark: HTMLSpanElement;
  useBtn: HTMLButtonElement;
  keyWrap: HTMLDivElement | null;
  keyStatus: HTMLParagraphElement | null;
  keyInput: HTMLInputElement | null;
  keySaveBtn: HTMLButtonElement | null;
  keyDeleteBtn: HTMLButtonElement | null;
  modelsWrap: HTMLDivElement;
  modelSelected: HTMLSpanElement;
  modelLoading: HTMLParagraphElement;
  modelErrorWrap: HTMLDivElement;
  modelErrorText: HTMLParagraphElement;
  modelRetryBtn: HTMLButtonElement;
  modelPicker: HTMLDivElement;
  filterInput: HTMLInputElement;
  listbox: HTMLDivElement;
  emptyEl: HTMLParagraphElement;
  moreBtn: HTMLButtonElement;
  // Controle de renderização incremental da lista longa (centenas de modelos do OpenRouter).
  renderedKey: string;
  renderedChoices: ModelChoice[];
  renderedCount: number;
}

const MODEL_PAGE_SIZE = 60;
const HELP_CLI = "Usa o programa instalado e logado no seu computador";
const HELP_API = "Usa a internet com a sua chave, cobrada pelo OpenRouter";

function byId<T extends HTMLElement>(id: string): T {
  const node = document.getElementById(id);
  if (node === null) throw new Error(`Elemento #${id} não encontrado`);
  return node as T;
}

function errorText(err: unknown): string {
  if (typeof err === "string") return err;
  if (err instanceof Error) return err.message;
  return String(err);
}

const listEl = byId<HTMLUListElement>("engine-list");
const pageEl = byId<HTMLElement>("page-engine");

let options: EngineOptions | null = null;
let optionsSeq = 0; // leitura anterior a uma troca não sobrescreve o resultado novo
let loadingOptions = false;
let busy: BusyAction | null = null;
let confirmingDeleteKey = false;
let modelsVersionCounter = 0;
let pageVisible = false;

const cards = new Map<ProviderId, CardRefs>();
const expanded = new Set<ProviderId>();
const draftModels = new Map<ProviderId, string>();
const filters = new Map<ProviderId, string>();
const modelStates = new Map<ProviderId, ModelsState>();
const modelSeqs = new Map<ProviderId, number>();

export function updateEngineDestinations(provider?: ProviderId, providerName?: string): void {
  const text = engineDestination(provider, providerName);
  for (const node of Array.from(document.querySelectorAll<HTMLElement>("[data-engine-dest]"))) {
    if (node.textContent !== text) node.textContent = text;
  }
}

function providerOf(id: ProviderId): EngineProvider | undefined {
  return options?.providers.find((p) => p.id === id);
}

function modelsOf(id: ProviderId): ModelsState {
  return modelStates.get(id) ?? { kind: "idle" };
}

function selectedModelFor(p: EngineProvider): string {
  if (options !== null && p.id === options.current) return p.model;
  return draftModels.get(p.id) ?? p.model;
}

function modelDisplayName(p: EngineProvider, modelId: string): string {
  if (modelId === "") return "Padrão do motor";
  const st = modelsOf(p.id);
  if (st.kind === "ready") {
    const found = st.items.find((m) => m.id === modelId);
    if (found !== undefined) return found.name;
  }
  return modelId;
}

function isModelsOpen(p: EngineProvider): boolean {
  return p.available && (options?.current === p.id || expanded.has(p.id));
}

function createOptionButton(choice: ModelChoice, selectedId: string, tabStopId: string, disabled: boolean, provider: ProviderId): HTMLButtonElement {
  const btn = document.createElement("button");
  btn.type = "button";
  btn.className = "model-opt";
  btn.setAttribute("role", "option");
  btn.dataset.model = choice.id;
  const selected = choice.id === selectedId;
  btn.setAttribute("aria-selected", String(selected));
  btn.setAttribute("aria-disabled", String(disabled));
  btn.tabIndex = choice.id === tabStopId ? 0 : -1;

  const main = document.createElement("span");
  main.className = "model-opt-main";
  const name = document.createElement("span");
  name.className = "model-opt-name";
  name.textContent = choice.name;
  main.append(name);
  if (choice.id !== "" && choice.id !== choice.name) {
    const code = document.createElement("span");
    code.className = "model-opt-id";
    code.textContent = choice.id;
    main.append(code);
  }
  btn.append(main);
  if (choice.detail !== null && choice.detail !== "") {
    const det = document.createElement("span");
    det.className = "model-opt-detail";
    det.textContent = choice.detail;
    btn.append(det);
  }
  btn.addEventListener("click", () => onSelectModel(provider, choice.id));
  return btn;
}

function buildCard(p: EngineProvider): CardRefs {
  const li = document.createElement("li");
  li.className = "card engine-card";
  li.dataset.engine = p.id;

  const head = document.createElement("div");
  head.className = "engine-head";

  const text = document.createElement("div");
  text.className = "row-text";
  const title = document.createElement("h3");
  title.className = "row-title";
  const help = document.createElement("p");
  help.className = "row-help";
  const detail = document.createElement("p");
  detail.className = "row-status error engine-detail";
  detail.hidden = true;
  text.append(title, help, detail);

  const control = document.createElement("div");
  control.className = "row-control";

  const expandBtn = document.createElement("button");
  expandBtn.type = "button";
  expandBtn.className = "btn small engine-expand";
  expandBtn.setAttribute("aria-expanded", "false");
  expandBtn.setAttribute("aria-controls", `engine-models-${p.id}`);
  expandBtn.innerHTML = `<span>Modelo</span><svg class="chevron" viewBox="0 0 12 12" aria-hidden="true"><path d="M2.5 4.5 6 8l3.5-3.5"/></svg>`;
  expandBtn.addEventListener("click", () => toggleExpand(p.id));

  const currentMark = document.createElement("span");
  currentMark.className = "voice-current engine-current";
  currentMark.tabIndex = -1; // recebe o foco quando o botão Usar some
  currentMark.textContent = "Em uso";

  const unavailableMark = document.createElement("span");
  unavailableMark.className = "engine-unavailable";
  unavailableMark.textContent = "Indisponível";

  const useBtn = document.createElement("button");
  useBtn.type = "button";
  useBtn.className = "btn small engine-use";
  useBtn.textContent = "Usar";
  useBtn.addEventListener("click", () => void useProvider(p.id));

  control.append(expandBtn, currentMark, unavailableMark, useBtn);
  head.append(text, control);
  li.append(head);

  let keyWrap: HTMLDivElement | null = null;
  let keyStatus: HTMLParagraphElement | null = null;
  let keyInput: HTMLInputElement | null = null;
  let keySaveBtn: HTMLButtonElement | null = null;
  let keyDeleteBtn: HTMLButtonElement | null = null;

  if (p.kind === "api") {
    keyWrap = document.createElement("div");
    keyWrap.className = "engine-key";

    keyStatus = document.createElement("p");
    keyStatus.className = "row-help engine-key-status";

    const keyRow = document.createElement("div");
    keyRow.className = "engine-key-row";

    keyInput = document.createElement("input");
    keyInput.type = "password";
    keyInput.className = "engine-input engine-key-input";
    keyInput.autocomplete = "off";
    keyInput.spellcheck = false;
    keyInput.setAttribute("autocapitalize", "off");
    keyInput.setAttribute("aria-label", `Chave da API do ${p.name}`);
    keyInput.addEventListener("keydown", (e) => {
      if (e.key === "Enter" && !e.isComposing) {
        e.preventDefault();
        e.stopPropagation();
        void saveApiKey(p.id);
      }
    });

    keySaveBtn = document.createElement("button");
    keySaveBtn.type = "button";
    keySaveBtn.className = "btn small primary engine-key-save";
    keySaveBtn.textContent = "Salvar chave";
    keySaveBtn.addEventListener("click", () => void saveApiKey(p.id));

    keyDeleteBtn = document.createElement("button");
    keyDeleteBtn.type = "button";
    keyDeleteBtn.className = "btn small engine-key-delete";
    keyDeleteBtn.textContent = "Apagar chave";
    keyDeleteBtn.addEventListener("click", () => onDeleteKeyClick(p.id));
    keyDeleteBtn.addEventListener("blur", () => setConfirmingDeleteKey(false));

    keyRow.append(keyInput, keySaveBtn, keyDeleteBtn);
    keyWrap.append(keyStatus, keyRow);
    li.append(keyWrap);
  }

  const modelsWrap = document.createElement("div");
  modelsWrap.className = "engine-models";
  modelsWrap.id = `engine-models-${p.id}`;
  modelsWrap.hidden = true;

  const modelHead = document.createElement("div");
  modelHead.className = "engine-model-head";
  const modelLabel = document.createElement("span");
  modelLabel.className = "engine-model-label";
  modelLabel.textContent = "Modelo";
  const modelSelected = document.createElement("span");
  modelSelected.className = "engine-model-selected";
  modelHead.append(modelLabel, modelSelected);

  const modelLoading = document.createElement("p");
  modelLoading.className = "engine-model-state";
  modelLoading.setAttribute("role", "status");
  modelLoading.textContent = "Carregando…";
  modelLoading.hidden = true;

  const modelErrorWrap = document.createElement("div");
  modelErrorWrap.className = "engine-model-error";
  modelErrorWrap.hidden = true;
  const modelErrorText = document.createElement("p");
  modelErrorText.className = "row-status error engine-model-error-text";
  const modelRetryBtn = document.createElement("button");
  modelRetryBtn.type = "button";
  modelRetryBtn.className = "btn small engine-model-retry";
  modelRetryBtn.textContent = "Tentar de novo";
  modelRetryBtn.addEventListener("click", () => void loadModels(p.id, true));
  modelErrorWrap.append(modelErrorText, modelRetryBtn);

  const modelPicker = document.createElement("div");
  modelPicker.className = "engine-model-picker";
  modelPicker.hidden = true;

  const filterInput = document.createElement("input");
  filterInput.type = "search";
  filterInput.className = "engine-input engine-filter";
  filterInput.placeholder = "Filtrar modelos";
  filterInput.autocomplete = "off";
  filterInput.spellcheck = false;
  filterInput.setAttribute("aria-label", `Filtrar modelos de ${p.name}`);
  filterInput.addEventListener("input", () => {
    filters.set(p.id, filterInput.value);
    const current = providerOf(p.id);
    if (current !== undefined) renderModelList(cards.get(p.id)!, current, true);
  });
  filterInput.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && filterInput.value !== "") {
      // Limpa o filtro sem fechar o painel de configurações.
      e.preventDefault();
      e.stopPropagation();
      filterInput.value = "";
      filters.set(p.id, "");
      const current = providerOf(p.id);
      if (current !== undefined) renderModelList(cards.get(p.id)!, current, true);
    } else if (e.key === "ArrowDown") {
      const target =
        listbox.querySelector<HTMLButtonElement>('.model-opt[tabindex="0"]') ??
        listbox.querySelector<HTMLButtonElement>(".model-opt");
      if (target !== null) {
        e.preventDefault();
        target.focus();
      }
    }
  });

  const listbox = document.createElement("div");
  listbox.className = "model-list";
  listbox.setAttribute("role", "listbox");
  listbox.setAttribute("aria-label", `Modelos de ${p.name}`);
  listbox.addEventListener(
    "scroll",
    () => {
      if (listbox.scrollTop + listbox.clientHeight >= listbox.scrollHeight - 48) {
        const current = providerOf(p.id);
        if (current !== undefined) appendMoreModels(cards.get(p.id)!, current);
      }
    },
    { passive: true },
  );
  listbox.addEventListener("keydown", (e) => onListboxKeyDown(e, p.id));

  const moreBtn = document.createElement("button");
  moreBtn.type = "button";
  moreBtn.className = "model-more";
  moreBtn.hidden = true;
  moreBtn.addEventListener("click", () => {
    const current = providerOf(p.id);
    if (current !== undefined) appendMoreModels(cards.get(p.id)!, current);
  });

  const emptyEl = document.createElement("p");
  emptyEl.className = "engine-model-empty";
  emptyEl.textContent = "Nenhum modelo encontrado.";
  emptyEl.hidden = true;

  modelPicker.append(filterInput, listbox, emptyEl);
  modelsWrap.append(modelHead, modelLoading, modelErrorWrap, modelPicker);
  li.append(modelsWrap);

  return {
    li,
    title,
    help,
    detail,
    expandBtn,
    currentMark,
    unavailableMark,
    useBtn,
    keyWrap,
    keyStatus,
    keyInput,
    keySaveBtn,
    keyDeleteBtn,
    modelsWrap,
    modelSelected,
    modelLoading,
    modelErrorWrap,
    modelErrorText,
    modelRetryBtn,
    modelPicker,
    filterInput,
    listbox,
    emptyEl,
    moreBtn,
    renderedKey: "",
    renderedChoices: [],
    renderedCount: 0,
  };
}

function onListboxKeyDown(e: KeyboardEvent, provider: ProviderId): void {
  const card = cards.get(provider);
  const p = providerOf(provider);
  if (card === undefined || p === undefined) return;
  const opts = (): HTMLButtonElement[] => Array.from(card.listbox.querySelectorAll<HTMLButtonElement>(".model-opt"));
  const items = opts();
  const at = items.findIndex((el) => el === document.activeElement);
  if (at < 0) return;

  let next = at;
  if (e.key === "ArrowDown") {
    if (at === items.length - 1 && card.renderedCount < card.renderedChoices.length) {
      appendMoreModels(card, p);
    }
    const updated = opts();
    next = Math.min(updated.length - 1, at + 1);
    if (next !== at) {
      e.preventDefault();
      moveOptionFocus(updated, next);
    }
    return;
  }
  if (e.key === "ArrowUp") {
    e.preventDefault();
    if (at === 0) card.filterInput.focus();
    else moveOptionFocus(items, at - 1);
  } else if (e.key === "Home") {
    e.preventDefault();
    moveOptionFocus(items, 0);
  } else if (e.key === "End") {
    e.preventDefault();
    moveOptionFocus(items, items.length - 1);
  }
}

function moveOptionFocus(items: HTMLButtonElement[], index: number): void {
  for (let i = 0; i < items.length; i++) items[i].tabIndex = i === index ? 0 : -1;
  items[index]?.focus();
}

function syncMoreButton(card: CardRefs): void {
  const left = card.renderedChoices.length - card.renderedCount;
  if (left > 0) {
    card.moreBtn.textContent = `Mostrar mais (${left} restantes)`;
    card.moreBtn.hidden = false;
    if (card.moreBtn.parentElement !== card.listbox) card.listbox.append(card.moreBtn);
  } else {
    card.moreBtn.hidden = true;
    card.moreBtn.remove();
  }
}

function appendMoreModels(card: CardRefs, p: EngineProvider): void {
  if (card.renderedCount >= card.renderedChoices.length) return;
  const selectedId = selectedModelFor(p);
  const disabled = busy !== null;
  const nextEnd = Math.min(card.renderedChoices.length, card.renderedCount + MODEL_PAGE_SIZE);
  const frag = document.createDocumentFragment();
  for (let i = card.renderedCount; i < nextEnd; i++) {
    frag.append(createOptionButton(card.renderedChoices[i], selectedId, "__none__", disabled, p.id));
  }
  card.moreBtn.remove();
  card.listbox.append(frag);
  card.renderedCount = nextEnd;
  syncMoreButton(card);
}

function renderModelList(card: CardRefs, p: EngineProvider, resetScroll = false): void {
  const st = modelsOf(p.id);
  if (st.kind !== "ready") return;
  const filter = filters.get(p.id) ?? "";
  const selectedId = selectedModelFor(p);
  const disabled = busy !== null;
  const listKey = `${st.version}|${p.model}|${filter}`;

  if (card.renderedKey !== listKey) {
    card.renderedKey = listKey;
    card.renderedChoices = buildModelChoices(st.items, p.model, filter);
    const limit = Math.min(card.renderedChoices.length, MODEL_PAGE_SIZE);
    card.renderedCount = limit;

    const hasSelected = card.renderedChoices.slice(0, limit).some((c) => c.id === selectedId);
    const tabStopId = hasSelected ? selectedId : (card.renderedChoices[0]?.id ?? "");

    const frag = document.createDocumentFragment();
    for (let i = 0; i < limit; i++) {
      frag.append(createOptionButton(card.renderedChoices[i], selectedId, tabStopId, disabled, p.id));
    }
    // Recriar os botões derruba o foco no body: devolve para a mesma opção ou, se ela sumiu, para a do Tab.
    const focused = document.activeElement;
    const focusedModel =
      focused instanceof HTMLElement && card.listbox.contains(focused) ? (focused.dataset.model ?? tabStopId) : null;
    card.listbox.replaceChildren(frag);
    syncMoreButton(card);
    if (resetScroll) card.listbox.scrollTop = 0;
    card.emptyEl.hidden = card.renderedChoices.length > 0;
    card.listbox.hidden = card.renderedChoices.length === 0;
    if (focusedModel !== null) {
      const items = Array.from(card.listbox.querySelectorAll<HTMLButtonElement>(".model-opt"));
      const same = items.findIndex((b) => b.dataset.model === focusedModel);
      moveOptionFocus(items, same >= 0 ? same : Math.max(0, items.findIndex((b) => b.tabIndex === 0)));
    }
    return;
  }

  // Mesma lista: atualiza só a seleção e o estado ocupado, sem destruir os nós nem mover o foco.
  const optionButtons = Array.from(card.listbox.querySelectorAll<HTMLButtonElement>(".model-opt"));
  const activeInList = document.activeElement !== null && card.listbox.contains(document.activeElement);
  const selectedRendered = optionButtons.some((b) => b.dataset.model === selectedId);
  for (let i = 0; i < optionButtons.length; i++) {
    const b = optionButtons[i];
    const isSel = b.dataset.model === selectedId;
    b.setAttribute("aria-selected", String(isSel));
    b.setAttribute("aria-disabled", String(disabled));
    if (!activeInList) {
      b.tabIndex = selectedRendered ? (isSel ? 0 : -1) : (i === 0 ? 0 : -1);
    }
  }
}

function renderCard(p: EngineProvider): void {
  let card = cards.get(p.id);
  if (card === undefined) {
    card = buildCard(p);
    cards.set(p.id, card);
  }
  const isCurrent = options?.current === p.id;
  const switchingThis = busy?.kind === "switch" && busy.provider === p.id;
  const open = isModelsOpen(p);

  card.li.classList.toggle("current", isCurrent);
  card.li.classList.toggle("unavailable", !p.available);
  card.title.textContent = p.name;
  card.help.textContent = p.kind === "api" ? HELP_API : HELP_CLI;

  const showDetail = !p.available && p.detail !== null && p.detail !== "";
  card.detail.textContent = showDetail ? (p.detail ?? "") : "";
  card.detail.hidden = !showDetail;

  card.currentMark.hidden = !isCurrent;
  card.unavailableMark.hidden = isCurrent || p.available;
  card.useBtn.hidden = isCurrent || !p.available;
  if (!card.useBtn.hidden) {
    const label = switchingThis ? "Trocando…" : "Usar";
    card.useBtn.textContent = label;
    card.useBtn.setAttribute("aria-label", `${p.name}: ${label}`);
    card.useBtn.setAttribute("aria-disabled", String(busy !== null));
  }

  card.expandBtn.hidden = isCurrent || !p.available;
  if (!card.expandBtn.hidden) {
    const isExp = expanded.has(p.id);
    card.expandBtn.setAttribute("aria-expanded", String(isExp));
    card.expandBtn.setAttribute("aria-label", isExp ? `Recolher modelos de ${p.name}` : `Escolher modelo de ${p.name}`);
  }

  if (card.keyWrap !== null && card.keyStatus !== null && card.keyInput !== null && card.keySaveBtn !== null && card.keyDeleteBtn !== null) {
    const savingKey = busy?.kind === "save-key" && busy.provider === p.id;
    const deletingKey = busy?.kind === "delete-key" && busy.provider === p.id;
    card.keyStatus.textContent = p.available
      ? "Chave guardada no Gerenciador de Credenciais do Windows."
      : "A chave fica só no Gerenciador de Credenciais do Windows.";
    card.keyInput.placeholder = p.available ? "Nova chave para substituir" : "Cole a chave do OpenRouter";
    card.keyInput.readOnly = savingKey || deletingKey;

    card.keySaveBtn.textContent = savingKey ? "Salvando…" : "Salvar chave";
    card.keySaveBtn.setAttribute("aria-disabled", String(busy !== null));

    const deleteLabel = deletingKey ? "Apagando…" : confirmingDeleteKey ? "Apagar chave mesmo?" : "Apagar chave";
    card.keyDeleteBtn.textContent = deleteLabel;
    card.keyDeleteBtn.disabled = !p.available;
    card.keyDeleteBtn.setAttribute("aria-disabled", String(!p.available || busy !== null));
  }

  card.modelsWrap.hidden = !open;
  if (!open) return;

  const chosen = selectedModelFor(p);
  const chosenLabel = switchingThis ? "Trocando…" : modelDisplayName(p, chosen);
  card.modelSelected.textContent = chosenLabel;
  card.modelSelected.title = chosenLabel;

  const st = modelsOf(p.id);
  card.modelsWrap.setAttribute("aria-busy", String(st.kind === "loading" || switchingThis));
  card.modelLoading.hidden = st.kind !== "loading";
  card.modelErrorWrap.hidden = st.kind !== "error";
  if (st.kind === "error") card.modelErrorText.textContent = st.message;
  card.modelPicker.hidden = st.kind !== "ready";
  if (st.kind === "ready") renderModelList(card, p);
}

function render(): void {
  if (options === null) return;
  for (const p of options.providers) {
    renderCard(p);
    const card = cards.get(p.id)!;
    if (card.li.parentElement !== listEl) listEl.append(card.li);
  }
  const cur = providerOf(options.current);
  if (cur !== undefined) updateEngineDestinations(cur.id, cur.name);
}

function ensureModels(provider: ProviderId): void {
  const p = providerOf(provider);
  if (p === undefined || !p.available) return;
  const st = modelsOf(provider);
  if (st.kind === "idle") void loadModels(provider, false);
}

function invalidateModels(provider: ProviderId): void {
  modelSeqs.set(provider, (modelSeqs.get(provider) ?? 0) + 1);
  modelStates.set(provider, { kind: "idle" });
  const card = cards.get(provider);
  if (card !== undefined) card.renderedKey = "";
}

async function loadModels(provider: ProviderId, force: boolean): Promise<void> {
  const st = modelsOf(provider);
  if (!force && (st.kind === "loading" || st.kind === "ready")) return;
  const mine = (modelSeqs.get(provider) ?? 0) + 1;
  modelSeqs.set(provider, mine);
  modelStates.set(provider, { kind: "loading" });
  const before = providerOf(provider);
  if (before !== undefined) renderCard(before);
  try {
    const items = await invoke<ModelInfo[]>("engine_models", { provider });
    if (mine !== modelSeqs.get(provider)) return; // resposta atrasada descartada
    modelStates.set(provider, { kind: "ready", items, version: ++modelsVersionCounter });
  } catch (err) {
    if (mine !== modelSeqs.get(provider)) return;
    modelStates.set(provider, { kind: "error", message: errorText(err) });
  }
  const after = providerOf(provider);
  if (after !== undefined) renderCard(after);
}

function toggleExpand(provider: ProviderId): void {
  if (expanded.has(provider)) {
    expanded.delete(provider);
  } else {
    expanded.add(provider);
    ensureModels(provider);
  }
  const p = providerOf(provider);
  if (p !== undefined) renderCard(p);
}

function onSelectModel(provider: ProviderId, modelId: string): void {
  if (busy !== null || options === null) return;
  const p = providerOf(provider);
  if (p === undefined || !p.available) return;
  if (options.current === provider) {
    if (modelId === p.model) return;
    void applyEngine(provider, modelId, false);
    return;
  }
  // Motor ainda não ativo: guarda a escolha até o usuário clicar em "Usar".
  draftModels.set(provider, modelId);
  renderCard(p);
}

async function useProvider(provider: ProviderId): Promise<void> {
  if (busy !== null || options === null) return;
  const p = providerOf(provider);
  if (p === undefined || !p.available || options.current === provider) return;
  const model = draftModels.get(provider) ?? p.model;
  await applyEngine(provider, model, true);
}

async function applyEngine(provider: ProviderId, model: string, focusCurrent: boolean): Promise<void> {
  if (busy !== null) return;
  busy = { kind: "switch", provider };
  optionsSeq++;
  saveStarted("engine");
  render();
  let failure: string | null = null;
  let switched = false;
  try {
    options = await invoke<EngineOptions>("set_engine", { provider, model });
    draftModels.delete(provider);
    expanded.delete(provider);
    switched = true;
  } catch (err) {
    failure = errorText(err);
  }
  busy = null;
  saveFinished("engine", failure);
  render();
  if (switched) {
    if (focusCurrent) cards.get(provider)?.currentMark.focus({ preventScroll: true });
    if (pageVisible) ensureModels(provider);
  }
}

function setConfirmingDeleteKey(on: boolean): void {
  if (confirmingDeleteKey === on) return;
  confirmingDeleteKey = on;
  const p = providerOf("openrouter");
  if (p !== undefined) renderCard(p);
}

function onDeleteKeyClick(provider: ProviderId): void {
  if (busy !== null) return;
  const p = providerOf(provider);
  if (p === undefined || !p.available) return;
  if (confirmingDeleteKey) void deleteApiKey(provider);
  else setConfirmingDeleteKey(true);
}

async function saveApiKey(provider: ProviderId): Promise<void> {
  if (busy !== null) return;
  const card = cards.get(provider);
  if (card === undefined || card.keyInput === null) return;
  // A chave fica apenas nesta variável local e sai do campo assim que o núcleo confirma.
  const key = card.keyInput.value.trim();
  if (key === "") {
    showFeedback("Informe a chave do OpenRouter.", "error");
    card.keyInput.focus();
    return;
  }
  confirmingDeleteKey = false;
  busy = { kind: "save-key", provider };
  optionsSeq++;
  saveStarted("engine");
  render();
  let failure: string | null = null;
  let saved = false;
  try {
    options = await invoke<EngineOptions>("set_api_key", { provider, key });
    card.keyInput.value = "";
    invalidateModels(provider);
    saved = true;
  } catch (err) {
    failure = errorText(err);
  }
  busy = null;
  saveFinished("engine", failure);
  render();
  if (saved && pageVisible && options !== null) {
    const p = providerOf(provider);
    if (p !== undefined && isModelsOpen(p)) ensureModels(provider);
  }
}

async function deleteApiKey(provider: ProviderId): Promise<void> {
  if (busy !== null) return;
  confirmingDeleteKey = false;
  busy = { kind: "delete-key", provider };
  optionsSeq++;
  saveStarted("engine");
  render();
  let failure: string | null = null;
  try {
    options = await invoke<EngineOptions>("set_api_key", { provider, key: null });
    invalidateModels(provider);
    expanded.delete(provider);
    draftModels.delete(provider);
  } catch (err) {
    failure = errorText(err);
  }
  busy = null;
  saveFinished("engine", failure);
  render();
}

export async function loadEngines(): Promise<void> {
  const mine = ++optionsSeq;
  loadingOptions = true;
  try {
    const next = await invoke<EngineOptions>("engine_options");
    if (mine !== optionsSeq) return;
    options = next;
    render();
    if (pageVisible) ensureModels(next.current);
  } catch (err) {
    if (mine === optionsSeq) showFeedback(`Não foi possível ler os motores: ${errorText(err)}`, "error");
  } finally {
    if (mine === optionsSeq) loadingOptions = false;
  }
}

export function onEnginePageVisible(visible: boolean): void {
  pageVisible = visible;
  if (!visible) {
    clearUnsavedKey();
    render();
    return;
  }
  if (options === null) {
    if (!loadingOptions) void loadEngines();
  } else {
    ensureModels(options.current);
  }
}

// Atualiza o estado quando o núcleo publica spark://status (troca, indisponibilidade ou recuperação).
export function onEngineStatus(status: EngineStatus): void {
  updateEngineDestinations(status.provider, status.provider_name);
  if (status.provider === undefined || options === null || busy !== null) return;
  const changedProvider = options.current !== status.provider;
  const model = status.model; // sempre a escolha gravada; "" = padrão do motor
  options = {
    current: status.provider,
    providers: options.providers.map((p) => {
      if (p.id !== status.provider) return p;
      const available =
        status.state === "unavailable"
          ? false
          : status.state === "ready" || status.state === "starting" || status.state === "busy"
            ? true
            : p.available;
      const detail = status.state === "unavailable" ? status.detail : available ? null : p.detail;
      return { ...p, model, available, detail };
    }),
  };
  render();
  if (changedProvider && pageVisible && !pageEl.hidden) ensureModels(status.provider);
}

// Limpa chave não enviada ao sair da página ou fechar o painel para não ficar no DOM em segundo plano.
export function clearUnsavedKey(): void {
  confirmingDeleteKey = false;
  for (const card of cards.values()) {
    if (card.keyInput !== null) card.keyInput.value = "";
  }
}

export function initEngines(): void {
  // Nada é buscado na partida: engine_options entra ao abrir as configurações e engine_models só quando preciso.
}
