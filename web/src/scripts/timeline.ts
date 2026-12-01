import { api, ApiError, errorMessage } from "../lib/api";
import { onEvent, startEvents, debounce } from "../lib/events";
import { projectId } from "../lib/session";
import { clear, el, showEmpty } from "../lib/dom";
import { formatFrames } from "../lib/format";
import { toast } from "../lib/toast";

type Rate = { num: number; den: number };
type Item = [string, string, string, number, number, string];
type Track = { id: string; items: Item[] };
type Cut = {
  id: string;
  name: string;
  rate: Rate;
  length: number;
  music?: { track?: string; markers?: number };
  tracks: Track[];
};
type TimelineData = {
  exists?: boolean;
  revision?: number;
  active?: string | null;
  timelines?: Cut[];
};

function trackCard(track: Track, cut: Cut): HTMLElement {
  const card = el("div", "rounded-lg border border-line bg-surface p-3");
  const head = el("div", "flex items-center justify-between");
  head.append(el("span", "font-mono text-xs text-accent", track.id));
  head.append(el("span", "text-xs text-muted", `${track.items.length} item${track.items.length === 1 ? "" : "s"}`));
  card.append(head);
  if (track.items.length === 0) {
    card.append(el("p", "mt-2 text-xs text-muted", "Empty track"));
    return card;
  }
  const list = el("div", "mt-2 space-y-1");
  for (const item of track.items) {
    const [id, kind, label, start, end] = item;
    const row = el("div", "flex items-center gap-3 rounded-md bg-surface-raised px-2 py-1.5");
    row.append(el("span", "w-10 shrink-0 font-mono text-[11px] text-muted", id));
    row.append(el("span", "w-12 shrink-0 text-[11px] uppercase text-muted", kind));
    row.append(el("span", "min-w-0 flex-1 truncate text-xs", label));
    row.append(el("span", "shrink-0 font-mono text-[11px] text-muted",
      `${formatFrames(start, cut.rate)} → ${formatFrames(end, cut.rate)}`));
    list.append(row);
  }
  card.append(list);
  return card;
}

function renderCut(cut: Cut, active: boolean): HTMLElement {
  const card = el("div", "rounded-xl border bg-surface-raised p-5 " + (active ? "border-accent/50" : "border-line"));
  const head = el("div", "flex flex-wrap items-baseline justify-between gap-2");
  const title = el("h2", "text-sm font-medium", cut.name || cut.id);
  const meta = el("span", "font-mono text-xs text-muted",
    `${cut.rate.num}/${cut.rate.den} fps · ${formatFrames(cut.length, cut.rate)}${active ? " · active" : ""}`);
  head.append(title, meta);
  card.append(head);
  const tracks = el("div", "mt-4 grid gap-2");
  for (const track of cut.tracks) tracks.append(trackCard(track, cut));
  card.append(tracks);
  return card;
}

async function load(): Promise<void> {
  const pid = projectId();
  const body = document.getElementById("timeline-body");
  const empty = document.getElementById("timeline-empty");
  const subtitle = document.getElementById("timeline-subtitle");
  if (!pid) {
    body?.classList.add("hidden");
    empty?.classList.remove("hidden");
    if (empty) showEmpty(empty, "No project selected", "Open a project to see its cut.");
    return;
  }
  body?.classList.remove("hidden");
  empty?.classList.add("hidden");
  try {
    const data = await api<TimelineData>("/api/projects/timeline/read", {
      method: "POST",
      body: JSON.stringify({ project_ref: { project_id: pid }, detail: "summary" })
    });
    if (!body) return;
    clear(body);
    const cuts = data.timelines ?? [];
    if (!data.exists || cuts.length === 0) {
      body.append(el("p", "rounded-xl border border-dashed border-line p-8 text-center text-sm text-muted",
        "No cut yet. Create one through MCP or the timeline editor."));
      if (subtitle) subtitle.textContent = "No cut in this project.";
      return;
    }
    if (subtitle) subtitle.textContent = `${cuts.length} cut${cuts.length === 1 ? "" : "s"} · revision ${data.revision ?? "—"} · read-only`;
    for (const cut of cuts) body.append(renderCut(cut, cut.id === data.active));
  } catch (error) {
    if (error instanceof ApiError && error.status === 401) {
      if (empty) showEmpty(empty, "Not signed in", "Run cineo open and open the bootstrap link.");
      return;
    }
    toast(errorMessage(error), "error");
  }
}

export function initTimeline(): void {
  startEvents();
  document.getElementById("refresh-timeline")?.addEventListener("click", () => void load());
  const refresh = debounce(() => void load(), 350);
  onEvent((event) => {
    if (["timeline.changed", "script.changed", "poll"].includes(event.type)) refresh();
  });
  void load();
}
