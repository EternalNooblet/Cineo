import { api, apiPost, ApiError, errorMessage } from "../lib/api";
import { goToProject } from "../lib/session";
import { clear, el } from "../lib/dom";
import { toast } from "../lib/toast";

type Project = {
  project_id: string;
  name: string;
  available: boolean;
  item_count?: number;
  state?: string;
};

type Recent = { projects: Project[]; warning?: string };
type Folder = { id: string; name: string; available: boolean };
type ErrorBody = { error?: { code?: string; message?: string } };

function check(value: unknown): void {
  const body = value as ErrorBody;
  if (body?.error) throw new Error(body.error.message ?? body.error.code ?? "The request was refused");
}

function projectRow(project: Project): HTMLElement {
  const row = el("div", "flex items-center justify-between gap-3 rounded-lg border border-line bg-surface px-3 py-2.5");
  const left = el("div", "min-w-0");
  const title = el("p", "truncate text-sm font-medium", project.name || "Untitled");
  const meta = el("p", "mt-0.5 text-xs text-muted",
    `${project.available ? "Available" : "Missing folder"}${project.item_count !== undefined ? ` · ${project.item_count} items` : ""}`);
  left.append(title, meta);
  const actions = el("div", "flex shrink-0 gap-2");
  if (project.available) {
    const open = el("button", "rounded-md border border-line px-3 py-1.5 text-xs text-ink hover:border-accent/60 hover:text-accent", "Open");
    open.type = "button";
    open.addEventListener("click", () => void openProject(project));
    actions.append(open);
  }
  row.append(left, actions);
  return row;
}

async function openProject(project: Project): Promise<void> {
  try {
    const result = await apiPost<unknown>("/api/projects/open-recent", { project_id: project.project_id });
    check(result);
    goToProject(project.project_id);
  } catch (error) {
    toast(errorMessage(error), "error");
  }
}

async function loadFolders(): Promise<Folder[]> {
  const data = await api<{ folders: Folder[] }>("/api/folders");
  return data.folders.filter((folder) => folder.available);
}

function fillFolders(folders: Folder[]): void {
  const select = document.getElementById("folder-select") as HTMLSelectElement | null;
  const button = document.getElementById("create-project-button") as HTMLButtonElement | null;
  const hint = document.getElementById("folder-hint");
  if (!select) return;
  select.replaceChildren();
  if (folders.length === 0) {
    const option = el("option", "", "No approved folders");
    option.value = "";
    select.append(option);
    select.disabled = true;
    if (button) button.disabled = true;
    if (hint) {
      hint.textContent = "";
      const link = el("a", "text-accent hover:underline", "Add a folder in Settings");
      link.href = "/settings/";
      hint.append("No approved folder yet. ", link);
    }
    return;
  }
  select.disabled = false;
  if (button) button.disabled = false;
  if (hint) hint.textContent = "The project folder is created inside the approved folder.";
  for (const folder of folders) {
    const option = el("option", "", folder.name);
    option.value = folder.id;
    select.append(option);
  }
}

function renderProjects(projects: Project[]): void {
  const list = document.getElementById("project-list");
  const count = document.getElementById("project-count");
  if (count) count.textContent = String(projects.length);
  if (!list) return;
  clear(list);
  if (projects.length === 0) {
    const empty = el("div", "rounded-lg border border-dashed border-line p-6 text-center text-sm text-muted",
      "No projects yet. Create one from an approved folder.");
    list.append(empty);
    return;
  }
  for (const project of projects) list.append(projectRow(project));
}

async function loadProjects(): Promise<void> {
  const list = document.getElementById("project-list");
  try {
    const data = await api<Recent>("/api/projects/recent");
    renderProjects(data.projects);
    const folders = await loadFolders();
    fillFolders(folders);
  } catch (error) {
    if (error instanceof ApiError && error.status === 401) {
      if (list) {
        const link = el("a", "text-accent hover:underline", "Sign in with cineo open");
        link.href = "/login/";
        list.replaceChildren(el("p", "text-sm text-muted", "Not signed in. "), link);
      }
      return;
    }
    toast(errorMessage(error), "error");
    if (list) list.textContent = errorMessage(error);
  }
}

async function createProject(event: SubmitEvent): Promise<void> {
  event.preventDefault();
  const form = event.currentTarget as HTMLFormElement;
  const name = (form.elements.namedItem("name") as HTMLInputElement).value.trim();
  const folder = (form.elements.namedItem("folder_id") as HTMLSelectElement).value;
  if (!name || !folder) return;
  const button = document.getElementById("create-project-button") as HTMLButtonElement | null;
  if (button) button.disabled = true;
  try {
    const result = await apiPost<{ project?: { project_id: string }; error?: { message?: string } }>("/api/projects/create", {
      name,
      folder_id: folder
    });
    check(result);
    const project = result.project;
    if (!project) throw new Error("The project was not created");
    toast("Project created", "ok");
    goToProject(project.project_id);
  } catch (error) {
    toast(errorMessage(error), "error");
  } finally {
    if (button) button.disabled = false;
  }
}

export function initProjects(): void {
  const refresh = document.getElementById("refresh-projects");
  refresh?.addEventListener("click", () => void loadProjects());
  const form = document.getElementById("create-project") as HTMLFormElement | null;
  form?.addEventListener("submit", (event) => void createProject(event as SubmitEvent));
  void loadProjects();
}
