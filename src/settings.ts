import { invoke } from "@tauri-apps/api/core";
import { hideFeedback, showFeedback } from "./feedback.js";
import { checkNow, describe, onUpdate, type UpdateStatus } from "./updates.js";

// Painel de configurações do overlay. Contrato com o núcleo (comandos Tauri e evento spark://audio-device).
// Novas seções: adicionar um bloco `<section class="settings-section">` em #settings-body (ver index.html).

type AudioDevice = { id: string; label: string; is_default: boolean };
type AudioDevices = { outputs: AudioDevice[]; inputs: AudioDevice[] };
// null = padrão do Windows.
type AudioSettings = {
  output_device: string | null;
  input_device: string | null;
  wake_display: boolean;
  screen_vision: boolean;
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
const gearBtn = byId<HTMLButtonElement>("settings-toggle");
const backBtn = byId<HTMLButtonElement>("settings-back");
const outputSelect = byId<HTMLSelectElement>("audio-output");
const inputSelect = byId<HTMLSelectElement>("audio-input");
const wakeDisplayBox = byId<HTMLInputElement>("wake-display");
const screenVisionBox = byId<HTMLInputElement>("screen-vision");
const autoCheckBox = byId<HTMLInputElement>("update-auto-check");
const autoInstallBox = byId<HTMLInputElement>("update-auto-install");
const updateInfoEl = byId<HTMLElement>("update-info");
const updateCheckBtn = byId<HTMLButtonElement>("update-check");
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
  auto_update_check: true,
  auto_update_install: false,
}; // último valor confirmado pelo núcleo
let loadSeq = 0; // só a última leitura de dispositivos vale
let loading = false;
let saving = false;
let testing = false;
let checking = false;
let page: PageId = "appearance";

export function isSettingsOpen(): boolean {
  return isOpen;
}

function syncControls(): void {
  outputSelect.disabled = saving;
  inputSelect.disabled = saving;
  wakeDisplayBox.disabled = saving;
  screenVisionBox.disabled = saving;
  autoCheckBox.disabled = saving;
  autoInstallBox.disabled = saving;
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
    select.append(new Option("Dispositivo indisponível", current));
  }
  select.value = current ?? "";
  select.title = select.selectedOptions[0]?.text ?? ""; // nome comprido: inteiro na dica
}

function renderSelects(): void {
  fillSelect(outputSelect, devices.outputs, settings.output_device);
  fillSelect(inputSelect, devices.inputs, settings.input_device);
}

async function loadDevices(announce: boolean): Promise<void> {
  const seq = ++loadSeq;
  loading = true;
  syncControls();
  try {
    const [list, current] = await Promise.all([
      invoke<AudioDevices>("audio_devices"),
      invoke<AudioSettings>("get_settings"),
    ]);
    if (seq !== loadSeq) return;
    devices = list;
    settings = current;
    renderSelects();
    wakeDisplayBox.checked = settings.wake_display;
    screenVisionBox.checked = settings.screen_vision;
    autoCheckBox.checked = settings.auto_update_check;
    autoInstallBox.checked = settings.auto_update_install;
    if (announce) showFeedback("Lista atualizada", "ok");
  } catch (err) {
    if (seq !== loadSeq) return;
    showFeedback(`Não foi possível ler os dispositivos: ${errorText(err)}`, "error");
  } finally {
    if (seq === loadSeq) {
      loading = false;
      syncControls();
    }
  }
}

async function changeDevice(kind: "output" | "input"): Promise<void> {
  const select = kind === "output" ? outputSelect : inputSelect;
  const value = select.value === "" ? null : select.value;
  const next: AudioSettings =
    kind === "output"
      ? { ...settings, output_device: value }
      : { ...settings, input_device: value };
  saving = true;
  syncControls();
  hideFeedback();
  try {
    await invoke("set_settings", { settings: next });
    settings = next;
    showFeedback("Salvo", "ok");
  } catch (err) {
    // Volta o select ao valor confirmado.
    renderSelects();
    showFeedback(errorText(err), "error");
  } finally {
    saving = false;
    syncControls();
  }
}

async function changeOption(key: "wake_display" | "screen_vision", box: HTMLInputElement): Promise<void> {
  const next: AudioSettings = { ...settings, [key]: box.checked };
  saving = true;
  syncControls();
  hideFeedback();
  try {
    await invoke("set_settings", { settings: next });
    settings = next;
    showFeedback("Salvo", "ok");
  } catch (err) {
    box.checked = settings[key];
    showFeedback(errorText(err), "error");
  } finally {
    saving = false;
    syncControls();
  }
}

async function changeUpdateOptions(): Promise<void> {
  const next: AudioSettings = {
    ...settings,
    auto_update_check: autoCheckBox.checked,
    auto_update_install: autoInstallBox.checked,
  };
  saving = true;
  syncControls();
  hideFeedback();
  try {
    await invoke("set_update_options", {
      autoCheck: next.auto_update_check,
      autoInstall: next.auto_update_install,
    });
    settings = next;
    showFeedback("Salvo", "ok");
  } catch (err) {
    autoCheckBox.checked = settings.auto_update_check;
    autoInstallBox.checked = settings.auto_update_install;
    showFeedback(errorText(err), "error");
  } finally {
    saving = false;
    syncControls();
  }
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

export type PageId = "appearance" | "audio" | "vision" | "updates";
const PAGES: PageId[] = ["appearance", "audio", "vision", "updates"];

// Mostra uma página (as outras ficam escondidas); o painel muda de altura junto.
export function selectPage(id: PageId, focusTab = false): void {
  page = id;
  for (const tab of tabs) {
    const on = tab.id === `tab-${id}`;
    tab.setAttribute("aria-selected", String(on));
    tab.tabIndex = on ? 0 : -1;
    if (on && focusTab) tab.focus();
  }
  for (const p of PAGES) byId<HTMLElement>(`page-${p}`).hidden = p !== id;
  hideFeedback();
  deps?.onToggle();
}

export function openSettings(id: PageId = page): void {
  if (isOpen) {
    selectPage(id);
    return;
  }
  isOpen = true;
  chatView.hidden = true;
  panelEl.hidden = false;
  gearBtn.setAttribute("aria-expanded", "true");
  selectPage(id, true);
  void loadDevices(false);
}

export function closeSettings(): void {
  if (!isOpen) return;
  isOpen = false;
  const hadFocus = panelEl.contains(document.activeElement);
  panelEl.hidden = true;
  chatView.hidden = false;
  gearBtn.setAttribute("aria-expanded", "false");
  if (hadFocus) gearBtn.focus();
  deps?.onToggle();
}

function onTabKey(e: KeyboardEvent): void {
  const i = PAGES.indexOf(page);
  let next = i;
  if (e.key === "ArrowRight") next = (i + 1) % PAGES.length;
  else if (e.key === "ArrowLeft") next = (i + PAGES.length - 1) % PAGES.length;
  else if (e.key === "Home") next = 0;
  else if (e.key === "End") next = PAGES.length - 1;
  else return;
  e.preventDefault();
  selectPage(PAGES[next], true);
}

export function toggleSettings(): void {
  if (isOpen) closeSettings();
  else openSettings();
}

// Rótulos dos dispositivos em uso agora (evento spark://audio-device).
export function onAudioDevice(payload: AudioInUse): void {
  const out = payload.output !== "" ? payload.output : "—";
  const mic = payload.input !== "" ? payload.input : "—";
  inUseEl.textContent = `Em uso agora: ${out} · ${mic}`;
}

export function initSettings(options: SettingsDeps): void {
  deps = options;
  gearBtn.addEventListener("click", () => toggleSettings());
  backBtn.addEventListener("click", () => closeSettings());
  for (const tab of tabs) {
    tab.addEventListener("click", () => selectPage(tab.id.replace("tab-", "") as PageId));
    tab.addEventListener("keydown", onTabKey);
  }
  outputSelect.addEventListener("change", () => void changeDevice("output"));
  inputSelect.addEventListener("change", () => void changeDevice("input"));
  wakeDisplayBox.addEventListener("change", () => void changeOption("wake_display", wakeDisplayBox));
  screenVisionBox.addEventListener("change", () => void changeOption("screen_vision", screenVisionBox));
  autoCheckBox.addEventListener("change", () => void changeUpdateOptions());
  autoInstallBox.addEventListener("change", () => void changeUpdateOptions());
  updateCheckBtn.addEventListener("click", () => void checkForUpdates());
  onUpdate(renderUpdateInfo);
  testBtn.addEventListener("click", () => void playTest());
  refreshBtn.addEventListener("click", () => void loadDevices(true));
  syncControls();
}
