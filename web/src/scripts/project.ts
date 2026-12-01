import { api, ApiError, errorMessage } from "../lib/api";
import { onEvent, startEvents, debounce } from "../lib/events";
import { projectId } from "../lib/session";
import { clear, el, showEmpty } from "../lib/dom";
import { titleCase } from "../lib/format";
import { isActive, jobAuthor, jobName, jobState, progressPercent, sortJobs, type Job } from "../lib/jobs";
import { mediaKind, mediaLabel, mediaMeta, type MediaItem } from "../lib/media";
import { toast } from "../lib/toast";

type Project = { project_id: string; name: string; available: boolean; item_count?: number };
type Recent = { projects: Project[] };
type StateData = {
  project_id: string;
  revision: number;
  state: Record<string, unknown>;
  output_folder?: string;
  approved_roots?: string[];
};
type ScriptScene = {
  text?: string;
  synopsis?: string;
  omitted?: boolean;
  revision?: number;
};
type ScriptData = {
  exists?: boolean;
  revision?: number;
  state?: { title_page?: Array<{ key: string; value: string }>; scenes?: Record<string, ScriptScene> };
};
type JobsData = { jobs?: Job[]; counts?: Record<string, number> };
type MediaResponse = { ok: boolean; data?: { items?: MediaItem[] }; error?: { message?: string } };

let loading = false;
let scriptRevision = 0;

function statCard(label: string, value: string, detail = ""): HTMLElement {
  const card = el("div", "rounded-xl border border-line bg-surface-raised p-4");
  card.append(el("p", "text-xs uppercase tracking-[0.14em] text-muted", label));
  card.append(el("p", "mt-2 truncate text-lg font-medium", value));
  if (detail) card.append(el("p", "mt-1 text-xs text-muted", detail));
  return card;
}

function stateChip(state: string): HTMLElement {
  const tone = isActive({ state })
    ? "border-accent/40 bg-accent/10 text-accent"
    : state === "failed" || state === "error" || state === "cancelled"
      ? "border-danger/40 bg-danger/10 text-danger"
      : "border-line bg-surface text-muted";
  return el("span", `rounded-full border px-2 py-0.5 text-[11px] ${tone}`, titleCase(state));
}

function jobRow(job: Job): HTMLElement {
  const row = el("div", "rounded-lg border border-line bg-surface px-3 py-2");
  const top = el("div", "flex items-start justify-between gap-3");
  const title = el("p", "min-w-0 truncate text-sm", jobName(job));
  const chip = stateChip(jobState(job));
  top.append(title, chip);
  const meta = el("p", "mt-1 text-xs text-muted", `${jobAuthor(job)}${job.reason_text ? ` · ${job.reason_text}` : ""}`);
  row.append(top, meta);
  if (isActive(job)) {
    const bar = el("div", "mt-2 h-1 overflow-hidden rounded-full bg-line");
    const fill = el("div", "h-full rounded-full bg-accent");
    fill.style.width = `${progressPercent(job)}%`;
    bar.append(fill);
    row.append(bar);
  }
  return row;
}

function mediaCard(item: MediaItem): HTMLElement {
  const card = el("button", "group overflow-hidden rounded-lg border border-line bg-surface text-left hover:border-accent/60");
  card.type = "button";
  const frame = el("div", "relative aspect-video bg-black/40");
  if (item.thumb_url && mediaKind(item) !== "audio") {
    const image = el("img", "h-full w-full object-cover");
    image.src = item.thumb_url;
    image.alt = mediaLabel(item);
    image.loading = "lazy";
    image.addEventListener("error", () => image.remove());
    frame.append(image);
  } else {
    frame.append(el("div", "grid h-full place-items-center font-mono text-xs text-muted", mediaKind(item).toUpperCase()));
  }
  const body = el("div", "p-2");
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

function renderSummary(state: StateData): void {
  const container = document.getElementById("project-summary");
  if (!container) return;
  const mode = typeof state.state?.mode === "string" ? state.state.mode : "—";
  const target = typeof state.state?.selectedTargetId === "string" ? state.state.selectedTargetId : "—";
  const roots = Array.isArray(state.approved_roots) ? state.approved_roots.length : 0;
  container.replaceChildren(
    statCard("Revision", String(state.revision), "Project state"),
    statCard("Mode", titleCase(mode)),
    statCard("Generation target", target),
    statCard("Approved roots", String(roots), "Folders for this project")
  );
}

function renderScript(script: ScriptData): void {
  const container = document.getElementById("script-scenes");
  const revision = document.getElementById("script-revision");
  scriptRevision = typeof script.revision === "number" ? script.revision : 0;
  if (revision) revision.textContent = script.revision ? `rev ${script.revision}` : "";
  if (!container) return;
  clear(container);
  const scenes = script.state?.scenes;
  if (!scenes || Object.keys(scenes).length === 0) {
    container.append(el("p", "text-sm text-muted", "No screenplay yet. Import or write one through MCP."));
    return;
  }
  for (const [sceneId, scene] of Object.entries(scenes)) {
    const details = el("details", "rounded-lg border border-line bg-surface px-3 py-2");
    const summary = el("summary", "cursor-pointer list-none text-sm");
    const text = scene.text ?? "";
    const heading = text.split("\n")[0] || sceneId;
    const title = el("span", "font-medium", heading);
    const id = el("span", "ml-2 font-mono text-[11px] text-muted", sceneId);
    summary.append(title, id);
    details.append(summary);
    if (scene.synopsis) details.append(el("p", "mt-2 text-xs text-muted", scene.synopsis));
    const pre = el("pre", "mt-2 max-h-72 overflow-auto whitespace-pre-wrap font-sans text-xs leading-relaxed text-ink/80", text);
    details.append(pre);

    const edit = el("details", "mt-3 border-t border-line pt-2");
    edit.append(el("summary", "cursor-pointer text-xs text-accent", "Edit scene"));
    const form = el("form", "mt-2 space-y-2");
    const scriptText = el("textarea", "min-h-40 w-full rounded-md border border-line bg-surface p-2 font-mono text-xs text-ink outline-none focus:border-accent");
    scriptText.value = text;
    const synopsis = el("input", "w-full rounded-md border border-line bg-surface px-2 py-1.5 text-xs text-ink outline-none focus:border-accent");
    synopsis.value = scene.synopsis ?? "";
    synopsis.placeholder = "Synopsis";
    const save = el("button", "rounded-md bg-accent px-3 py-1.5 text-xs font-medium text-surface hover:opacity-90", "Save scene");
    save.type = "submit";
    form.append(scriptText, synopsis, save);
    form.addEventListener("submit", (event) => {
      event.preventDefault();
      void saveScene(sceneId, scriptText.value, synopsis.value);
    });
    edit.append(form);
    details.append(edit);
    container.append(details);
  }
}

async function saveScene(sceneId: string, text: string, synopsis: string): Promise<void> {
  const pid = projectId();
  if (!pid) return;
  try {
    const result = await api<{ error?: { message?: string }; revision?: number }>("/api/projects/script/scene/write", {
      method: "POST",
      body: JSON.stringify({
        project_ref: { project_id: pid },
        expected_revision: scriptRevision,
        scene: sceneId,
        text,
        synopsis,
        by: "artist"
      })
    });
    if (result.error) throw new Error(result.error.message ?? "Scene write refused");
    toast("Scene saved", "ok");
    await load();
  } catch (error) {
    toast(errorMessage(error), "error");
  }
}

function renderJobs(data: JobsData): void {
  const container = document.getElementById("project-jobs");
  if (!container) return;
  clear(container);
  const jobs = sortJobs(data.jobs ?? []);
  if (jobs.length === 0) {
    container.append(el("p", "text-sm text-muted", "No jobs in this project yet."));
    return;
  }
  for (const job of jobs.slice(0, 8)) container.append(jobRow(job));
}

function renderMedia(items: MediaItem[]): void {
  const container = document.getElementById("project-media");
  if (!container) return;
  clear(container);
  if (items.length === 0) {
    container.append(el("p", "col-span-full text-sm text-muted", "No media yet."));
    return;
  }
  for (const item of items.slice(0, 6)) container.append(mediaCard(item));
}

async function load(): Promise<void> {
  if (loading) return;
  const pid = projectId();
  const empty = document.getElementById("project-empty");
  const body = document.getElementById("brief-body");
  if (!pid) {
    body?.classList.add("hidden");
    empty?.classList.remove("hidden");
    if (empty) showEmpty(empty, "No project selected", "Open a project from the Projects page.");
    return;
  }
  body?.classList.remove("hidden");
  empty?.classList.add("hidden");
  loading = true;
  try {
    const recent = await api<Recent>("/api/projects/recent");
    const project = recent.projects.find((item) => item.project_id === pid);
    const title = document.getElementById("brief-title");
    const subtitle = document.getElementById("brief-subtitle");
    if (title) title.textContent = project?.name ?? "Project";
    if (subtitle) subtitle.textContent = project ? `${project.available ? "Available" : "Folder missing"} · ${pid}` : pid;
    const editorLink = document.getElementById("script-full-editor") as HTMLAnchorElement | null;
    if (editorLink) editorLink.href = `/script/?project=${encodeURIComponent(pid)}`;
    const previzLink = document.getElementById("script-previz") as HTMLAnchorElement | null;
    if (previzLink) previzLink.href = `/previz/?project=${encodeURIComponent(pid)}`;

    const [state, script, jobs] = await Promise.all([
      api<StateData>("/api/projects/state", {
        method: "POST",
        body: JSON.stringify({ project_ref: { project_id: pid } })
      }),
      api<ScriptData>("/api/projects/script/read", {
        method: "POST",
        body: JSON.stringify({ project_ref: { project_id: pid }, view: "structured" })
      }),
      api<JobsData>("/api/jobs/list", {
        method: "POST",
        body: JSON.stringify({ schema: "studio.jobs-list/1", owner_scope: `film_owner:${pid}`, limit: 50 })
      })
    ]);
    let mediaItems: MediaItem[] = [];
    try {
      const media = await api<MediaResponse>(`/api/projects/${pid}/media?limit=24`);
      mediaItems = media.data?.items ?? [];
    } catch {
      mediaItems = [];
    }
    renderSummary(state);
    renderScript(script);
    renderJobs(jobs);
    renderMedia(mediaItems);
    window.dispatchEvent(new CustomEvent("cineo:project-changed"));
  } catch (error) {
    if (error instanceof ApiError && error.status === 401) {
      if (body) showEmpty(body, "Not signed in", "Run cineo open and open the bootstrap link.");
      return;
    }
    toast(errorMessage(error), "error");
  } finally {
    loading = false;
  }
}

export function initProject(): void {
  startEvents();
  const close = document.getElementById("media-close");
  const dialog = document.getElementById("media-dialog") as HTMLDialogElement | null;
  close?.addEventListener("click", () => dialog?.close());
  dialog?.addEventListener("click", (event) => {
    if (event.target === dialog) dialog.close();
  });
  document.getElementById("refresh-project")?.addEventListener("click", () => void load());
  const refresh = debounce(() => void load(), 300);
  onEvent((event) => {
    if (["script.changed", "timeline.changed", "shoot.changed", "jobs.changed", "media.changed", "poll"].includes(event.type)) {
      if (event.type === "poll" || event.data?.project_id === projectId() || event.type === "jobs.changed" || event.type === "media.changed") {
        refresh();
      }
    }
  });
  void load();
}
