import { api, ApiError, errorMessage } from "../lib/api";
import { onEvent, startEvents, debounce } from "../lib/events";
import { projectId } from "../lib/session";
import { clear, el, showEmpty } from "../lib/dom";
import { titleCase } from "../lib/format";
import { toast } from "../lib/toast";

type ExportFile = { name: string; url: string };
type ExportJob = {
  job_id: string;
  kind?: string;
  state?: string;
  progress?: number;
  folder?: string | null;
  files?: ExportFile[];
  number?: number;
};
type ExportsResponse = { ok: boolean; jobs?: ExportJob[] };

function exportRow(job: ExportJob): HTMLElement {
  const row = el("div", "rounded-lg border border-line bg-surface px-4 py-3");
  const top = el("div", "flex flex-wrap items-center justify-between gap-2");
  const left = el("div", "min-w-0");
  left.append(el("p", "truncate text-sm font-medium", `${titleCase(job.kind ?? "export")}${job.number ? ` #${job.number}` : ""}`));
  left.append(el("p", "mt-0.5 font-mono text-[11px] text-muted", job.job_id));
  const state = (job.state ?? "unknown").toLowerCase();
  const chip = el("span", "rounded-full border px-2 py-0.5 text-[11px] " +
    (state === "done" ? "border-ok/40 bg-ok/10 text-ok" : state.includes("fail") || state === "cancelled"
      ? "border-danger/40 bg-danger/10 text-danger" : "border-line bg-surface text-muted"), titleCase(state));
  top.append(left, chip);
  row.append(top);
  if (job.files && job.files.length > 0) {
    const files = el("div", "mt-3 flex flex-wrap gap-2");
    for (const file of job.files) {
      const link = el("a", "rounded-md border border-line px-2.5 py-1 text-xs text-accent hover:border-accent/60", file.name);
      link.href = file.url;
      link.target = "_blank";
      link.rel = "noopener";
      files.append(link);
    }
    row.append(files);
  } else if (state === "running" || state === "waiting" || state === "queued") {
    const bar = el("div", "mt-3 h-1.5 overflow-hidden rounded-full bg-line");
    const fill = el("div", "h-full rounded-full bg-accent");
    const progress = typeof job.progress === "number" ? job.progress : 0;
    fill.style.width = `${Math.max(0, Math.min(100, progress <= 1 ? progress * 100 : progress))}%`;
    bar.append(fill);
    row.append(bar);
  }
  return row;
}

async function load(): Promise<void> {
  const pid = projectId();
  const list = document.getElementById("export-list");
  const empty = document.getElementById("deliver-empty");
  const count = document.getElementById("export-count");
  const subtitle = document.getElementById("deliver-subtitle");
  if (!pid) {
    list?.classList.add("hidden");
    empty?.classList.remove("hidden");
    if (empty) showEmpty(empty, "No project selected", "Open a project to export its cut.");
    return;
  }
  list?.classList.remove("hidden");
  empty?.classList.add("hidden");
  if (subtitle) subtitle.textContent = `Export the active cut of ${pid} and download the package.`;
  try {
    const response = await api<ExportsResponse>(`/api/projects/${pid}/exports`);
    if (!list) return;
    clear(list);
    const jobs = response.jobs ?? [];
    if (count) count.textContent = String(jobs.length);
    if (jobs.length === 0) {
      list.append(el("p", "text-sm text-muted", "No exports yet."));
      return;
    }
    for (const job of jobs) list.append(exportRow(job));
  } catch (error) {
    if (error instanceof ApiError && error.status === 401) {
      if (empty) showEmpty(empty, "Not signed in", "Run cineo open and open the bootstrap link.");
      return;
    }
    toast(errorMessage(error), "error");
  }
}

async function startExport(event: SubmitEvent): Promise<void> {
  event.preventDefault();
  const pid = projectId();
  if (!pid) return;
  const kind = (document.getElementById("export-kind") as HTMLSelectElement | null)?.value ?? "film";
  const quality = (document.getElementById("export-quality") as HTMLSelectElement | null)?.value ?? "review";
  const status = document.getElementById("export-status");
  const button = document.getElementById("export-button") as HTMLButtonElement | null;
  if (button) button.disabled = true;
  if (status) status.textContent = "Exporting…";
  try {
    const result = await api<{ ok?: boolean; job_id?: string; state?: string; error?: { message?: string } }>(
      `/api/projects/${pid}/export`,
      { method: "POST", body: JSON.stringify({ kind, quality, wait_ms: 20_000 }) }
    );
    if (result.error) throw new Error(result.error.message ?? "The export was refused");
    if (status) status.textContent = result.state ? `${result.state} · ${result.job_id ?? ""}` : "Export started";
    toast("Export started", "ok");
    await load();
  } catch (error) {
    if (status) status.textContent = "";
    toast(errorMessage(error), "error");
  } finally {
    if (button) button.disabled = false;
  }
}

export function initDeliver(): void {
  startEvents();
  document.getElementById("export-form")?.addEventListener("submit", (event) => void startExport(event as SubmitEvent));
  document.getElementById("refresh-deliver")?.addEventListener("click", () => void load());
  const refresh = debounce(() => void load(), 400);
  onEvent((event) => {
    if (["jobs.changed", "timeline.changed", "poll"].includes(event.type)) refresh();
  });
  void load();
}
