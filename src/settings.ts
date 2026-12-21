import { invoke } from "@tauri-apps/api/core";

// Painel de configurações do overlay. Contrato com o núcleo (comandos Tauri e evento spark://audio-device).
// Novas seções: adicionar um bloco `<section class="settings-section">` em #settings-body (ver index.html).

type AudioDevice = { id: string; label: string; is_default: boolean };
type AudioDevices = { outputs: AudioDevice[]; inputs: AudioDevice[] };
// null = padrão do Windows.
type AudioSettings = {
  output_device: string | null;
  input_device: string | null;
  wake_display: boolean;
};
export type AudioInUse = { output: string; input: string };

export interface SettingsDeps {
  // Chamado sempre que o painel abre ou fecha, para a conversa ser redesenhada.
  onToggle: () => void;
}

const FEEDBACK_OK_MS = 1800;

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
const testBtn = byId<HTMLButtonElement>("audio-test");
const refreshBtn = byId<HTMLButtonElement>("audio-refresh");
const inUseEl = byId<HTMLElement>("audio-inuse");
const feedbackEl = byId<HTMLElement>("settings-feedback");

let deps: SettingsDeps | null = null;
let isOpen = false;
let devices: AudioDevices = { outputs: [], inputs: [] };
let settings: AudioSettings = {
  output_device: null,
  input_device: null,
  wake_display: true,
}; // último valor confirmado pelo núcleo
let loadSeq = 0; // só a última leitura de dispositivos vale
let loading = false;
let saving = false;
let testing = false;
let feedbackTimer: number | undefined;

export function isSettingsOpen(): boolean {
  return isOpen;
}

function syncControls(): void {
  outputSelect.disabled = saving;
  inputSelect.disabled = saving;
  wakeDisplayBox.disabled = saving;
  testBtn.disabled = testing;
  refreshBtn.disabled = loading;
}

function showFeedback(text: string, kind: "ok" | "error"): void {
  if (feedbackTimer !== undefined) clearTimeout(feedbackTimer);
  feedbackTimer = undefined;
  feedbackEl.textContent = text;
  feedbackEl.className = `settings-feedback ${kind}`;
  feedbackEl.hidden = false;
  // Confirmação curta some sozinha; erro fica até a próxima ação.
  if (kind === "ok") {
    feedbackTimer = window.setTimeout(() => {
      feedbackTimer = undefined;
      feedbackEl.hidden = true;
    }, FEEDBACK_OK_MS);
  }
}

function hideFeedback(): void {
  if (feedbackTimer !== undefined) clearTimeout(feedbackTimer);
  feedbackTimer = undefined;
  feedbackEl.hidden = true;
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

async function changeWakeDisplay(): Promise<void> {
  const next: AudioSettings = { ...settings, wake_display: wakeDisplayBox.checked };
  saving = true;
  syncControls();
  hideFeedback();
  try {
    await invoke("set_settings", { settings: next });
    settings = next;
    showFeedback("Salvo", "ok");
  } catch (err) {
    wakeDisplayBox.checked = settings.wake_display;
    showFeedback(errorText(err), "error");
  } finally {
    saving = false;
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

export function openSettings(): void {
  if (isOpen) return;
  isOpen = true;
  panelEl.hidden = false;
  gearBtn.setAttribute("aria-expanded", "true");
  hideFeedback();
  deps?.onToggle();
  outputSelect.focus();
  void loadDevices(false);
}

export function closeSettings(): void {
  if (!isOpen) return;
  isOpen = false;
  const hadFocus = panelEl.contains(document.activeElement);
  panelEl.hidden = true;
  gearBtn.setAttribute("aria-expanded", "false");
  if (hadFocus) gearBtn.focus();
  deps?.onToggle();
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
  outputSelect.addEventListener("change", () => void changeDevice("output"));
  inputSelect.addEventListener("change", () => void changeDevice("input"));
  wakeDisplayBox.addEventListener("change", () => void changeWakeDisplay());
  testBtn.addEventListener("click", () => void playTest());
  refreshBtn.addEventListener("click", () => void loadDevices(true));
  syncControls();
}
