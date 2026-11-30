const STORAGE_KEY = "cineo.project";
const PROJECT_RE = /^prj_[0-9a-f]{32}$/;

export function projectId(): string | null {
  const value = new URL(window.location.href).searchParams.get("project");
  if (value && PROJECT_RE.test(value)) {
    localStorage.setItem(STORAGE_KEY, value);
    return value;
  }
  const saved = localStorage.getItem(STORAGE_KEY);
  return saved && PROJECT_RE.test(saved) ? saved : null;
}

export function setProjectId(value: string): void {
  if (!PROJECT_RE.test(value)) return;
  const url = new URL(window.location.href);
  url.searchParams.set("project", value);
  history.replaceState({}, "", url);
  localStorage.setItem(STORAGE_KEY, value);
}

export function projectQuery(): string {
  const value = projectId();
  return value ? `?project=${encodeURIComponent(value)}` : "";
}

export function withProject(href: string): string {
  const value = projectId();
  if (!value) return href;
  return `${href}${href.includes("?") ? "&" : "?"}project=${encodeURIComponent(value)}`;
}

export function goToProject(value: string): void {
  setProjectId(value);
  window.location.href = `/project/?project=${encodeURIComponent(value)}`;
}

export function scopeFor(project: string | null): string {
  return project ? `film_owner:${project}` : "film_owner:scratch";
}
