import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import {
  api,
  type AppConfig,
  type AudioTrackSettings,
  type CapabilityProfile,
  type CaptureSourceDto,
  type Scene,
  type SceneItem,
  type ScenesState,
  type SourceKind,
  type TransitionKind,
  type YoutubeStatus,
  type YtBroadcast,
  type YtChatMessage,
} from "./lib/api";

/* The Studio screen: a set of dockable panels (preview, controls, scenes,
   sources, transition, stats). Panels can be hidden and dragged into a
   different order; the layout is remembered. The preview pane shows the
   live output and lets you move and resize the selected scene's sources. */

const TRANSITIONS: { value: TransitionKind; label: string }[] = [
  { value: "cut", label: "Cut" },
  { value: "fade", label: "Fade" },
  { value: "slide_left", label: "Slide left" },
  { value: "slide_right", label: "Slide right" },
  { value: "slide_up", label: "Slide up" },
  { value: "slide_down", label: "Slide down" },
  { value: "wipe_left", label: "Wipe left" },
  { value: "wipe_right", label: "Wipe right" },
  { value: "wipe_up", label: "Wipe up" },
  { value: "wipe_down", label: "Wipe down" },
  { value: "stinger", label: "Stinger (image)" },
];

type AddKind = "display" | "window" | "image" | "color" | "text";

interface DockDef {
  id: string;
  title: string;
}

const DOCKS: DockDef[] = [
  { id: "preview", title: "Preview" },
  { id: "controls", title: "Live controls" },
  { id: "scenes", title: "Scenes" },
  { id: "sources", title: "Sources" },
  { id: "transition", title: "Transition" },
  { id: "audio", title: "Audio mixer" },
  { id: "youtube", title: "YouTube" },
  { id: "chat", title: "Live chat" },
  { id: "stats", title: "Stats" },
];

interface FloatPos {
  x: number;
  y: number;
  w: number;
  h: number;
}

interface Layout {
  order: string[];
  hidden: string[];
  floating: Record<string, FloatPos>;
}

const LAYOUT_KEY = "fin.docks.v1";

function loadLayout(): Layout {
  const fallback: Layout = { order: DOCKS.map((d) => d.id), hidden: [], floating: {} };
  try {
    const raw = localStorage.getItem(LAYOUT_KEY);
    if (!raw) return fallback;
    const parsed = JSON.parse(raw) as Partial<Layout>;
    const known = new Set(DOCKS.map((d) => d.id));
    const order = (parsed.order ?? []).filter((id) => known.has(id));
    for (const d of DOCKS) if (!order.includes(d.id)) order.push(d.id);
    const floating: Record<string, FloatPos> = {};
    for (const [id, p] of Object.entries(parsed.floating ?? {})) {
      if (known.has(id) && p && [p.x, p.y, p.w, p.h].every((n) => Number.isFinite(n))) floating[id] = p;
    }
    return { order, hidden: (parsed.hidden ?? []).filter((id) => known.has(id)), floating };
  } catch {
    return fallback;
  }
}

function saveLayout(): void {
  try {
    localStorage.setItem(LAYOUT_KEY, JSON.stringify(local.layout));
  } catch {
    /* storage unavailable: the layout just won't persist */
  }
}

interface LocalState {
  data: ScenesState | null;
  selected: string | null;
  windows: CaptureSourceDto[];
  addKind: AddKind;
  layout: Layout;
  frames: { program: string | null; preview: string | null };
  yt: { status: YoutubeStatus | null; broadcasts: YtBroadcast[]; busy: boolean; editing: boolean };
  chat: { liveChatId: string | null; messages: YtChatMessage[]; pageToken: string | null; timer: number | null; error: string | null };
}

const local: LocalState = {
  data: null,
  selected: null,
  windows: [],
  addKind: "display",
  layout: loadLayout(),
  frames: { program: null, preview: null },
  yt: { status: null, broadcasts: [], busy: false, editing: false },
  chat: { liveChatId: null, messages: [], pageToken: null, timer: null, error: null },
};

let screenActive = false;
let rerenderFn: (() => void) | null = null;

export interface StudioStatus {
  recording: boolean;
  streaming: boolean;
  paused: boolean;
  micMuted: boolean;
  desktopMuted: boolean;
  cpu: number;
  gpu: number | null;
  ram: number;
  captureFps: number;
  droppedPercent: number;
  connection: string;
}

export interface SceneHooks {
  rerender: () => void;
  toast: (message: string) => void;
  hardware: () => CapabilityProfile | null;
  status: () => StudioStatus;
  toggleRecord: () => void;
  toggleStream: () => void;
  toggleMute: (which: "mic" | "desktop") => void;
  reloadConfig: () => Promise<void>;
  config: () => AppConfig | null;
  patchConfig: (mutate: (c: AppConfig) => void) => void;
}

const esc = (s: string): string => {
  const d = document.createElement("div");
  d.textContent = s;
  return d.innerHTML;
};

/* ---------------------------- lifecycle ---------------------------- */

let unlisten: UnlistenFn | null = null;
let unlistenMeters: UnlistenFn | null = null;

interface PreviewEvent {
  kind: "program" | "preview";
  width: number;
  height: number;
  jpeg_base64: string;
}

export async function loadScenes(): Promise<void> {
  local.data = await api.scenesGet();
  if (!local.selected || !local.data.collection.scenes.some((s) => s.id === local.selected)) {
    local.selected = local.data.program ?? local.data.collection.scenes[0]?.id ?? null;
  }
  try {
    local.windows = (await api.listCapturableWindows()).filter((w) => w.kind === "window");
  } catch {
    local.windows = [];
  }
  screenActive = true;
  void refreshYoutube();
  await startMeters();
  await startPreview();
}

interface MeterEvent {
  desktop: { peak: number; rms: number; clipped: boolean };
  microphone: { peak: number; rms: number; clipped: boolean };
}

async function startMeters(): Promise<void> {
  if (unlistenMeters) return;
  unlistenMeters = await listen<MeterEvent>("audio-levels", (event) => {
    for (const key of ["desktop", "microphone"] as const) {
      const fill = document.querySelector<HTMLElement>(`[data-meter="${key}"]`);
      if (!fill) continue;
      const { rms, clipped } = event.payload[key];
      const db = rms > 0.00001 ? 20 * Math.log10(rms) : -90;
      const pct = Math.max(0, Math.min(100, ((db + 60) / 60) * 100));
      fill.style.width = `${pct}%`;
      fill.classList.toggle("clip", clipped);
    }
  });
}

async function startPreview(): Promise<void> {
  if (!local.data?.enabled) return;
  if (!unlisten) {
    unlisten = await listen<PreviewEvent>("scene-preview", (event) => {
      const { kind, jpeg_base64 } = event.payload;
      const url = `data:image/jpeg;base64,${jpeg_base64}`;
      local.frames[kind] = url;
      const img = document.getElementById(kind === "program" ? "preview-program" : "preview-studio");
      if (img instanceof HTMLImageElement) img.src = url;
    });
  }
  try {
    local.data = await api.scenesPreviewStart();
  } catch {
    /* e.g. no monitor detected yet: the preview just stays blank */
  }
}

/** Call when leaving the Studio screen. */
export function leaveScenes(): void {
  screenActive = false;
  stopChatPolling();
  if (unlistenMeters) {
    unlistenMeters();
    unlistenMeters = null;
  }
  if (unlisten) {
    unlisten();
    unlisten = null;
  }
  local.frames = { program: null, preview: null };
  void api.scenesPreviewStop().catch(() => undefined);
}

/* ----------------------------- helpers ----------------------------- */

function sourceLabel(src: SourceKind): string {
  switch (src.type) {
    case "display":
      return "Display";
    case "window":
      return `Window${src.title ? `: ${src.title}` : ""}`;
    case "image":
      return `Image: ${src.path}`;
    case "color":
      return "Colour";
    case "text":
      return "Text";
  }
}

function fromHex(value: string): [number, number, number, number] {
  const n = parseInt(value.replace("#", ""), 16);
  return [(n >> 16) & 255, (n >> 8) & 255, n & 255, 255];
}

function currentScene(): Scene | null {
  const d = local.data;
  if (!d) return null;
  return d.collection.scenes.find((s) => s.id === local.selected) ?? null;
}

/** Box of an item on the canvas, in canvas pixels. Items sized 0 fill the
    canvas; text items use an estimate of their natural size. */
function itemBox(item: SceneItem, d: ScenesState): { x: number; y: number; w: number; h: number } {
  let w = item.width;
  let h = item.height;
  if (item.source.type === "text" && w === 0 && h === 0) {
    const lines = item.source.text.split("\n");
    const longest = Math.max(1, ...lines.map((l) => l.length));
    w = Math.round(longest * item.source.size_px * 0.6) + 4;
    h = Math.round(lines.length * item.source.size_px * 1.3) + 4;
  } else {
    if (w === 0) w = d.canvas_width;
    if (h === 0) h = d.canvas_height;
  }
  return { x: item.x, y: item.y, w, h };
}

/* ------------------------------ YouTube ------------------------------ */

async function refreshYoutube(): Promise<void> {
  try {
    local.yt.status = await api.youtubeStatus();
    local.yt.broadcasts = local.yt.status.signed_in ? await api.youtubeListBroadcasts() : [];
  } catch (e) {
    local.yt.broadcasts = [];
    if (!local.yt.status) local.yt.status = { client_id: "", has_secret: false, signed_in: false, channel: null };
    console.warn("YouTube refresh failed:", e);
  }
  if (screenActive) rerenderFn?.();
}

function stopChatPolling(): void {
  if (local.chat.timer !== null) {
    window.clearTimeout(local.chat.timer);
    local.chat.timer = null;
  }
}

function chatHtml(): string {
  const c = local.chat;
  const lines = c.messages
    .map(
      (m) =>
        `<div class="chat-line"><b class="${m.is_owner ? "chat-owner" : m.is_moderator ? "chat-mod" : ""}">${esc(m.author)}</b> ${esc(m.text)}</div>`
    )
    .join("");
  const err = c.error ? `<div class="chat-error">${esc(c.error)}</div>` : "";
  return (lines || `<div class="dim small">Waiting for messages\u2026</div>`) + err;
}

function renderChatLog(): void {
  const el = document.getElementById("chat-log");
  if (el) {
    el.innerHTML = chatHtml();
    el.scrollTop = el.scrollHeight;
  }
}

async function pollChat(): Promise<void> {
  const chat = local.chat;
  const chatId = chat.liveChatId;
  if (!screenActive || !chatId) return;
  let waitMs = 20000;
  try {
    const page = await api.youtubeChatPoll(chatId, chat.pageToken);
    if (local.chat !== chat) return; // switched to another chat meanwhile
    const seen = new Set(chat.messages.map((m) => m.id));
    for (const m of page.messages) if (!seen.has(m.id)) chat.messages.push(m);
    if (chat.messages.length > 200) chat.messages = chat.messages.slice(-200);
    chat.pageToken = page.next_page_token;
    chat.error = null;
    waitMs = page.polling_interval_ms;
  } catch (e) {
    if (local.chat !== chat) return;
    chat.error = String(e);
  }
  renderChatLog();
  stopChatPolling();
  if (screenActive && local.chat === chat) {
    chat.timer = window.setTimeout(() => void pollChat(), waitMs);
  }
}

function startChat(liveChatId: string): void {
  stopChatPolling();
  local.chat = { liveChatId, messages: [], pageToken: null, timer: null, error: null };
  void pollChat();
}

function panelYoutube(): string {
  const y = local.yt;
  const s = y.status;
  if (!s) return `<div class="dim small">Loading\u2026</div>`;

  if (!s.client_id || !s.has_secret || y.editing) {
    return `
      <div class="dim small">Create an OAuth client ID of type <b>Desktop app</b> in Google Cloud Console and enable the <b>YouTube Data API v3</b> (see docs/ROADMAP.md).</div>
      <input type="text" id="yt-client-id" placeholder="Client ID" value="${esc(s.client_id)}" />
      <input type="password" id="yt-client-secret" placeholder="${s.has_secret ? "Client secret (saved; leave blank to keep)" : "Client secret"}" />
      <div class="add-row">
        <button class="btn-primary" data-act="yt-save">Save</button>
        ${y.editing ? `<button class="btn-secondary" data-act="yt-cancel-edit">Cancel</button>` : ""}
      </div>`;
  }

  if (!s.signed_in) {
    return `
      <div class="dim small">Sign in with the Google account that owns your YouTube channel. Your browser will open.</div>
      <div class="add-row">
        <button class="btn-primary" data-act="yt-login" ${y.busy ? "disabled" : ""}>${y.busy ? "Waiting for browser\u2026" : "Sign in with YouTube"}</button>
        <button class="btn-secondary" data-act="yt-edit">Edit credentials</button>
      </div>`;
  }

  const busy = y.busy ? "disabled" : "";
  const rows = y.broadcasts.length
    ? y.broadcasts
        .map((b) => {
          const done = b.status === "complete" || b.status === "revoked";
          return `<div class="list-row item-row">
            <span class="scene-name">${esc(b.title)}<span class="dim"> \u00b7 ${esc(b.status)} \u00b7 ${esc(b.privacy)}</span></span>
            ${done ? "" : `<button class="btn-secondary small" data-act="yt-use" data-id="${b.id}" ${busy}>Use for stream</button>`}
            ${b.live_chat_id ? `<button class="btn-secondary small" data-act="yt-chat" data-chat="${b.live_chat_id}">Chat</button>` : ""}
            ${b.status === "ready" || b.status === "created" ? `<button class="btn-secondary small" data-act="yt-test" data-id="${b.id}" ${busy}>Test</button>` : ""}
            ${b.status === "ready" || b.status === "testing" ? `<button class="btn-primary small" data-act="yt-live" data-id="${b.id}" ${busy}>Go live</button>` : ""}
            ${b.status === "live" ? `<button class="btn-secondary small" data-act="yt-end" data-id="${b.id}" ${busy}>End</button>` : ""}
            <button class="btn-secondary small" data-act="yt-delete" data-id="${b.id}" ${busy} aria-label="Delete broadcast">\u2715</button>
          </div>`;
        })
        .join("")
    : `<div class="empty-state">No broadcasts yet. Create one below.</div>`;

  return `
    <div class="add-row">
      <span class="scene-name">Signed in${s.channel ? ` as <b>${esc(s.channel)}</b>` : ""}</span>
      <button class="btn-secondary small" data-act="yt-refresh" ${busy}>Refresh</button>
      <button class="btn-secondary small" data-act="yt-edit">Credentials</button>
      <button class="btn-secondary small" data-act="yt-logout">Sign out</button>
    </div>
    ${rows}
    <div class="add-row">
      <input type="text" id="yt-title" placeholder="New broadcast title" />
      <input type="text" id="yt-desc" placeholder="Description (optional)" />
      <select id="yt-privacy">
        <option value="private">Private</option>
        <option value="unlisted">Unlisted</option>
        <option value="public">Public</option>
      </select>
      <button class="btn-secondary" data-act="yt-create" ${busy}>Create</button>
    </div>
    <div class="dim small">Typical order: Create \u2192 Use for stream \u2192 start streaming from Live controls \u2192 Test \u2192 Go live \u2192 End.</div>`;
}

function panelChat(): string {
  const c = local.chat;
  if (!c.liveChatId) {
    return `<div class="empty-state">Pick a broadcast in the YouTube panel and press <b>Chat</b>.</div>`;
  }
  return `
    <div class="chat-log" id="chat-log">${chatHtml()}</div>
    <div class="add-row">
      <input type="text" id="chat-input" placeholder="Send a chat message\u2026" />
      <button class="btn-secondary" data-act="yt-send">Send</button>
    </div>
    <div class="dim small">Chat refreshes every few seconds and uses part of your daily YouTube API quota.</div>`;
}

/* ------------------------------ panels ------------------------------ */

function dock(id: string, title: string, body: string, pos?: FloatPos): string {
  const floatBtn = `<button class="dock-btn" data-act="toggle-float" data-id="${id}" title="${pos ? "Dock back into the grid" : "Float this panel"}">${pos ? "\u2B12" : "\u29C9"}</button>`;
  const style = pos ? ` style="left:${pos.x}px;top:${pos.y}px;width:${pos.w}px;height:${pos.h}px"` : "";
  return `<section class="dock dock-${id}${pos ? " dock-floating" : ""}" data-dock="${id}"${style}>
    <div class="dock-head" ${pos ? "" : `draggable="true" data-dock-drag="${id}"`} title="${pos ? "Drag to move" : "Drag to rearrange"}">
      <span class="dock-grip">\u22EE\u22EE</span><span class="dock-title">${esc(title)}</span>${floatBtn}
    </div>
    <div class="dock-body">${body}</div>
  </section>`;
}

function panelPreview(d: ScenesState): string {
  if (!d.enabled) {
    return `<div class="empty-state">Turn on <b>Use scenes</b> (top right) to see the live preview.</div>`;
  }
  const scene = currentScene();
  const boxes = scene
    ? scene.items
        .filter((it) => it.visible)
        .map((it) => {
          const b = itemBox(it, d);
          const pct = (v: number, total: number) => ((v / total) * 100).toFixed(3);
          const resizable = !(it.source.type === "text" && it.width === 0 && it.height === 0);
          return `<div class="item-box" data-item="${it.id}" style="left:${pct(b.x, d.canvas_width)}%;top:${pct(b.y, d.canvas_height)}%;width:${pct(b.w, d.canvas_width)}%;height:${pct(b.h, d.canvas_height)}%">
            <span class="item-box-label">${esc(it.name)}</span>
            ${resizable ? `<span class="item-handle" data-handle="${it.id}"></span>` : ""}
          </div>`;
        })
        .join("")
    : "";

  const ratio = `${d.canvas_width} / ${d.canvas_height}`;
  const studio = d.studio_mode
    ? `<div class="preview-label">Preview (next)</div>
       <div class="preview-wrap" style="aspect-ratio:${ratio}">
         <img id="preview-studio" alt="Preview scene" ${local.frames.preview ? `src="${local.frames.preview}"` : ""} />
       </div>`
    : "";
  return `
    <div class="preview-label">Live output${d.running ? "" : " (starting\u2026)"}</div>
    <div class="preview-wrap" id="preview-wrap" style="aspect-ratio:${ratio}">
      <img id="preview-program" alt="Live output" ${local.frames.program ? `src="${local.frames.program}"` : ""} />
      <div class="preview-overlay" id="preview-overlay">${boxes}</div>
    </div>
    <div class="dim small">Drag a box to move a source; drag its corner to resize.</div>
    ${studio}`;
}

function panelControls(hooks: SceneHooks): string {
  const s = hooks.status();
  return `<div class="add-row">
      <button class="btn-primary" data-act="ctl-record">${s.recording ? "Stop recording" : "Start recording"}</button>
      <button class="btn-secondary" data-act="ctl-stream">${s.streaming ? "Stop streaming" : "Go live"}</button>
    </div>
    <div class="add-row">
      <button class="btn-secondary" data-act="ctl-mic">${s.micMuted ? "Unmute mic" : "Mute mic"}</button>
      <button class="btn-secondary" data-act="ctl-desktop">${s.desktopMuted ? "Unmute desktop" : "Mute desktop"}</button>
      <button class="btn-secondary" data-act="ctl-marker" ${s.recording ? "" : "disabled"}>Add marker</button>
    </div>`;
}

function panelScenes(d: ScenesState): string {
  const scenes = d.collection.scenes;
  const rows = scenes.length
    ? scenes
        .map((s) => {
          const live = d.program === s.id;
          const prev = d.preview === s.id;
          return `<div class="list-row scene-row ${s.id === local.selected ? "selected" : ""}" data-act="select-scene" data-id="${s.id}">
            <span class="scene-name">${esc(s.name)}</span>
            ${live ? `<span class="scene-tag live">LIVE</span>` : ""}${prev ? `<span class="scene-tag preview">NEXT</span>` : ""}
            <button class="btn-secondary small" data-act="switch-scene" data-id="${s.id}">${d.studio_mode ? "Preview" : "Go"}</button>
            <button class="btn-secondary small" data-act="delete-scene" data-id="${s.id}" aria-label="Delete scene">\u2715</button>
          </div>`;
        })
        .join("")
    : `<div class="empty-state">No scenes yet. Add one below.</div>`;
  return `${rows}
    <div class="add-row">
      <input type="text" id="new-scene-name" placeholder="New scene name" />
      <button class="btn-secondary" data-act="add-scene">Add scene</button>
    </div>`;
}

function panelSources(d: ScenesState, hooks: SceneHooks): string {
  const selected = currentScene();
  if (!selected) return `<div class="empty-state">Select or add a scene first.</div>`;
  const monitors = hooks.hardware()?.monitors ?? [];

  const items = selected.items.length
    ? selected.items
        .map(
          (it, i) => `<div class="list-row item-row" data-item="${it.id}">
            <span class="scene-name">${esc(it.name)}<span class="dim"> \u00b7 ${esc(sourceLabel(it.source))}</span></span>
            <label class="small-label">Opacity
              <input type="range" min="0" max="100" value="${Math.round(it.opacity * 100)}" data-act="opacity" data-item="${it.id}" />
            </label>
            <button class="btn-secondary small" data-act="toggle-visible" data-item="${it.id}">${it.visible ? "Hide" : "Show"}</button>
            <button class="btn-secondary small" data-act="move-up" data-item="${it.id}" ${i === 0 ? "disabled" : ""}>\u2191</button>
            <button class="btn-secondary small" data-act="move-down" data-item="${it.id}" ${i === selected.items.length - 1 ? "disabled" : ""}>\u2193</button>
            <button class="btn-secondary small" data-act="remove-item" data-item="${it.id}">\u2715</button>
          </div>`
        )
        .join("")
    : `<div class="empty-state">No sources in this scene yet.</div>`;

  const field =
    local.addKind === "display"
      ? `<select id="add-monitor">${monitors
          .map((m) => `<option value="${m.handle_id}">${esc(m.friendly_name)} (${m.resolution.width}\u00d7${m.resolution.height})</option>`)
          .join("")}</select>`
      : local.addKind === "window"
      ? `<select id="add-window">${local.windows
          .map((w) => `<option value="${w.id}">${esc(w.label)}</option>`)
          .join("")}</select>`
      : local.addKind === "image"
      ? `<input type="text" id="add-image" placeholder="C:\\path\\to\\image.png" />`
      : local.addKind === "text"
      ? `<input type="text" id="add-text" placeholder="Text to show" />
         <input type="number" id="add-text-size" value="48" min="8" max="512" aria-label="Text size" />
         <input type="color" id="add-color" value="#ffffff" />`
      : `<input type="color" id="add-color" value="#1f4a47" />`;

  const kinds: AddKind[] = ["display", "window", "image", "color", "text"];
  void d;
  return `
    <div class="add-row">
      <input type="text" id="rename-scene" value="${esc(selected.name)}" aria-label="Scene name" />
      <button class="btn-secondary" data-act="rename-scene">Rename</button>
    </div>
    ${items}
    <div class="add-row">
      <select id="add-kind">${kinds
        .map((k) => `<option value="${k}" ${local.addKind === k ? "selected" : ""}>${k[0].toUpperCase() + k.slice(1)}</option>`)
        .join("")}</select>
      ${field}
      <button class="btn-secondary" data-act="add-item">Add source</button>
    </div>`;
}

function trackRow(label: string, key: "desktop" | "microphone", t: AudioTrackSettings): string {
  const f = t.filters;
  const slider = (name: string, min: number, max: number, step: number, value: number, unit: string, title: string) =>
    `<label class="small-label">${title}
       <input type="range" min="${min}" max="${max}" step="${step}" value="${value}" data-aud="${name}" data-track="${key}" />
       <span class="mono">${value}${unit}</span></label>`;
  return `<div class="mixer-row">
    <div class="add-row"><b class="scene-name">${label}</b>
      <button class="btn-secondary small" data-act="aud-mute" data-track="${key}">${t.muted ? "Unmute" : "Mute"}</button></div>
    <div class="meter"><div class="meter-fill" data-meter="${key}"></div></div>
    ${slider("volume", 0, 200, 5, Math.round(t.volume * 100), "%", "Volume")}
    <label class="small-label"><input type="checkbox" data-aud="gate" data-track="${key}" ${f.gate_enabled ? "checked" : ""} /> Noise gate</label>
    ${f.gate_enabled ? slider("gate_threshold", -80, -10, 1, Math.round(f.gate_threshold_db), " dB", "Threshold") : ""}
    <label class="small-label"><input type="checkbox" data-aud="comp" data-track="${key}" ${f.comp_enabled ? "checked" : ""} /> Compressor</label>
    ${
      f.comp_enabled
        ? slider("comp_threshold", -50, 0, 1, Math.round(f.comp_threshold_db), " dB", "Threshold") +
          slider("comp_ratio", 1, 10, 0.5, f.comp_ratio, ":1", "Ratio") +
          slider("makeup", 0, 18, 1, Math.round(f.makeup_db), " dB", "Makeup gain")
        : ""
    }
  </div>`;
}

function panelAudio(hooks: SceneHooks): string {
  const config = hooks.config();
  if (!config) return `<div class="dim small">Loading\u2026</div>`;
  return (
    trackRow("Desktop audio", "desktop", config.audio.desktop) +
    trackRow("Microphone", "microphone", config.audio.microphone) +
    `<div class="dim small">Meters move while recording or streaming. Gate and compressor are off until you switch them on.</div>`
  );
}

function panelTransition(d: ScenesState): string {
  return `
    <div class="add-row">
      <select id="transition-kind">
        ${TRANSITIONS.map((t) => `<option value="${t.value}" ${d.transition.kind === t.value ? "selected" : ""}>${t.label}</option>`).join("")}
      </select>
      <label class="small-label">Duration (ms)
        <input type="number" id="transition-ms" min="0" max="5000" step="50" value="${d.transition.duration_ms}" />
      </label>
    </div>
    ${
      d.transition.kind === "stinger"
        ? `<div class="add-row"><input type="text" id="stinger-path" placeholder="C:\\path\\to\\stinger.png (transparent PNG works best)" value="${esc(d.collection.stinger_path ?? "")}" /></div>`
        : ""
    }
    <div class="add-row">
      <label class="mode-switch">
        <span>Studio mode</span>
        <span class="switch"><input type="checkbox" data-act="studio" ${d.studio_mode ? "checked" : ""} ${d.running ? "" : "disabled"} /><span class="switch-track"></span></span>
      </label>
      <button class="btn-primary" data-act="commit" ${d.studio_mode && d.preview ? "" : "disabled"}>Transition to live</button>
    </div>`;
}

function panelStats(hooks: SceneHooks): string {
  const s = hooks.status();
  const row = (label: string, value: string) =>
    `<div class="stat-row"><span class="dim">${label}</span><span class="mono">${value}</span></div>`;
  return (
    row("CPU", `${Math.round(s.cpu)}%`) +
    row("GPU", s.gpu === null ? "n/a" : `${Math.round(s.gpu)}%`) +
    row("Memory", `${Math.round(s.ram)}%`) +
    row("Capture FPS", s.captureFps.toFixed(0)) +
    row("Dropped", `${s.droppedPercent.toFixed(1)}%`) +
    row("Connection", esc(s.connection))
  );
}

export function renderScenes(hooks: SceneHooks): string {
  const header = (right: string) =>
    `<header class="app-bar"><button class="icon-btn" id="back-home" aria-label="Back">\u2190</button><div class="brand">STUDIO</div>${right}</header>`;
  const d = local.data;
  if (!d) return header("<span></span>") + `<div class="empty-state">Loading\u2026</div>`;

  const hidden = new Set(local.layout.hidden);
  const bodies: Record<string, string> = {
    preview: panelPreview(d),
    controls: panelControls(hooks),
    scenes: panelScenes(d),
    sources: panelSources(d, hooks),
    transition: panelTransition(d),
    audio: panelAudio(hooks),
    youtube: panelYoutube(),
    chat: panelChat(),
    stats: panelStats(hooks),
  };

  const shown = local.layout.order.filter((id) => !hidden.has(id));
  const render = (id: string): string => {
    const def = DOCKS.find((x) => x.id === id);
    return def ? dock(id, def.title, bodies[id], local.layout.floating[id]) : "";
  };
  const docks = shown.filter((id) => !local.layout.floating[id]).map(render).join("");
  const floatingDocks = shown.filter((id) => local.layout.floating[id]).map(render).join("");

  const chips = DOCKS.map(
    (def) =>
      `<button class="chip-btn ${hidden.has(def.id) ? "" : "on"}" data-act="toggle-dock" data-id="${def.id}">${esc(def.title)}</button>`
  ).join("");

  return (
    header(`<label class="mode-switch"><span>Use scenes</span>
      <span class="switch"><input type="checkbox" data-act="enable" ${d.enabled ? "checked" : ""} /><span class="switch-track"></span></span></label>`) +
    `<div class="scenes-body" id="scenes-root">
      ${d.enabled ? "" : `<div class="hint-card">Scenes are off. Recording and streaming capture your screen directly. Turn on <b>Use scenes</b> to record and stream the scene below instead.</div>`}
      <div class="dock-bar"><span class="dim small">Panels:</span>${chips}</div>
      <div class="dock-grid">${docks}</div>
      ${floatingDocks}
    </div>`
  );
}

/* ----------------------------- behaviour ----------------------------- */

async function save(hooks: SceneHooks): Promise<void> {
  if (!local.data) return;
  try {
    local.data = await api.scenesSave(local.data.collection);
  } catch (e) {
    hooks.toast(String(e));
  }
  hooks.rerender();
}

function nextName(): string {
  return `Scene ${(local.data?.collection.scenes.length ?? 0) + 1}`;
}

function buildSource(root: HTMLElement): SourceKind | null {
  switch (local.addKind) {
    case "display": {
      const v = root.querySelector<HTMLSelectElement>("#add-monitor")?.value;
      return v ? { type: "display", monitor_id: Number(v) } : null;
    }
    case "window": {
      const sel = root.querySelector<HTMLSelectElement>("#add-window");
      if (!sel || !sel.value) return null;
      return { type: "window", hwnd: Number(sel.value), title: sel.selectedOptions[0]?.textContent ?? "" };
    }
    case "image": {
      const path = root.querySelector<HTMLInputElement>("#add-image")?.value.trim();
      return path ? { type: "image", path } : null;
    }
    case "color": {
      const v = root.querySelector<HTMLInputElement>("#add-color")?.value ?? "#000000";
      return { type: "color", rgba: fromHex(v) };
    }
    case "text": {
      const text = root.querySelector<HTMLInputElement>("#add-text")?.value ?? "";
      if (!text.trim()) return null;
      const size = Number(root.querySelector<HTMLInputElement>("#add-text-size")?.value ?? 48) || 48;
      const v = root.querySelector<HTMLInputElement>("#add-color")?.value ?? "#ffffff";
      return { type: "text", text, size_px: Math.max(8, Math.min(512, size)), rgba: fromHex(v) };
    }
  }
}

function reorderDock(dragged: string, target: string): void {
  if (dragged === target) return;
  const order = local.layout.order.filter((id) => id !== dragged);
  const at = order.indexOf(target);
  order.splice(at < 0 ? order.length : at, 0, dragged);
  local.layout.order = order;
  saveLayout();
}

/** Runs a YouTube action with the busy flag, then refreshes the list. */
async function ytRun(hooks: SceneHooks, action: () => Promise<unknown>): Promise<void> {
  local.yt.busy = true;
  hooks.rerender();
  try {
    await action();
    if (local.yt.status?.signed_in) local.yt.broadcasts = await api.youtubeListBroadcasts();
  } catch (e) {
    hooks.toast(String(e));
  }
  local.yt.busy = false;
  if (!local.yt.status?.signed_in) local.yt.broadcasts = [];
  hooks.rerender();
}

async function sendChat(root: HTMLElement, hooks: SceneHooks): Promise<void> {
  const input = root.querySelector<HTMLInputElement>("#chat-input");
  const chatId = local.chat.liveChatId;
  const text = input?.value.trim();
  if (!input || !chatId || !text) return;
  input.value = "";
  try {
    await api.youtubeChatSend(chatId, text);
  } catch (e) {
    hooks.toast(String(e));
  }
}

/** Drag/resize of the boxes drawn over the preview. */
function beginBoxDrag(ev: PointerEvent, root: HTMLElement, hooks: SceneHooks): void {
  const d = local.data;
  const scene = currentScene();
  const overlay = root.querySelector<HTMLElement>("#preview-overlay");
  if (!d || !scene || !overlay) return;

  const target = ev.target as HTMLElement;
  const handle = target.closest<HTMLElement>("[data-handle]");
  const box = target.closest<HTMLElement>("[data-item]");
  const itemId = handle?.dataset.handle ?? box?.dataset.item;
  const item = scene.items.find((i) => i.id === itemId);
  if (!item || !box) return;

  ev.preventDefault();
  const resizing = handle !== null;
  const start = itemBox(item, d);
  const scale = overlay.getBoundingClientRect().width / d.canvas_width;
  if (scale <= 0) return;
  const originX = ev.clientX;
  const originY = ev.clientY;
  let lastSave = 0;

  const apply = () => {
    box.style.left = `${(item.x / d.canvas_width) * 100}%`;
    box.style.top = `${(item.y / d.canvas_height) * 100}%`;
    box.style.width = `${(Math.max(1, itemBox(item, d).w) / d.canvas_width) * 100}%`;
    box.style.height = `${(Math.max(1, itemBox(item, d).h) / d.canvas_height) * 100}%`;
  };

  const onMove = (e: PointerEvent) => {
    const dx = Math.round((e.clientX - originX) / scale);
    const dy = Math.round((e.clientY - originY) / scale);
    if (resizing) {
      item.x = start.x;
      item.y = start.y;
      item.width = Math.max(16, start.w + dx);
      item.height = Math.max(16, start.h + dy);
    } else {
      item.x = start.x + dx;
      item.y = start.y + dy;
      if (item.width === 0 && item.source.type !== "text") item.width = start.w;
      if (item.height === 0 && item.source.type !== "text") item.height = start.h;
    }
    apply();
    const now = Date.now();
    if (now - lastSave > 120 && local.data) {
      lastSave = now;
      void api.scenesSave(local.data.collection).catch(() => undefined);
    }
  };

  const onUp = () => {
    window.removeEventListener("pointermove", onMove);
    window.removeEventListener("pointerup", onUp);
    void save(hooks);
  };

  window.addEventListener("pointermove", onMove);
  window.addEventListener("pointerup", onUp);
}

export function attachScenes(root: HTMLElement, hooks: SceneHooks): void {
  rerenderFn = hooks.rerender;
  const area = root.querySelector<HTMLElement>("#scenes-root");
  const enableBox = root.querySelector<HTMLInputElement>('input[data-act="enable"]');

  if (enableBox) {
    enableBox.addEventListener("change", () => {
      void (async () => {
        try {
          local.data = await api.scenesSetEnabled(enableBox.checked);
          if (enableBox.checked) await startPreview();
          else leaveScenes();
        } catch (e) {
          hooks.toast(String(e));
        }
        hooks.rerender();
      })();
    });
  }

  if (!area || !local.data) return;

  const run = async (fn: () => Promise<ScenesState>) => {
    try {
      local.data = await fn();
    } catch (e) {
      hooks.toast(String(e));
    }
    hooks.rerender();
  };

  area.addEventListener("keydown", (ev) => {
    if (ev.key === "Enter" && (ev.target as HTMLElement).id === "chat-input") {
      ev.preventDefault();
      void sendChat(root, hooks);
    }
  });

  area.addEventListener("pointerdown", (ev) => {
    const t = ev.target as HTMLElement;
    if (t.closest("[data-item]") && t.closest("#preview-overlay")) beginBoxDrag(ev, root, hooks);
  });

  area.addEventListener("click", (ev) => {
    const target = (ev.target as HTMLElement).closest<HTMLElement>("[data-act]");
    if (!target || !local.data) return;
    const act = target.dataset.act;
    const id = target.dataset.id ?? "";
    const itemId = target.dataset.item ?? "";
    const scene = currentScene();

    switch (act) {
      case "toggle-float": {
        if (local.layout.floating[id]) {
          delete local.layout.floating[id];
        } else {
          const n = Object.keys(local.layout.floating).length;
          local.layout.floating[id] = { x: 80 + n * 28, y: 110 + n * 28, w: 380, h: 320 };
        }
        saveLayout();
        hooks.rerender();
        break;
      }
      case "aud-mute": {
        const track = target.dataset.track === "microphone" ? "microphone" : "desktop";
        hooks.patchConfig((c) => {
          c.audio[track].muted = !c.audio[track].muted;
        });
        break;
      }
      case "toggle-dock":
        local.layout.hidden = local.layout.hidden.includes(id)
          ? local.layout.hidden.filter((h) => h !== id)
          : [...local.layout.hidden, id];
        saveLayout();
        hooks.rerender();
        break;
      case "ctl-record":
        hooks.toggleRecord();
        break;
      case "ctl-stream":
        hooks.toggleStream();
        break;
      case "ctl-mic":
        hooks.toggleMute("mic");
        break;
      case "ctl-desktop":
        hooks.toggleMute("desktop");
        break;
      case "ctl-marker":
        void api
          .addMarker()
          .then((stamp) => hooks.toast(`Marker saved at ${stamp}`))
          .catch((e) => hooks.toast(String(e)));
        break;
      case "yt-save": {
        const clientId = root.querySelector<HTMLInputElement>("#yt-client-id")?.value ?? "";
        const secret = root.querySelector<HTMLInputElement>("#yt-client-secret")?.value ?? "";
        local.yt.editing = false;
        void ytRun(hooks, async () => {
          local.yt.status = await api.youtubeSaveConfig(clientId, secret);
        });
        break;
      }
      case "yt-edit":
        local.yt.editing = true;
        hooks.rerender();
        break;
      case "yt-cancel-edit":
        local.yt.editing = false;
        hooks.rerender();
        break;
      case "yt-login":
        void ytRun(hooks, async () => {
          local.yt.status = await api.youtubeLogin();
        });
        break;
      case "yt-logout":
        stopChatPolling();
        local.chat = { liveChatId: null, messages: [], pageToken: null, timer: null, error: null };
        void ytRun(hooks, async () => {
          local.yt.status = await api.youtubeLogout();
          local.yt.broadcasts = [];
        });
        break;
      case "yt-refresh":
        void ytRun(hooks, async () => undefined);
        break;
      case "yt-create": {
        const title = root.querySelector<HTMLInputElement>("#yt-title")?.value ?? "";
        const desc = root.querySelector<HTMLInputElement>("#yt-desc")?.value ?? "";
        const privacy = root.querySelector<HTMLSelectElement>("#yt-privacy")?.value ?? "private";
        void ytRun(hooks, async () => {
          await api.youtubeCreateBroadcast(title, desc, privacy);
          hooks.toast("Broadcast created.");
        });
        break;
      }
      case "yt-use":
        void ytRun(hooks, async () => {
          await api.youtubeUseForStream(id);
          await hooks.reloadConfig();
          hooks.toast("Stream profile set. Start streaming from Live controls.");
        });
        break;
      case "yt-test":
        void ytRun(hooks, () => api.youtubeTransition(id, "testing"));
        break;
      case "yt-live":
        void ytRun(hooks, () => api.youtubeTransition(id, "live"));
        break;
      case "yt-end":
        void ytRun(hooks, () => api.youtubeTransition(id, "complete"));
        break;
      case "yt-delete":
        void ytRun(hooks, () => api.youtubeDeleteBroadcast(id));
        break;
      case "yt-chat":
        if (target.dataset.chat) {
          startChat(target.dataset.chat);
          hooks.rerender();
        }
        break;
      case "yt-send":
        void sendChat(root, hooks);
        break;
      case "select-scene":
        local.selected = id;
        hooks.rerender();
        break;
      case "switch-scene":
        ev.stopPropagation();
        local.selected = id;
        void run(() => api.scenesSwitch(id));
        break;
      case "delete-scene":
        ev.stopPropagation();
        local.data.collection.scenes = local.data.collection.scenes.filter((s) => s.id !== id);
        if (local.data.collection.active === id) {
          local.data.collection.active = local.data.collection.scenes[0]?.id ?? null;
        }
        if (local.selected === id) local.selected = local.data.collection.scenes[0]?.id ?? null;
        void save(hooks);
        break;
      case "add-scene": {
        const name = root.querySelector<HTMLInputElement>("#new-scene-name")?.value.trim() || nextName();
        const created: Scene = { id: crypto.randomUUID(), name, items: [] };
        local.data.collection.scenes.push(created);
        if (!local.data.collection.active) local.data.collection.active = created.id;
        local.selected = created.id;
        void save(hooks);
        break;
      }
      case "rename-scene": {
        const name = root.querySelector<HTMLInputElement>("#rename-scene")?.value.trim();
        if (scene && name) {
          scene.name = name;
          void save(hooks);
        }
        break;
      }
      case "add-item": {
        const source = buildSource(root);
        if (!scene || !source) {
          hooks.toast("Fill in the source first.");
          break;
        }
        const item: SceneItem = {
          id: crypto.randomUUID(),
          name: sourceLabel(source).split(":")[0],
          source,
          x: 0,
          y: 0,
          width: 0,
          height: 0,
          opacity: 1,
          visible: true,
          keep_aspect: true,
        };
        scene.items.push(item);
        void save(hooks);
        break;
      }
      case "remove-item":
        if (scene) {
          scene.items = scene.items.filter((i) => i.id !== itemId);
          void save(hooks);
        }
        break;
      case "toggle-visible": {
        const item = scene?.items.find((i) => i.id === itemId);
        if (item) {
          item.visible = !item.visible;
          void save(hooks);
        }
        break;
      }
      case "move-up":
      case "move-down": {
        if (!scene) break;
        const idx = scene.items.findIndex((i) => i.id === itemId);
        const to = act === "move-up" ? idx - 1 : idx + 1;
        if (idx >= 0 && to >= 0 && to < scene.items.length) {
          const [moved] = scene.items.splice(idx, 1);
          scene.items.splice(to, 0, moved);
          void save(hooks);
        }
        break;
      }
      case "commit":
        void run(() => api.scenesCommitPreview());
        break;
    }
  });

  area.addEventListener("change", (ev) => {
    const el = ev.target as HTMLInputElement | HTMLSelectElement;
    if (!local.data) return;

    if (el.dataset.aud) {
      const track = el.dataset.track === "microphone" ? "microphone" : "desktop";
      const value = Number((el as HTMLInputElement).value);
      const checked = (el as HTMLInputElement).checked;
      const name = el.dataset.aud;
      hooks.patchConfig((c) => {
        const t = c.audio[track];
        switch (name) {
          case "volume":
            t.volume = value / 100;
            break;
          case "gate":
            t.filters.gate_enabled = checked;
            break;
          case "gate_threshold":
            t.filters.gate_threshold_db = value;
            break;
          case "comp":
            t.filters.comp_enabled = checked;
            break;
          case "comp_threshold":
            t.filters.comp_threshold_db = value;
            break;
          case "comp_ratio":
            t.filters.comp_ratio = value;
            break;
          case "makeup":
            t.filters.makeup_db = value;
            break;
        }
      });
    } else if (el.id === "stinger-path") {
      local.data.collection.stinger_path = (el as HTMLInputElement).value.trim() || null;
      void save(hooks);
    } else if (el.id === "add-kind") {
      local.addKind = el.value as AddKind;
      hooks.rerender();
    } else if (el.id === "transition-kind" || el.id === "transition-ms") {
      const kind = (root.querySelector<HTMLSelectElement>("#transition-kind")?.value ?? "fade") as TransitionKind;
      const ms = Number(root.querySelector<HTMLInputElement>("#transition-ms")?.value ?? 300);
      void run(() => api.scenesSetTransition(kind, Math.max(0, Math.min(5000, ms || 0))));
    } else if (el.dataset.act === "studio") {
      void run(() => api.scenesSetStudioMode((el as HTMLInputElement).checked));
    } else if (el.dataset.act === "opacity") {
      const item = currentScene()?.items.find((i) => i.id === el.dataset.item);
      if (item) {
        item.opacity = Number(el.value) / 100;
        void save(hooks);
      }
    }
  });

  /* Floating docks: move by dragging the header; resize with the corner. */
  area.addEventListener("pointerdown", (ev) => {
    const t = ev.target as HTMLElement;
    const head = t.closest<HTMLElement>(".dock-floating .dock-head");
    if (!head || t.closest(".dock-btn")) return;
    const dockEl = head.closest<HTMLElement>(".dock-floating");
    const id = dockEl?.dataset.dock;
    const pos = id ? local.layout.floating[id] : undefined;
    if (!dockEl || !id || !pos) return;

    ev.preventDefault();
    const startX = ev.clientX;
    const startY = ev.clientY;
    const origin = { x: pos.x, y: pos.y };
    const onMove = (e: PointerEvent) => {
      pos.x = Math.max(0, Math.round(origin.x + e.clientX - startX));
      pos.y = Math.max(0, Math.round(origin.y + e.clientY - startY));
      dockEl.style.left = `${pos.x}px`;
      dockEl.style.top = `${pos.y}px`;
    };
    const onUp = () => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
      saveLayout();
    };
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
  });

  const resizeWatcher = new ResizeObserver((entries) => {
    let changed = false;
    for (const entry of entries) {
      const el = entry.target as HTMLElement;
      const pos = el.dataset.dock ? local.layout.floating[el.dataset.dock] : undefined;
      if (!pos) continue;
      const w = Math.round(el.offsetWidth);
      const h = Math.round(el.offsetHeight);
      if (w > 0 && h > 0 && (Math.abs(w - pos.w) > 2 || Math.abs(h - pos.h) > 2)) {
        pos.w = w;
        pos.h = h;
        changed = true;
      }
    }
    if (changed) saveLayout();
  });
  area.querySelectorAll<HTMLElement>(".dock-floating").forEach((el) => resizeWatcher.observe(el));

  /* Rearranging docks: drag a panel header onto another panel. */
  let dragged: string | null = null;
  area.addEventListener("dragstart", (ev) => {
    const handle = (ev.target as HTMLElement).closest<HTMLElement>("[data-dock-drag]");
    dragged = handle?.dataset.dockDrag ?? null;
    if (dragged && ev.dataTransfer) {
      ev.dataTransfer.setData("text/plain", dragged);
      ev.dataTransfer.effectAllowed = "move";
    }
  });
  area.addEventListener("dragover", (ev) => {
    if (dragged && (ev.target as HTMLElement).closest(".dock")) ev.preventDefault();
  });
  area.addEventListener("drop", (ev) => {
    const targetDock = (ev.target as HTMLElement).closest<HTMLElement>(".dock");
    if (dragged && targetDock?.dataset.dock) {
      ev.preventDefault();
      reorderDock(dragged, targetDock.dataset.dock);
      dragged = null;
      hooks.rerender();
    }
  });
  area.addEventListener("dragend", () => {
    dragged = null;
  });
}
