import { api, ApiError, errorMessage } from "../lib/api";
import { onEvent, startEvents, debounce } from "../lib/events";
import { projectId } from "../lib/session";
import { clear, el, showEmpty } from "../lib/dom";
import { formatFrames, titleCase } from "../lib/format";
import { toast } from "../lib/toast";

type Rate = { num: number; den: number };
type Source = { kind: string; ref: string };
type Clip = {
  id: string;
  type: string;
  duration_frames: number;
  source?: Source;
  source_in_frame?: number;
  source_rate?: Rate;
  media_info?: Record<string, unknown>;
  audio?: string;
  enabled?: boolean;
  label?: string;
  note?: string;
  record_start_frame?: number;
  gain_db?: number;
  fade_in_frames?: number;
  fade_out_frames?: number;
};
type MusicLane = { record_start_frame?: number; duration_frames?: number; track_sha256?: string; map_id?: string };
type Track = {
  id: string;
  kind: string;
  role?: string;
  enabled?: boolean;
  locked?: boolean;
  items?: Clip[];
  gain_db?: number;
  mute?: boolean;
  solo?: boolean;
  music?: MusicLane | null;
};
type Marker = { id: string; frame: number; name?: string; color?: string };
type Cut = { id: string; name: string; rate: Rate; length: number; tracks: Track[]; markers?: Marker[] };
type TimelineRead = {
  exists?: boolean;
  revision?: number;
  state?: { timelines?: Cut[]; active?: string | null };
  active?: string | null;
  error?: { code?: string; message?: string };
};
type ApplyAnswer = { revision?: number; error?: { code?: string; message?: string } };

type Placed = { clip: Clip; track: Track; start: number; index: number };
type Row = { track: Track; y: number; placed: Placed[]; music?: MusicLane };
type Hit = { x: number; y: number; w: number; h: number; placed: Placed; edge: "in" | "out" | null };

const HEADER = 88;
const RULER = 30;
const ROW_H = 44;
const GAP = 4;
const EDGE = 7;

const trackColors: Record<string, string> = {
  storyline: "#c79a52",
  overlay: "#5f9bb8",
  dialogue: "#6fae7e",
  music: "#9b83c4",
  effects: "#b7a05f",
  audio: "#6fae7e"
};

let cut: Cut | null = null;
let revision = 0;
let cutId: string | null = null;
let zoom = 2;
let playhead = 0;
let selection: { clipId: string; trackId: string } | null = null;
let rows: Row[] = [];
let hits: Hit[] = [];
let drag: {
  mode: "move" | "trim-in" | "trim-out";
  placed: Placed;
  startX: number;
  delta: number;
} | null = null;
let hoverEdge: "in" | "out" | null = null;
let scrubbing = false;
let loading = false;
let waveformCache = new Map<string, number[][]>();
let waveformLoading = new Set<string>();
let audioContext: AudioContext | null = null;
let previewAudio: HTMLAudioElement | null = null;
let previewUrl: string | null = null;

function canvas(): HTMLCanvasElement | null {
  return document.getElementById("timeline-canvas") as HTMLCanvasElement | null;
}

function setStatus(text: string, tone = "muted"): void {
  const node = document.getElementById("timeline-status");
  if (!node) return;
  node.textContent = text;
  node.className = "border-t border-line px-3 py-2 text-xs " +
    (tone === "error" ? "text-danger" : tone === "ok" ? "text-ok" : "text-muted");
}

function freeTrack(track: Track): boolean {
  return track.kind === "audio" || track.role === "overlay";
}

function colorFor(track: Track): string {
  return trackColors[track.role ?? ""] ?? trackColors[track.kind] ?? "#8b949b";
}

function clipStart(track: Track, clip: Clip, cursor: number): number {
  return freeTrack(track) ? (clip.record_start_frame ?? 0) : cursor;
}

function displayClip(track: Track): Clip[] {
  if (track.kind === "music" && track.music) {
    return [{
      id: "music-lane",
      type: "clip",
      duration_frames: track.music.duration_frames ?? 0,
      record_start_frame: track.music.record_start_frame ?? 0,
      label: "Song",
      source: { kind: "media", ref: "file:" + (track.music.track_sha256 ?? "") }
    }];
  }
  return track.items ?? [];
}

function layoutRows(current: Cut): number {
  rows = [];
  let y = RULER;
  for (const track of current.tracks) {
    const placed: Placed[] = [];
    let cursor = 0;
    for (const [index, clip] of displayClip(track).entries()) {
      const start = clipStart(track, clip, cursor);
      placed.push({ clip, track, start, index });
      cursor = start + (clip.duration_frames || 0);
    }
    rows.push({ track, y, placed, music: track.music ?? undefined });
    y += ROW_H + GAP;
  }
  return y + 14;
}

function cutLength(current: Cut): number {
  let length = Math.max(1, current.length || 0);
  for (const row of rows) {
    for (const { clip, start } of row.placed) length = Math.max(length, start + (clip.duration_frames || 0));
  }
  return length;
}

function truncate(ctx: CanvasRenderingContext2D, text: string, width: number): string {
  if (ctx.measureText(text).width <= width) return text;
  let value = text;
  while (value.length > 4 && ctx.measureText(value + "…").width > width) value = value.slice(0, -1);
  return value + "…";
}

function drawRuler(ctx: CanvasRenderingContext2D, current: Cut, length: number, width: number): void {
  ctx.fillStyle = "#14171a";
  ctx.fillRect(0, 0, width, RULER);
  ctx.fillStyle = "#2a2f33";
  ctx.fillRect(0, RULER - 1, width, 1);
  const fps = current.rate.den ? current.rate.num / current.rate.den : 24;
  const steps = [1, 2, 5, 10, 15, 30, 60, 120, 300, 600];
  const step = steps.find((value) => value * fps * zoom >= 56) ?? 600;
  ctx.font = "10px ui-monospace, monospace";
  ctx.textBaseline = "middle";
  for (let second = 0; second * fps <= length; second += step) {
    const x = HEADER + second * fps * zoom;
    if (x > width - 4) break;
    ctx.fillStyle = "#3a4045";
    ctx.fillRect(x, RULER - 8, 1, 8);
    ctx.fillStyle = "#9ba1a6";
    const minutes = Math.floor(second / 60);
    const label = `${minutes}:${String(second % 60).padStart(2, "0")}`;
    ctx.fillText(label, x + 4, RULER / 2);
  }
  ctx.fillStyle = "#9ba1a6";
  ctx.fillText("TRACK", 8, RULER / 2);
}

function drawWaveform(ctx: CanvasRenderingContext2D, ref: string, x: number, y: number, w: number, h: number): void {
  const peaks = waveformCache.get(ref);
  if (!peaks || peaks.length === 0 || w < 8) return;
  ctx.strokeStyle = "rgba(255,255,255,0.42)";
  ctx.lineWidth = 1;
  ctx.beginPath();
  const mid = y + h / 2;
  for (let px = 0; px < Math.min(w, 1600); px += 1) {
    const index = Math.min(peaks.length - 1, Math.floor((px / Math.min(w, 1600)) * peaks.length));
    const [low, high] = peaks[index] ?? [0, 0];
    const top = mid - Math.max(-1, Math.min(1, high)) * (h * 0.36);
    const bottom = mid - Math.max(-1, Math.min(1, low)) * (h * 0.36);
    ctx.moveTo(x + px, top);
    ctx.lineTo(x + px, bottom);
  }
  ctx.stroke();
}

function draw(): void {
  const element = canvas();
  if (!element || !cut) return;
  const length = cutLength(cut);
  if (!Number.isFinite(playhead)) playhead = 0;
  playhead = Math.max(0, Math.min(playhead, Math.max(0, length - 1)));
  const width = Math.max(520, HEADER + length * zoom + 24);
  const height = layoutRows(cut);
  const dpr = window.devicePixelRatio || 1;
  element.width = Math.round(width * dpr);
  element.height = Math.round(height * dpr);
  element.style.width = `${width}px`;
  element.style.height = `${height}px`;
  const ctx = element.getContext("2d");
  if (!ctx) return;
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  ctx.clearRect(0, 0, width, height);
  ctx.fillStyle = "#111315";
  ctx.fillRect(0, 0, width, height);

  // Rows and clips.
  hits = [];
  for (const [index, row] of rows.entries()) {
    const y = row.y;
    ctx.fillStyle = index % 2 === 0 ? "#171a1d" : "#15181b";
    ctx.fillRect(0, y, width, ROW_H);
    ctx.fillStyle = "#9ba1a6";
    ctx.font = "10px ui-monospace, monospace";
    ctx.textBaseline = "middle";
    ctx.fillText(row.track.id, 8, y + 14);
    ctx.fillStyle = colorFor(row.track);
    ctx.fillText((row.track.role ?? row.track.kind).toUpperCase(), 8, y + 30);
    if (row.track.locked) {
      ctx.fillStyle = "#d6a85f";
      ctx.fillText("LOCK", 8, y + 42);
    }

    for (const placed of row.placed) {
      const { clip, start } = placed;
      const dragged = drag && drag.placed.clip.id === clip.id ? drag.delta : 0;
      const x = HEADER + (start + (drag?.mode === "move" ? dragged : 0)) * zoom;
      let w = Math.max(2, (clip.duration_frames || 0) * zoom);
      if (drag?.mode === "trim-in" && drag.placed.clip.id === clip.id) w = Math.max(2, w - drag.delta * zoom);
      if (drag?.mode === "trim-out" && drag.placed.clip.id === clip.id) w = Math.max(2, w + drag.delta * zoom);
      const selected = selection?.clipId === clip.id;
      const color = clip.type === "gap" ? "#202529" : colorFor(row.track);
      ctx.globalAlpha = clip.enabled === false ? 0.45 : 1;
      ctx.fillStyle = color;
      ctx.beginPath();
      ctx.roundRect(x, y + 4, w, ROW_H - 8, 4);
      ctx.fill();
      if (selected) {
        ctx.strokeStyle = "#f0d5a6";
        ctx.lineWidth = 2;
        ctx.stroke();
      }
      ctx.globalAlpha = 1;
      if (clip.type !== "gap") {
        if (row.track.kind === "audio" || row.track.role === "music") {
          const ref = clip.source?.ref ?? "";
          drawWaveform(ctx, ref, x + 1, y + 9, w - 2, ROW_H - 18);
        }
        ctx.save();
        ctx.beginPath();
        ctx.rect(x + 3, y + 4, Math.max(1, w - 6), ROW_H - 8);
        ctx.clip();
        ctx.fillStyle = "#101214";
        ctx.font = "11px ui-monospace, monospace";
        const label = clip.label || clip.id;
        ctx.fillText(truncate(ctx, label, Math.max(4, w - 8)), x + 5, y + ROW_H / 2 + 1);
        ctx.restore();
      }
      if (selected && clip.type !== "gap") {
        ctx.fillStyle = "#f0d5a6";
        ctx.fillRect(x, y + 4, 3, ROW_H - 8);
        ctx.fillRect(x + w - 3, y + 4, 3, ROW_H - 8);
      }
      hits.push({ x, y: y + 4, w, h: ROW_H - 8, placed, edge: null });
    }
  }

  drawRuler(ctx, cut, length, width);

  // Markers.
  for (const marker of cut.markers ?? []) {
    const x = HEADER + marker.frame * zoom;
    ctx.fillStyle = marker.color || "#d6a85f";
    ctx.beginPath();
    ctx.moveTo(x, RULER - 2);
    ctx.lineTo(x - 4, RULER - 9);
    ctx.lineTo(x + 4, RULER - 9);
    ctx.closePath();
    ctx.fill();
  }

  // Playhead.
  const px = HEADER + playhead * zoom;
  ctx.strokeStyle = "#e8745f";
  ctx.lineWidth = 1.5;
  ctx.beginPath();
  ctx.moveTo(px, 0);
  ctx.lineTo(px, height);
  ctx.stroke();
  ctx.fillStyle = "#e8745f";
  ctx.beginPath();
  ctx.moveTo(px - 4, 0);
  ctx.lineTo(px + 4, 0);
  ctx.lineTo(px, 7);
  ctx.closePath();
  ctx.fill();

  const label = document.getElementById("timeline-playhead-label");
  if (label) {
    const seconds = playhead * cut.rate.den / cut.rate.num;
    const minutes = Math.floor(seconds / 60);
    const rest = Math.floor(seconds % 60);
    label.textContent = `playhead ${playhead} f · ${minutes}:${String(rest).padStart(2, "0")}`;
  }
}

function ensureWaveforms(): void {
  if (!cut) return;
  const pid = projectId();
  if (!pid) return;
  for (const row of rows) {
    if (row.track.kind !== "audio" && row.track.role !== "music") continue;
    for (const { clip } of row.placed) {
      const ref = clip.source?.ref;
      if (!ref || waveformCache.has(ref) || waveformLoading.has(ref) || clip.type === "gap") continue;
      waveformLoading.add(ref);
      void api<{ peaks?: number[][]; error?: { message?: string } }>("/api/projects/timeline/peaks", {
        method: "POST",
        body: JSON.stringify({
          project_ref: { project_id: pid },
          ref,
          buckets_per_second: 40
        })
      }).then((answer) => {
        if (answer.peaks) {
          waveformCache.set(ref, answer.peaks);
          draw();
        }
      }).catch(() => {
        // A silent or offline source simply renders without a waveform.
      }).finally(() => waveformLoading.delete(ref));
    }
  }
}

function findHit(x: number, y: number): Hit | null {
  for (const hit of hits) {
    if (x >= hit.x - EDGE && x <= hit.x + hit.w + EDGE && y >= hit.y && y <= hit.y + hit.h) {
      const edge = x <= hit.x + EDGE ? "in" : x >= hit.x + hit.w - EDGE ? "out" : null;
      return { ...hit, edge };
    }
  }
  return null;
}

function frameAt(x: number): number {
  return Math.max(0, Math.round((x - HEADER) / zoom));
}

function renderMixer(): void {
  const container = document.getElementById("timeline-mixer");
  if (!container || !cut) return;
  clear(container);
  const audio = cut.tracks.filter((track) => track.kind === "audio");
  if (audio.length === 0) return;
  for (const track of audio) {
    const card = el("div", "rounded-xl border border-line bg-surface-raised p-3");
    const head = el("div", "flex items-center justify-between");
    head.append(el("span", "font-mono text-xs text-accent", track.id));
    head.append(el("span", "text-[11px] text-muted", `${track.role ?? "audio"} · ${(track.items ?? []).length} clip${(track.items ?? []).length === 1 ? "" : "s"}`));
    card.append(head);
    const row = el("div", "mt-2 flex items-end gap-2");
    const gain = numberField("Gain dB", track.gain_db ?? 0, -60, 24, 0.1);
    gain.wrap.className = "min-w-0 flex-1 text-[11px] text-muted";
    row.append(gain.wrap);
    const set = el("button", "rounded-md bg-accent px-2.5 py-1.5 text-xs font-medium text-surface hover:opacity-90", "Set");
    set.type = "button";
    set.addEventListener("click", () => {
      void applyOps([{ op: "set_track", track: track.id, gain_db: Number(gain.input.value) || 0 }], `Set ${track.id} gain`);
    });
    row.append(set);
    row.append(toggleButton(track.mute ? "Mute on" : "Mute", () => {
      void applyOps([{ op: "set_track", track: track.id, mute: !track.mute }], `${track.mute ? "Unmute" : "Mute"} ${track.id}`);
    }, track.mute));
    row.append(toggleButton(track.solo ? "Solo on" : "Solo", () => {
      void applyOps([{ op: "set_track", track: track.id, solo: !track.solo }], `${track.solo ? "Unsolo" : "Solo"} ${track.id}`);
    }, track.solo));
    card.append(row);
    container.append(card);
  }
}

function renderInspector(): void {  const container = document.getElementById("timeline-inspector");
  if (!container || !cut) return;
  clear(container);
  const placed = selection
    ? rows.flatMap((row) => row.placed).find((item) => item.clip.id === selection?.clipId)
    : null;
  const track = placed?.track ?? (selection ? cut.tracks.find((item) => item.id === selection?.trackId) : null);

  if (!placed || !track) {
    const hint = el("div", "rounded-xl border border-dashed border-line bg-surface-raised p-5 text-sm text-muted lg:col-span-2",
      "Select a clip on the canvas to edit it. Drag a clip to move it; drag either edge to trim. Click the ruler to move the playhead.");
    container.append(hint);
    return;
  }

  const clipCard = el("div", "rounded-xl border border-line bg-surface-raised p-4");
  const head = el("div", "flex items-start justify-between gap-3");
  head.append(el("h2", "min-w-0 truncate text-sm font-medium", placed.clip.label || placed.clip.id));
  head.append(el("span", "rounded-full border border-line px-2 py-0.5 font-mono text-[10px] text-muted", placed.clip.id));
  clipCard.append(head);
  clipCard.append(el("p", "mt-1 text-xs text-muted",
    `${track.id} · starts ${formatFrames(placed.start, cut.rate)} · ${formatFrames(placed.clip.duration_frames, cut.rate)}`));

  if (track.kind === "audio" || track.role === "music") {
    const grid = el("div", "mt-3 grid grid-cols-2 gap-2 text-xs");
    const gain = numberField("Gain dB", placed.clip.gain_db ?? 0, -60, 24, 0.1);
    const fadeIn = numberField("Fade in (frames)", placed.clip.fade_in_frames ?? 0, 0, 100000, 1);
    const fadeOut = numberField("Fade out (frames)", placed.clip.fade_out_frames ?? 0, 0, 100000, 1);
    grid.append(gain.wrap, fadeIn.wrap, fadeOut.wrap);
    const apply = el("button", "rounded-md bg-accent px-3 py-1.5 text-xs font-medium text-surface hover:opacity-90", "Apply mix");
    apply.type = "button";
    apply.addEventListener("click", () => {
      const fadeInValue = Math.max(0, Math.round(Number(fadeIn.input.value) || 0));
      const fadeOutValue = Math.max(0, Math.round(Number(fadeOut.input.value) || 0));
      void applyOps([
        { op: "set_gain", clip: placed.clip.id, gain_db: Number(gain.input.value) || 0 },
        { op: "set_fades", clip: placed.clip.id, fade_in_frames: fadeInValue, fade_out_frames: fadeOutValue }
      ], `Mix ${placed.clip.label || placed.clip.id}`);
    });
    const preview = el("button", "rounded-md border border-line px-3 py-1.5 text-xs text-muted hover:border-accent/60 hover:text-ink", "Preview sound");
    preview.type = "button";
    preview.addEventListener("click", () => void previewClip(placed, track));
    grid.append(apply, preview);
    clipCard.append(grid);
    clipCard.append(el("p", "mt-2 text-[11px] text-muted",
      "Gain and fades are written into the cut, so preview and export use the same mix."));
  } else {
    clipCard.append(el("p", "mt-3 text-xs text-muted",
      `Source ${placed.clip.source?.kind ?? "—"} · in ${placed.clip.source_in_frame ?? 0} · ${placed.clip.audio === "on" ? "sound on" : "silent"}`));
  }

  const trackCard = el("div", "rounded-xl border border-line bg-surface-raised p-4");
  trackCard.append(el("h2", "text-sm font-medium", `Track ${track.id}`));
  trackCard.append(el("p", "mt-1 text-xs text-muted", `${titleCase(track.role ?? track.kind)}${track.locked ? " · locked" : ""}`));
  const mixer = el("div", "mt-3 flex flex-wrap items-end gap-2 text-xs");
  if (track.kind === "audio") {
    const gain = numberField("Track gain dB", track.gain_db ?? 0, -60, 24, 0.1);
    mixer.append(gain.wrap);
    const apply = el("button", "rounded-md bg-accent px-3 py-1.5 text-xs font-medium text-surface hover:opacity-90", "Set track");
    apply.type = "button";
    apply.addEventListener("click", () => {
      void applyOps([{ op: "set_track", track: track.id, gain_db: Number(gain.input.value) || 0 }], `Set ${track.id} gain`);
    });
    mixer.append(apply);
    mixer.append(toggleButton(track.mute ? "Unmute" : "Mute", () => {
      void applyOps([{ op: "set_track", track: track.id, mute: !track.mute }], `${track.mute ? "Unmute" : "Mute"} ${track.id}`);
    }, track.mute));
    mixer.append(toggleButton(track.solo ? "Unsolo" : "Solo", () => {
      void applyOps([{ op: "set_track", track: track.id, solo: !track.solo }], `${track.solo ? "Unsolo" : "Solo"} ${track.id}`);
    }, track.solo));
  } else {
    mixer.append(toggleButton(track.locked ? "Unlock" : "Lock", () => {
      void applyOps([{ op: "set_track", track: track.id, locked: !track.locked }], `${track.locked ? "Unlock" : "Lock"} ${track.id}`);
    }, track.locked));
  }
  trackCard.append(mixer);
  container.append(clipCard, trackCard);
}

function numberField(label: string, value: number, min: number, max: number, step: number): { wrap: HTMLElement; input: HTMLInputElement } {
  const wrap = el("label", "block text-[11px] text-muted");
  wrap.append(document.createTextNode(label));
  const input = el("input", "mt-1 w-full rounded-md border border-line bg-surface px-2 py-1.5 font-mono text-xs text-ink outline-none focus:border-accent");
  input.type = "number";
  input.min = String(min);
  input.max = String(max);
  input.step = String(step);
  input.value = String(value);
  wrap.append(input);
  return { wrap, input };
}

function toggleButton(label: string, action: () => void, on: boolean | undefined): HTMLElement {
  const button = el("button", "rounded-md border px-3 py-1.5 text-xs " +
    (on ? "border-accent/60 bg-accent/10 text-accent" : "border-line text-muted hover:border-accent/60 hover:text-ink"), label);
  button.type = "button";
  button.addEventListener("click", action);
  return button;
}

async function applyOps(ops: Array<Record<string, unknown>>, label: string): Promise<void> {
  const pid = projectId();
  if (!pid) return;
  setStatus("Saving…");
  try {
    const requestId = "web_" + crypto.randomUUID().replaceAll("-", "");
    const answer = await api<ApplyAnswer>("/api/projects/timeline/apply", {
      method: "POST",
      body: JSON.stringify({
        project_ref: { project_id: pid },
        expected_revision: revision,
        ops,
        label,
        by: "artist",
        request_id: requestId
      })
    });
    if (answer.error) throw new Error(answer.error.message ?? answer.error.code ?? "Edit refused");
    revision = typeof answer.revision === "number" ? answer.revision : revision;
    toast(label, "ok");
    await load();
  } catch (error) {
    setStatus(errorMessage(error), "error");
    toast(errorMessage(error), "error");
  }
}

async function previewClip(placed: Placed, track: Track): Promise<void> {
  const pid = projectId();
  const ref = placed.clip.source?.ref;
  if (!pid || !ref) {
    toast("This clip has no sound source", "error");
    return;
  }
  try {
    setStatus("Loading sound…");
    const answer = await api<{ sound?: { mime?: string; data_base64?: string }; error?: { message?: string } }>(
      "/api/projects/timeline/peaks",
      {
        method: "POST",
        body: JSON.stringify({ project_ref: { project_id: pid }, ref, buckets_per_second: 4, sound: true })
      }
    );
    if (answer.error) throw new Error(answer.error.message ?? "Sound unavailable");
    const encoded = answer.sound?.data_base64;
    if (!encoded) throw new Error("No sound for this clip");
    const bytes = Uint8Array.from(atob(encoded), (char) => char.charCodeAt(0));
    const blob = new Blob([bytes], { type: answer.sound?.mime ?? "audio/flac" });
    stopPreview();
    previewUrl = URL.createObjectURL(blob);
    previewAudio = new Audio(previewUrl);
    audioContext ??= new AudioContext();
    await audioContext.resume();
    const source = audioContext.createMediaElementSource(previewAudio);
    const gain = audioContext.createGain();
    const db = (placed.clip.gain_db ?? 0) + (track.gain_db ?? 0);
    gain.gain.value = Math.pow(10, db / 20);
    source.connect(gain).connect(audioContext.destination);
    previewAudio.addEventListener("ended", stopPreview, { once: true });
    await previewAudio.play();
    setStatus(`Previewing ${placed.clip.label || placed.clip.id} at ${db.toFixed(1)} dB`, "ok");
  } catch (error) {
    setStatus(errorMessage(error), "error");
    toast(errorMessage(error), "error");
  }
}

function stopPreview(): void {
  if (previewAudio) {
    previewAudio.pause();
    previewAudio = null;
  }
  if (previewUrl) {
    URL.revokeObjectURL(previewUrl);
    previewUrl = null;
  }
}

function renderCutSelect(cuts: Cut[]): void {
  const select = document.getElementById("timeline-cut") as HTMLSelectElement | null;
  if (!select) return;
  select.replaceChildren();
  for (const item of cuts) {
    const option = el("option", "", item.name || item.id);
    option.value = item.id;
    select.append(option);
  }
  if (cutId) select.value = cutId;
}

async function load(): Promise<void> {
  const pid = projectId();
  const empty = document.getElementById("timeline-empty");
  const scroll = document.getElementById("timeline-scroll");
  const subtitle = document.getElementById("timeline-subtitle");
  if (!pid) {
    if (scroll) scroll.classList.add("hidden");
    empty?.classList.remove("hidden");
    if (empty) showEmpty(empty, "No project selected", "Open a project to edit its cut.");
    return;
  }
  if (loading) return;
  loading = true;
  try {
    const data = await api<TimelineRead>("/api/projects/timeline/read", {
      method: "POST",
      body: JSON.stringify({ project_ref: { project_id: pid }, detail: "full" })
    });
    if (data.error) throw new Error(data.error.message ?? data.error.code ?? "Timeline unavailable");
    revision = typeof data.revision === "number" ? data.revision : 0;
    const cuts = data.state?.timelines ?? [];
    if (!data.exists || cuts.length === 0) {
      cut = null;
      if (scroll) scroll.classList.add("hidden");
      if (subtitle) subtitle.textContent = "No cut in this project.";
      setStatus("No cut yet. Create one through MCP or the API.", "error");
      return;
    }
    if (scroll) scroll.classList.remove("hidden");
    const active = data.state?.active ?? data.active ?? null;
    cutId = cutId && cuts.some((item) => item.id === cutId) ? cutId : (active ?? cuts[0].id);
    cut = cuts.find((item) => item.id === cutId) ?? cuts[0];
    cutId = cut.id;
    renderCutSelect(cuts);
    const revisionNode = document.getElementById("timeline-revision");
    if (revisionNode) revisionNode.textContent = `rev ${revision}`;
    if (subtitle) subtitle.textContent = `${cuts.length} cut${cuts.length === 1 ? "" : "s"} · drag clips, trim edges, mix sound`;
    draw();
    ensureWaveforms();
    renderMixer();
    renderInspector();
    setStatus(`rev ${revision} · ${cut.tracks.length} tracks · ${formatFrames(cutLength(cut), cut.rate)}`);
  } catch (error) {
    if (error instanceof ApiError && error.status === 401) {
      if (empty) showEmpty(empty, "Not signed in", "Run cineo open and open the bootstrap link.");
      return;
    }
    setStatus(errorMessage(error), "error");
    toast(errorMessage(error), "error");
  } finally {
    loading = false;
  }
}

function pointer(event: PointerEvent): { x: number; y: number } {
  const element = canvas();
  if (!element) return { x: 0, y: 0 };
  const rect = element.getBoundingClientRect();
  return { x: event.clientX - rect.left, y: event.clientY - rect.top };
}

function selectPlaced(placed: Placed | null): void {
  selection = placed ? { clipId: placed.clip.id, trackId: placed.track.id } : null;
  draw();
  renderInspector();
}

function setupCanvas(): void {
  const element = canvas();
  if (!element) return;
  element.addEventListener("pointerdown", (event) => {
    if (!cut) return;
    const { x, y } = pointer(event);
    if (y < RULER) {
      scrubbing = true;
      playhead = Math.min(frameAt(x), Math.max(0, cutLength(cut) - 1));
      element.setPointerCapture(event.pointerId);
      draw();
      return;
    }
    const hit = findHit(x, y);
    if (!hit) {
      selectPlaced(null);
      return;
    }
    selectPlaced(hit.placed);
    if (hit.placed.track.locked) {
      toast(`Track ${hit.placed.track.id} is locked`, "error");
      return;
    }
    element.setPointerCapture(event.pointerId);
    drag = {
      mode: hit.edge === "in" ? "trim-in" : hit.edge === "out" ? "trim-out" : "move",
      placed: hit.placed,
      startX: x,
      delta: 0
    };
  });
  element.addEventListener("pointermove", (event) => {
    const { x, y } = pointer(event);
    if (scrubbing && cut) {
      playhead = Math.min(frameAt(x), Math.max(0, cutLength(cut) - 1));
      draw();
      return;
    }
    if (drag) {
      drag.delta = Math.round((x - drag.startX) / zoom);
      draw();
      return;
    }
    const hit = findHit(x, y);
    const edge = hit?.edge ?? null;
    if (edge !== hoverEdge) {
      hoverEdge = edge;
      element.style.cursor = edge ? "ew-resize" : hit ? "grab" : "default";
    }
  });
  const finish = (event: PointerEvent) => {
    const { x } = pointer(event);
    if (scrubbing) {
      scrubbing = false;
      try { element.releasePointerCapture(event.pointerId); } catch { /* already released */ }
      return;
    }
    if (!drag || !cut) return;
    const delta = Math.round((x - drag.startX) / zoom);
    const current = drag;
    drag = null;
    try { element.releasePointerCapture(event.pointerId); } catch { /* already released */ }
    if (Math.abs(delta) < 1) {
      draw();
      return;
    }
    if (current.mode === "trim-in" || current.mode === "trim-out") {
      void applyOps([{
        op: "trim",
        clip: current.placed.clip.id,
        edge: current.mode === "trim-in" ? "in" : "out",
        delta
      }], `${current.mode === "trim-in" ? "Trim in" : "Trim out"} ${current.placed.clip.label || current.placed.clip.id}`);
      return;
    }
    if (freeTrack(current.placed.track)) {
      void applyOps([{ op: "move", clips: [current.placed.clip.id], delta }],
        `Move ${current.placed.clip.label || current.placed.clip.id}`);
    } else {
      void applyOps([{ op: "slide", clip: current.placed.clip.id, delta }],
        `Slide ${current.placed.clip.label || current.placed.clip.id}`);
    }
  };
  element.addEventListener("pointerup", finish);
  element.addEventListener("pointercancel", finish);
  element.addEventListener("pointerleave", () => {
    if (!drag && !scrubbing) {
      hoverEdge = null;
      element.style.cursor = "default";
    }
  });
}

export function initTimeline(): void {
  startEvents();
  setupCanvas();
  document.getElementById("refresh-timeline")?.addEventListener("click", () => void load());
  document.getElementById("timeline-zoom")?.addEventListener("input", (event) => {
    zoom = Number((event.target as HTMLInputElement).value) || 2;
    draw();
    ensureWaveforms();
  });
  document.getElementById("timeline-split")?.addEventListener("click", () => {
    if (!cut) return;
    void applyOps([{ op: "split", at_frame: playhead }], `Split at ${playhead}`);
  });
  document.getElementById("timeline-delete")?.addEventListener("click", () => {
    if (!selection) {
      toast("Select a clip first", "error");
      return;
    }
    void applyOps([{ op: "delete", clips: [selection.clipId], ripple: false }], "Delete clip");
  });
  document.getElementById("timeline-marker")?.addEventListener("click", () => {
    void applyOps([{ op: "add_marker", frame: playhead, name: `Marker ${playhead}` }], "Add marker");
  });
  document.getElementById("timeline-duck")?.addEventListener("click", () => {
    void applyOps([{ op: "auto_duck", target_role: "music", key_role: "dialogue" }], "Duck music under dialogue");
  });
  document.getElementById("timeline-cut")?.addEventListener("change", (event) => {
    const next = (event.target as HTMLSelectElement).value;
    if (!next || next === cutId) return;
    cutId = next;
    void applyOps([{ op: "set_active", timeline: next }], "Switch cut");
  });
  window.addEventListener("resize", debounce(() => draw(), 200));
  const refresh = debounce(() => {
    if (!drag && !scrubbing) void load();
  }, 400);
  onEvent((event) => {
    if (["timeline.changed", "script.changed", "media.changed", "poll"].includes(event.type)) refresh();
  });
  void load();
}
