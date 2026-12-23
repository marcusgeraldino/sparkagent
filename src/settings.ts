import { invoke } from "@tauri-apps/api/core";
import { hideFeedback, saveFinished, saveStarted, showFeedback } from "./feedback.js";
import { isFreshRead, queueWrite, withPending, type Write } from "./state.js";
import { cancelCapture, initHotkey, loadHotkey } from "./hotkey.js";
import { clearUnsavedKey, initEngines, loadEngines, onEnginePageVisible } from "./engines.js";
import { initMemory, loadHistory, loadMemory } from "./memory.js";
import { initVoices, loadVoices } from "./voices.js";
import { checkNow, describe, onUpdate, type UpdateStatus } from "./updates.js";

// Menu lateral do painel e as páginas de configurações. Contrato com o núcleo (comandos Tauri e evento
// spark://audio-device). Página nova: um item em .nav e uma seção em .pages (index.html), mais o id em PAGES.

type AudioDevice = { id: string; label: string; is_default: boolean };
type AudioDevices = { outputs: AudioDevice[]; inputs: AudioDevice[] };
// null = padrão do Windows.
type AudioSettings = {
  output_device: string | null;
  input_device: string | null;
  wake_display: boolean;
  screen_vision: boolean;
  memory: boolean;
  history: boolean;
  auto_update_check: boolean;
  auto_update_install: boolean;
};
export type AudioInUse = { output: string; input: string };

export interface SettingsDeps {
  // Chamado sempre que o painel abre ou fecha, para a conversa ser redesenhada.
  onToggle: () => void;
}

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

const panelEl = byId<HTMLElement>("settings");
const titleEl = byId<HTMLElement>("page-title");
const promptEl = byId<HTMLInputElement>("prompt");
const outputSelect = byId<HTMLSelectElement>("audio-output");
const inputSelect = byId<HTMLSelectElement>("audio-input");
const wakeDisplayBox = byId<HTMLInputElement>("wake-display");
const screenVisionBox = byId<HTMLInputElement>("screen-vision");
const memoryBox = byId<HTMLInputElement>("memory-on");
const historyBox = byId<HTMLInputElement>("history-on");
const autoCheckBox = byId<HTMLInputElement>("update-auto-check");
const autoInstallBox = byId<HTMLInputElement>("update-auto-install");
const updateInfoEl = byId<HTMLElement>("update-info");
const updateCheckBtn = byId<HTMLButtonElement>("update-check");
const visionStatusEl = byId<HTMLElement>("screen-vision-status");
const testBtn = byId<HTMLButtonElement>("audio-test");
const refreshBtn = byId<HTMLButtonElement>("audio-refresh");
const inUseEl = byId<HTMLElement>("audio-inuse");
const chatView = byId<HTMLElement>("chat-view");
const tabs = Array.from(document.querySelectorAll<HTMLButtonElement>('[role="tab"]'));

let deps: SettingsDeps | null = null;
let isOpen = false;
let devices: AudioDevices = { outputs: [], inputs: [] };
let settings: AudioSettings = {
  output_device: null,
  input_device: null,
  wake_display: true,
  screen_vision: false,
  memory: true,
  history: false,
  auto_update_check: true,
  auto_update_install: false,
}; // último valor confirmado pelo núcleo
let loaded = false; // preferências lidas ao menos uma vez: antes disso nada é editável
let prefsSeq = 0; // só a última leitura de preferências vale
let devicesSeq = 0; // idem para os dispositivos
let inUseSeq = 0; // o evento de dispositivo em uso é mais novo que uma consulta pendente
let loading = false;
let devicesKnown = false;
let writeGen = 0; // uma leitura iniciada antes de uma gravação é descartada
type SettingsWrite = Write<AudioSettings> & { send: () => Promise<unknown> };
let queue: SettingsWrite[] = [];
let sending: SettingsWrite | null = null;
let idleWaiters: (() => void)[] = [];
let visionError = "";
let testing = false;
let checking = false;
let page: PageId = "engine";

export function isSettingsOpen(): boolean {
  return isOpen;
}

function pendingWrites(): SettingsWrite[] {
  return sending === null ? queue : [sending, ...queue];
}

// Os controles não são desabilitados durante a gravação (tiraria o foco): as gravações entram em fila.
function syncControls(): void {
  outputSelect.disabled = !loaded;
  inputSelect.disabled = !loaded;
  wakeDisplayBox.disabled = !loaded;
  screenVisionBox.disabled = !loaded;
  memoryBox.disabled = !loaded;
  historyBox.disabled = !loaded;
  autoCheckBox.disabled = !loaded;
  autoInstallBox.disabled = !loaded;
  updateCheckBtn.disabled = checking;
  testBtn.disabled = testing;
  refreshBtn.disabled = loading;
}

// Preenche um select: "Padrão do Windows (…)" com valor vazio (= null), depois os dispositivos.
// Se o dispositivo salvo não está conectado, mantém uma opção que o representa.
function fillSelect(
  select: HTMLSelectElement,
  list: AudioDevice[],
  current: string | null,
): void {
  select.replaceChildren();
  const systemDefault = list.find((d) => d.is_default);
  const defaultLabel =
    systemDefault !== undefined
      ? `Padrão do Windows (${systemDefault.label})`
      : "Padrão do Windows";
  select.append(new Option(defaultLabel, ""));
  for (const d of list) select.append(new Option(d.label, d.id));
  if (current !== null && !list.some((d) => d.id === current)) {
    select.append(new Option(devicesKnown ? "Dispositivo indisponível" : "Carregando…", current));
  }
  select.value = current ?? "";
  select.title = select.selectedOptions[0]?.text ?? ""; // nome comprido: inteiro na dica
}

function renderSelects(): void {
  const shown = withPending(settings, pendingWrites());
  fillSelect(outputSelect, devices.outputs, shown.output_device);
  fillSelect(inputSelect, devices.inputs, shown.input_device);
}

// A Visão só conta como mudada com a resposta do próprio comando; até lá, diz o que está acontecendo.
function renderVisionStatus(): void {
  const pending = pendingWrites().filter((w) => w.field === "screen_vision");
  const last = pending[pending.length - 1];
  const text = last === undefined ? visionError : last.patch.screen_vision === true ? "Ligando…" : "Desligando…";
  visionStatusEl.textContent = text;
  visionStatusEl.hidden = text === "";
  visionStatusEl.classList.toggle("error", last === undefined);
  screenVisionBox.setAttribute("aria-busy", String(last !== undefined));
}

function renderControls(): void {
  renderSelects();
  const shown = withPending(settings, pendingWrites());
  wakeDisplayBox.checked = shown.wake_display;
  screenVisionBox.checked = shown.screen_vision;
  memoryBox.checked = shown.memory;
  historyBox.checked = shown.history;
  autoCheckBox.checked = shown.auto_update_check;
  autoInstallBox.checked = shown.auto_update_install;
  renderVisionStatus();
}

// Preferências e dispositivos são lidos separadamente: a enumeração de áudio pode demorar.
async function loadSettings(): Promise<void> {
  const seq = ++prefsSeq;
  const gen = writeGen; // antes de esperar: uma gravação feita durante a espera também invalida
  await whenIdle();
  try {
    const current = await invoke<AudioSettings>("get_settings");
    if (seq !== prefsSeq || !isFreshRead(gen, writeGen)) return; // uma gravação venceu
    settings = current;
    loaded = true;
    renderControls();
    syncControls();
  } catch (err) {
    if (seq === prefsSeq) showFeedback(`Não foi possível ler as configurações: ${errorText(err)}`, "error");
  }
}

async function loadDevices(announce: boolean): Promise<void> {
  const seq = ++devicesSeq;
  loading = true;
  syncControls();
  try {
    const list = await invoke<AudioDevices>("audio_devices");
    if (seq !== devicesSeq) return;
    devices = list;
    devicesKnown = true;
    renderSelects();
    if (announce) showFeedback("Lista atualizada", "ok");
  } catch (err) {
    if (seq !== devicesSeq) return;
    showFeedback(`Não foi possível ler os dispositivos: ${errorText(err)}`, "error");
  } finally {
    if (seq === devicesSeq) {
      loading = false;
      syncControls();
    }
  }
}

// Os dispositivos em uso podem ter sido publicados antes de a interface escutar.
async function loadInUse(): Promise<void> {
  const seq = inUseSeq;
  try {
    const current = await invoke<AudioInUse | null>("audio_in_use");
    if (current !== null && seq === inUseSeq) showInUse(current);
  } catch (err) {
    console.error("audio_in_use falhou:", errorText(err));
  }
}

function whenIdle(): Promise<void> {
  if (sending === null && queue.length === 0) return Promise.resolve();
  return new Promise((resolve) => idleWaiters.push(resolve));
}

// Grava só o que mudou, em fila. `first`: passa na frente (desligar a Visão).
function write(field: keyof AudioSettings, patch: Partial<AudioSettings>, send: () => Promise<unknown>, first = false): void {
  writeGen++;
  queue = queueWrite<AudioSettings, SettingsWrite>(queue, { field, patch, send }, first);
  if (field === "screen_vision") visionError = "";
  saveStarted(field);
  renderControls();
  void drain();
}

// Texto da falha no cabeçalho. O da Visão diz o estado real; lá cabe pouco, e o motivo fica no cartão.
function failureText(w: SettingsWrite, err: unknown): string {
  if (w.field !== "screen_vision") return errorText(err);
  const still = `A captura de tela continua ${settings.screen_vision ? "ligada" : "desligada"}`;
  visionError = `Não foi possível ${w.patch.screen_vision === true ? "ligar" : "desligar"}. ${still}. (${errorText(err)})`;
  return still;
}

async function drain(): Promise<void> {
  if (sending !== null) return;
  while (queue.length > 0) {
    const w = queue[0];
    queue = queue.slice(1);
    sending = w;
    let failure: unknown = null;
    try {
      await w.send();
      settings = { ...settings, ...w.patch };
    } catch (err) {
      failure = err;
    }
    sending = null;
    // Com um valor mais novo do mesmo campo na fila, o desfecho que vale é o dele.
    if (!queue.some((next) => next.field === w.field)) {
      saveFinished(w.field, failure === null ? null : failureText(w, failure));
    }
    renderControls(); // o que falhou volta ao estado real
  }
  for (const resolve of idleWaiters.splice(0)) resolve();
}

function savePatch(field: keyof AudioSettings, patch: Partial<AudioSettings>): void {
  const first = field === "screen_vision" && patch.screen_vision === false;
  write(field, patch, () => invoke("set_settings", { settings: patch }), first);
}

function changeDevice(kind: "output" | "input"): void {
  const select = kind === "output" ? outputSelect : inputSelect;
  const value = select.value === "" ? null : select.value;
  select.title = select.selectedOptions[0]?.text ?? "";
  if (kind === "output") savePatch("output_device", { output_device: value });
  else savePatch("input_device", { input_device: value });
}

function changeUpdateOptions(
  field: "auto_update_check" | "auto_update_install",
  patch: Partial<Pick<AudioSettings, "auto_update_check" | "auto_update_install">>,
): void {
  // O comando pede os dois: o que não mudou vem do último valor aceito, no momento do envio.
  write(field, patch, () =>
    invoke("set_update_options", {
      autoCheck: patch.auto_update_check ?? settings.auto_update_check,
      autoInstall: patch.auto_update_install ?? settings.auto_update_install,
    }),
  );
}

function renderUpdateInfo(s: UpdateStatus): void {
  let text = `Versão atual: ${s.current}`;
  if (s.message !== null) text += ` · ${s.message}`;
  else if (s.version !== null) text += ` · v${s.version} disponível`;
  else if (s.up_to_date) text += " · atualizado";
  updateInfoEl.textContent = text;
  updateInfoEl.title = text;
  if (s.phase === "checking") updateInfoEl.textContent = `Versão atual: ${s.current} · verificando…`;
}

async function checkForUpdates(): Promise<void> {
  checking = true;
  syncControls();
  hideFeedback();
  try {
    const s = await checkNow();
    // Erro, versão nova ou "já está na mais recente" aparecem na linha de versão; a faixa trata o resto.
    if (s.message === null && s.version !== null) showFeedback(describe(s), "ok");
  } catch (err) {
    showFeedback(`Não foi possível verificar: ${errorText(err)}`, "error");
  } finally {
    checking = false;
    syncControls();
  }
}

async function playTest(): Promise<void> {
  testing = true;
  syncControls();
  hideFeedback();
  try {
    await invoke("test_output");
    showFeedback("Teste de som enviado", "ok");
  } catch (err) {
    showFeedback(`Teste de som falhou: ${errorText(err)}`, "error");
  } finally {
    testing = false;
    syncControls();
  }
}

export type PageId = "engine" | "appearance" | "audio" | "voice" | "vision" | "memory" | "shortcuts" | "updates";
type NavId = "chat" | PageId;
const PAGES: PageId[] = ["engine", "appearance", "audio", "voice", "vision", "memory", "shortcuts", "updates"];
const NAV: NavId[] = ["chat", ...PAGES];

// Marca o item do menu e o título da página.
function showNav(id: NavId, focusTab: boolean): void {
  for (const tab of tabs) {
    const on = tab.id === `tab-${id}`;
    tab.setAttribute("aria-selected", String(on));
    tab.tabIndex = on ? 0 : -1;
    if (!on) continue;
    titleEl.textContent = tab.title;
    if (focusTab) tab.focus();
  }
}

// Vai para um item do menu: a conversa ou uma página de configurações.
function goTo(id: NavId, focusTab: boolean): void {
  if (id !== "chat") return openSettings(id);
  closeSettings();
  if (focusTab) showNav("chat", true);
}

// Mostra uma página (as outras ficam escondidas); o painel não muda de tamanho.
export function selectPage(id: PageId, focusTab = false): void {
  page = id;
  cancelCapture();
  showNav(id, focusTab);
  for (const p of PAGES) byId<HTMLElement>(`page-${p}`).hidden = p !== id;
  onEnginePageVisible(id === "engine");
  hideFeedback();
  deps?.onToggle();
}

export function openSettings(id: PageId = page): void {
  if (isOpen) {
    selectPage(id, true);
    return;
  }
  isOpen = true;
  chatView.hidden = true;
  panelEl.hidden = false;
  selectPage(id, true);
  void loadEngines();
  void loadSettings();
  void loadDevices(false);
  void loadInUse();
  void loadVoices();
  void loadHotkey();
  void loadMemory();
  void loadHistory();
}

export function closeSettings(): void {
  if (!isOpen) return;
  isOpen = false;
  cancelCapture();
  onEnginePageVisible(false);
  clearUnsavedKey();
  const active = document.activeElement;
  const hadFocus = panelEl.contains(active) || tabs.some((tab) => tab === active);
  panelEl.hidden = true;
  chatView.hidden = false;
  showNav("chat", false);
  if (hadFocus) promptEl.focus({ preventScroll: true });
  deps?.onToggle();
}

function onTabKey(e: KeyboardEvent): void {
  const i = NAV.indexOf(isOpen ? page : "chat");
  let next = i;
  if (e.key === "ArrowDown") next = (i + 1) % NAV.length;
  else if (e.key === "ArrowUp") next = (i + NAV.length - 1) % NAV.length;
  else if (e.key === "Home") next = 0;
  else if (e.key === "End") next = NAV.length - 1;
  else return;
  e.preventDefault();
  goTo(NAV[next], true);
}

export function toggleSettings(): void {
  if (isOpen) closeSettings();
  else openSettings();
}

// Rótulos dos dispositivos em uso agora (evento spark://audio-device).
export function onAudioDevice(payload: AudioInUse): void {
  inUseSeq++;
  showInUse(payload);
}

function showInUse(payload: AudioInUse): void {
  const out = payload.output !== "" ? payload.output : "—";
  const mic = payload.input !== "" ? payload.input : "—";
  inUseEl.textContent = `Em uso agora: ${out} · ${mic}`;
}

export function initSettings(options: SettingsDeps): void {
  deps = options;
  for (const tab of tabs) {
    tab.addEventListener("click", () => goTo(tab.id.replace("tab-", "") as NavId, false));
    tab.addEventListener("keydown", onTabKey);
  }
  outputSelect.addEventListener("change", () => changeDevice("output"));
  inputSelect.addEventListener("change", () => changeDevice("input"));
  wakeDisplayBox.addEventListener("change", () => savePatch("wake_display", { wake_display: wakeDisplayBox.checked }));
  screenVisionBox.addEventListener("change", () => savePatch("screen_vision", { screen_vision: screenVisionBox.checked }));
  memoryBox.addEventListener("change", () => savePatch("memory", { memory: memoryBox.checked }));
  historyBox.addEventListener("change", () => savePatch("history", { history: historyBox.checked }));
  autoCheckBox.addEventListener("change", () =>
    changeUpdateOptions("auto_update_check", { auto_update_check: autoCheckBox.checked }),
  );
  autoInstallBox.addEventListener("change", () =>
    changeUpdateOptions("auto_update_install", { auto_update_install: autoInstallBox.checked }),
  );
  updateCheckBtn.addEventListener("click", () => void checkForUpdates());
  onUpdate(renderUpdateInfo);
  testBtn.addEventListener("click", () => void playTest());
  initEngines();
  initVoices();
  initHotkey();
  initMemory();
  refreshBtn.addEventListener("click", () => {
    void loadSettings();
    void loadDevices(true);
    void loadInUse();
  });
  syncControls();
}
