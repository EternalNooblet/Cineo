import { api, ApiError, errorMessage } from "../lib/api";
import { onEvent, startEvents, debounce } from "../lib/events";
import { projectId } from "../lib/session";
import { clear, el, showEmpty } from "../lib/dom";
import { mediaKind, mediaLabel, mediaMeta, type MediaItem } from "../lib/media";
import { toast } from "../lib/toast";

type MediaResponse = { ok: boolean; data?: { items?: MediaItem[]; total?: number }; error?: { message?: string } };

let activeKind = "all";

function mediaCard(item: MediaItem): HTMLElement {
  const card = el("button", "group overflow-hidden rounded-lg border border-line bg-surface text-left hover:border-accent/60");
  card.type = "button";
  const frame = el("div", "relative aspect-video bg-black/40");
  if (item.thumb_url && mediaKind(item) !== "audio") {
    const image = el("img", "h-full w-full object-cover opacity-90 group-hover:opacity-100");
    image.src = item.thumb_url;
    image.alt = mediaLabel(item);
    image.loading = "lazy";
    image.addEventListener("error", () => image.remove());
    frame.append(image);
  } else {
    frame.append(el("div", "grid h-full place-items-center font-mono text-xs text-muted", mediaKind(item).toUpperCase()));
  }
  const badge = el("span", "absolute left-2 top-2 rounded bg-black/70 px-1.5 py-0.5 font-mono text-[10px] uppercase text-ink/80", mediaKind(item));
  frame.append(badge);
  const body = el("div", "p-2.5");
  body.append(el("p", "truncate text-xs font-medium", mediaLabel(item)));
  const meta = mediaMeta(item);
  if (meta) body.append(el("p", "mt-0.5 truncate text-[11px] text-muted", meta));
  card.append(frame, body);
  card.addEventListener("click", () => openMedia(item));
  return card;
}

function openMedia(item: MediaItem): void {
  const dialog = document.getElementById("media-dialog") as HTMLDialogElement | null;
  const body = document.getElementById("media-body");
  const title = document.getElementById("media-title");
  if (!dialog || !body) return;
  body.replaceChildren();
  if (title) title.textContent = mediaLabel(item);
  if (!item.stream_url) {
    body.append(el("p", "p-6 text-sm text-muted", "This item has no playable file."));
  } else if (mediaKind(item) === "video") {
    const video = el("video", "max-h-[70vh] w-full");
    video.controls = true;
    video.autoplay = true;
    video.src = item.stream_url;
    body.append(video);
  } else if (mediaKind(item) === "audio") {
    const audio = el("audio", "w-full");
    audio.controls = true;
    audio.autoplay = true;
    audio.src = item.stream_url;
    body.append(audio);
  } else {
    const image = el("img", "max-h-[70vh] w-auto max-w-full");
    image.src = item.stream_url;
    image.alt = mediaLabel(item);
    body.append(image);
  }
  dialog.showModal();
}

function updateFilters(): void {
  document.querySelectorAll<HTMLButtonElement>(".media-filter").forEach((button) => {
    const value = button.dataset.kind ?? "all";
    button.className = "media-filter rounded-lg border px-3 py-2 text-sm " +
      (value === activeKind
        ? "border-accent/60 bg-accent/10 text-accent"
        : "border-line text-muted hover:text-ink");
  });
}

async function load(): Promise<void> {
  const pid = projectId();
  const grid = document.getElementById("media-grid-page");
  const empty = document.getElementById("media-empty");
  const subtitle = document.getElementById("media-subtitle");
  if (!pid) {
    grid?.classList.add("hidden");
    empty?.classList.remove("hidden");
    if (empty) showEmpty(empty, "No project selected", "Open a project to see its media.");
    return;
  }
  grid?.classList.remove("hidden");
  empty?.classList.add("hidden");
  if (subtitle) subtitle.textContent = `Pictures, clips and sounds owned by ${pid}.`;
  try {
    const response = await api<MediaResponse>(`/api/projects/${pid}/media?limit=200&kind=${activeKind}`);
    if (!response.ok) throw new Error(response.error?.message ?? "Media unavailable");
    const items = response.data?.items ?? [];
    if (!grid) return;
    clear(grid);
    if (items.length === 0) {
      grid.append(el("p", "col-span-full p-4 text-sm text-muted", "No media matches this filter."));
      return;
    }
    for (const item of items) grid.append(mediaCard(item));
  } catch (error) {
    if (error instanceof ApiError && error.status === 401) {
      if (empty) showEmpty(empty, "Not signed in", "Run cineo open and open the bootstrap link.");
      return;
    }
    toast(errorMessage(error), "error");
  }
}

export function initMedia(): void {
  startEvents();
  const dialog = document.getElementById("media-dialog") as HTMLDialogElement | null;
  document.getElementById("media-close")?.addEventListener("click", () => dialog?.close());
  dialog?.addEventListener("click", (event) => {
    if (event.target === dialog) dialog.close();
  });
  document.querySelectorAll<HTMLButtonElement>(".media-filter").forEach((button) => {
    button.addEventListener("click", () => {
      activeKind = button.dataset.kind ?? "all";
      updateFilters();
      void load();
    });
  });
  const refresh = debounce(() => void load(), 350);
  onEvent((event) => {
    if (["media.changed", "jobs.changed", "poll"].includes(event.type)) refresh();
  });
  void load();
}
