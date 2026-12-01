import { api, ApiError, errorMessage } from "../lib/api";
import { onEvent, startEvents, debounce } from "../lib/events";
import { projectId } from "../lib/session";
import { clear, el, showEmpty } from "../lib/dom";
import { isActive, isFailed, jobAuthor, jobName, jobState, progressPercent, sortJobs, type Job } from "../lib/jobs";
import { titleCase } from "../lib/format";
import { toast } from "../lib/toast";

type JobsData = {
  jobs?: Job[];
  counts?: { running?: number; waiting?: number; failed?: number; [key: string]: number | undefined };
};

function stateChip(state: string): HTMLElement {
  const tone = isActive({ state })
    ? "border-accent/40 bg-accent/10 text-accent"
    : isFailed({ state })
      ? "border-danger/40 bg-danger/10 text-danger"
      : "border-line bg-surface text-muted";
  return el("span", `rounded-full border px-2 py-0.5 text-[11px] ${tone}`, titleCase(state));
}

function countChip(label: string, value: number | undefined): HTMLElement {
  return el("span", "rounded-full border border-line bg-surface px-3 py-1 font-mono text-xs text-muted",
    `${label} ${value ?? 0}`);
}

function jobRow(job: Job): HTMLElement {
  const row = el("div", "rounded-lg border border-line bg-surface px-4 py-3");
  const top = el("div", "flex flex-wrap items-start justify-between gap-2");
  const title = el("p", "min-w-0 flex-1 truncate text-sm font-medium", jobName(job));
  const meta = el("div", "flex items-center gap-2");
  meta.append(el("span", "text-xs text-muted", jobAuthor(job)), stateChip(jobState(job)));
  top.append(title, meta);
  row.append(top);
  const line = el("p", "mt-1 text-xs text-muted",
    [job.kind ?? job.module, job.reason_text, job.id ?? job.studio_job_id].filter(Boolean).join(" · "));
  row.append(line);
  if (isActive(job)) {
    const bar = el("div", "mt-3 h-1.5 overflow-hidden rounded-full bg-line");
    const fill = el("div", "h-full rounded-full bg-accent transition-[width]");
    fill.style.width = `${progressPercent(job)}%`;
    bar.append(fill);
    row.append(bar);
  }
  return row;
}

async function load(): Promise<void> {
  const pid = projectId();
  const list = document.getElementById("jobs-list");
  const empty = document.getElementById("jobs-empty");
  const subtitle = document.getElementById("jobs-subtitle");
  const counts = document.getElementById("job-counts");
  if (!pid) {
    list?.classList.add("hidden");
    empty?.classList.remove("hidden");
    if (empty) showEmpty(empty, "No project selected", "Open a project to see its jobs.");
    return;
  }
  list?.classList.remove("hidden");
  empty?.classList.add("hidden");
  if (subtitle) subtitle.textContent = `Image, video and delivery work for ${pid}.`;
  try {
    const [data, wan] = await Promise.all([
      api<JobsData>("/api/jobs/list", {
        method: "POST",
        body: JSON.stringify({ schema: "studio.jobs-list/1", owner_scope: `film_owner:${pid}`, limit: 200 })
      }),
      api<JobsData>(`/api/projects/${pid}/wan/jobs`)
    ]);
    if (!list) return;
    clear(list);
    if (counts) {
      counts.replaceChildren(
        countChip("Running", (data.counts?.running ?? 0) + (wan.counts?.running ?? 0)),
        countChip("Waiting", (data.counts?.waiting ?? 0) + (wan.counts?.waiting ?? 0)),
        countChip("Failed", (data.counts?.failed ?? 0) + (wan.counts?.failed ?? 0))
      );
    }
    const jobs = sortJobs([...(data.jobs ?? []), ...(wan.jobs ?? [])]);
    if (jobs.length === 0) {
      list.append(el("p", "p-4 text-sm text-muted", "No jobs yet."));
      return;
    }
    for (const job of jobs) list.append(jobRow(job));
  } catch (error) {
    if (error instanceof ApiError && error.status === 401) {
      if (empty) showEmpty(empty, "Not signed in", "Run cineo open and open the bootstrap link.");
      return;
    }
    toast(errorMessage(error), "error");
  }
}

export function initJobs(): void {
  startEvents();
  document.getElementById("refresh-jobs")?.addEventListener("click", () => void load());
  const refresh = debounce(() => void load(), 350);
  onEvent((event) => {
    if (["jobs.changed", "media.changed", "poll"].includes(event.type)) refresh();
  });
  void load();
}
