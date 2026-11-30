import { titleCase } from "./format";

export type Job = {
  id?: string;
  job_id?: string;
  studio_job_id?: string;
  kind?: string;
  module?: string;
  state?: string;
  raw_state?: string;
  status?: string;
  progress?: number;
  label?: string;
  prompt?: string;
  by?: string;
  author?: string;
  reason_text?: string;
  reason_code?: string;
  created_at?: number | string;
  updated_at?: number | string;
  finished_at?: number | string;
};

const ACTIVE = new Set(["queued", "waiting", "running", "pending", "processing", "submitted"]);
const FAILED = new Set(["failed", "error", "cancelled", "canceled", "rejected"]);

export function jobState(job: Job): string {
  return (job.state ?? job.status ?? job.raw_state ?? "unknown").toLowerCase();
}

export function isActive(job: Job): boolean {
  return ACTIVE.has(jobState(job));
}

export function isFailed(job: Job): boolean {
  return FAILED.has(jobState(job));
}

export function progressPercent(job: Job): number {
  const value = typeof job.progress === "number" ? job.progress : 0;
  const normalized = value <= 1 ? value * 100 : value;
  return Math.max(0, Math.min(100, Math.round(normalized)));
}

export function jobName(job: Job): string {
  return job.label ?? job.prompt ?? job.id ?? job.job_id ?? job.studio_job_id ?? "Job";
}

export function jobAuthor(job: Job): string {
  const value = job.by ?? job.author ?? "artist";
  return value === "hermes" ? "Agent" : titleCase(value);
}

export function sortJobs(jobs: Job[]): Job[] {
  return [...jobs].sort((a, b) => {
    const active = Number(isActive(b)) - Number(isActive(a));
    if (active !== 0) return active;
    const failed = Number(isFailed(b)) - Number(isFailed(a));
    if (failed !== 0) return failed;
    return String(b.finished_at ?? b.updated_at ?? "").localeCompare(String(a.finished_at ?? a.updated_at ?? ""));
  });
}
