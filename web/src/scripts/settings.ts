import { api, apiDelete, apiPost, apiPut, ApiError, errorMessage } from "../lib/api";
import { clear, el, showEmpty, setText } from "../lib/dom";
import { toast } from "../lib/toast";

type Setting = {
  value?: unknown;
  source?: string;
  reachable?: boolean;
  reason?: string | null;
  variable?: string;
  variable_set?: boolean;
};
type Settings = {
  plugin?: string;
  settings?: Record<string, Setting>;
};
type Folder = { id: string; name: string; available: boolean };
type Capabilities = {
  mcp: {
    enabled: boolean;
    profile: string;
    tools: { total: number; route_tools: number };
    endpoint: string;
  };
};

function valueOf(settings: Settings, key: string): string {
  const value = settings.settings?.[key]?.value;
  return value === null || value === undefined ? "" : String(value);
}

function renderFolders(folders: Folder[]): void {
  const list = document.getElementById("folder-list");
  setText("folder-count", String(folders.length));
  if (!list) return;
  clear(list);
  if (folders.length === 0) {
    list.append(el("p", "text-sm text-muted", "No approved folders yet."));
    return;
  }
  for (const folder of folders) {
    const row = el("div", "flex items-center justify-between gap-3 rounded-lg border border-line bg-surface px-3 py-2");
    const left = el("div", "min-w-0");
    left.append(el("p", "truncate text-sm", folder.name));
    left.append(el("p", "text-xs " + (folder.available ? "text-muted" : "text-danger"), folder.available ? "Available" : "Missing"));
    const remove = el("button", "rounded-md border border-line px-2.5 py-1 text-xs text-muted hover:border-danger/60 hover:text-danger", "Remove");
    remove.type = "button";
    remove.addEventListener("click", () => void removeFolder(folder));
    row.append(left, remove);
    list.append(row);
  }
}

async function removeFolder(folder: Folder): Promise<void> {
  try {
    await apiDelete(`/api/folders/${encodeURIComponent(folder.id)}`);
    toast("Folder removed", "ok");
    await loadFolders();
  } catch (error) {
    toast(errorMessage(error), "error");
  }
}

async function loadFolders(): Promise<void> {
  const data = await api<{ folders: Folder[] }>("/api/folders");
  renderFolders(data.folders);
}

async function loadSettings(): Promise<void> {
  const data = await api<Settings>("/api/settings");
  const settings = data.settings ?? {};
  const url = document.getElementById("comfy-url") as HTMLInputElement | null;
  const root = document.getElementById("comfy-root") as HTMLInputElement | null;
  const models = document.getElementById("comfy-models") as HTMLInputElement | null;
  const minutes = document.getElementById("unload-minutes") as HTMLInputElement | null;
  if (url) url.value = valueOf(data, "comfy_url");
  if (root) root.value = valueOf(data, "comfy_root");
  if (models) models.value = valueOf(data, "comfy_models");
  if (minutes) minutes.value = valueOf(data, "unload_after_minutes");
  const comfy = settings.comfy_url;
  const state = document.getElementById("comfy-state");
  const source = document.getElementById("comfy-source");
  if (state) {
    state.textContent = comfy?.reachable ? "reachable" : comfy?.source === "variable" ? "env override" : "offline";
    state.className = "font-mono text-xs " + (comfy?.reachable ? "text-ok" : "text-muted");
  }
  if (source) {
    const where = comfy?.source ? `Source: ${comfy.source}` : "";
    const reason = comfy?.reason ? ` · ${comfy.reason}` : "";
    source.textContent = `${where}${reason}`;
  }
}

async function loadCapabilities(): Promise<void> {
  const data = await api<Capabilities>("/api/capabilities");
  const mcp = data.mcp;
  setText("mcp-endpoint", mcp.endpoint || "/mcp");
  setText("mcp-profile", mcp.profile || "—");
  setText("mcp-tools", `${mcp.tools.total} (${mcp.tools.route_tools} route)`);
}

async function saveSettings(event: SubmitEvent): Promise<void> {
  event.preventDefault();
  const value = (id: string): string => (document.getElementById(id) as HTMLInputElement | null)?.value.trim() ?? "";
  const body: Record<string, unknown> = {};
  const url = value("comfy-url");
  body.comfy_url = url;
  body.comfy_root = value("comfy-root");
  body.comfy_models = value("comfy-models");
  const minutes = value("unload-minutes");
  if (minutes !== "") body.unload_after_minutes = Number(minutes);
  try {
    await apiPut<unknown>("/api/settings", body);
    toast("Settings saved", "ok");
    await loadSettings();
  } catch (error) {
    toast(errorMessage(error), "error");
  }
}

async function addFolder(event: SubmitEvent): Promise<void> {
  event.preventDefault();
  const input = document.getElementById("folder-path") as HTMLInputElement | null;
  if (!input || !input.value.trim()) return;
  try {
    await apiPost<unknown>("/api/folders", { path: input.value.trim() });
    input.value = "";
    toast("Folder approved", "ok");
    await loadFolders();
  } catch (error) {
    toast(errorMessage(error), "error");
  }
}

export function initSettings(): void {
  document.getElementById("engine-settings")?.addEventListener("submit", (event) => void saveSettings(event as SubmitEvent));
  document.getElementById("add-folder")?.addEventListener("submit", (event) => void addFolder(event as SubmitEvent));
  void (async () => {
    try {
      await Promise.all([loadSettings(), loadFolders(), loadCapabilities()]);
    } catch (error) {
      if (error instanceof ApiError && error.status === 401) {
        showEmpty(document.getElementById("settings-empty"), "Not signed in", "Run cineo open and open the bootstrap link.");
        return;
      }
      toast(errorMessage(error), "error");
    }
  })();
}
