import { api, ApiError } from "../lib/api";
import { onEvent, startEvents, debounce } from "../lib/events";
import { projectId, withProject } from "../lib/session";
import { setStatusDot } from "../lib/dom";

type Health = {
  version: string;
  comfy: { configured: boolean; reachable: boolean; reason?: string | null };
  mcp: { enabled: boolean; profile: string; tools: number; route_tools: number };
  core: { loaded: boolean; routes: number };
};

type Capabilities = {
  mcp: {
    enabled: boolean;
    profile: string;
    tools: { total: number; route_tools: number };
    endpoint: string;
  };
};

type Recent = {
  projects: Array<{ project_id: string; name: string; available: boolean; item_count?: number }>;
};

type State = {
  project_id: string;
  revision: number;
  state: Record<string, unknown>;
};

async function loadStatus(): Promise<void> {
  try {
    const health = await api<Health>("/api/health");
    const comfy = health.comfy;
    const comfyText = !comfy.configured ? "ComfyUI not set" : comfy.reachable ? "ComfyUI ready" : "ComfyUI offline";
    for (const id of ["comfy-status", "bar-comfy"]) {
      const node = document.getElementById(id);
      if (node) node.textContent = comfyText;
    }
    setStatusDot("comfy-dot", comfy.reachable);
    setStatusDot("bar-comfy-dot", comfy.reachable);

    const capsule = await api<Capabilities>("/api/capabilities");
    const mcp = capsule.mcp;
    const mcpText = mcp.enabled ? `MCP ${mcp.tools.total} tools` : "MCP off";
    for (const id of ["mcp-status", "bar-mcp", "footer-mcp"]) {
      const node = document.getElementById(id);
      if (node) node.textContent = mcpText;
    }
    setStatusDot("mcp-dot", mcp.enabled);
    setStatusDot("bar-mcp-dot", mcp.enabled);
    const version = document.getElementById("app-version");
    if (version) version.textContent = `v${health.version}`;
    const session = document.getElementById("footer-session");
    if (session) session.textContent = "Signed in · local";
  } catch (error) {
    if (error instanceof ApiError && error.status === 401) {
      const session = document.getElementById("footer-session");
      if (session) session.textContent = "Not signed in · run cineo open";
      const mcp = document.getElementById("mcp-status");
      if (mcp) mcp.textContent = "MCP locked";
    }
  }
}

async function updateProjectBar(): Promise<void> {
  const pid = projectId();
  const link = document.getElementById("project-link") as HTMLAnchorElement | null;
  const name = document.getElementById("project-name");
  const context = document.getElementById("project-context");
  const revision = document.getElementById("project-revision");
  if (!pid) {
    if (link) {
      link.textContent = "No project";
      link.href = "/";
    }
    if (name) name.textContent = "";
    if (context) context.textContent = "Choose a project to begin.";
    if (revision) revision.classList.add("hidden");
    return;
  }
  if (link) link.href = withProject("/project/");
  try {
    const recent = await api<Recent>("/api/projects/recent");
    const entry = recent.projects.find((item) => item.project_id === pid);
    if (link) link.textContent = entry?.name ?? "Project";
    if (name) name.textContent = entry?.name ?? "Project";
    const state = await api<State>("/api/projects/state", {
      method: "POST",
      body: JSON.stringify({ project_ref: { project_id: pid } })
    });
    if (revision) {
      revision.textContent = `rev ${state.revision}`;
      revision.classList.remove("hidden");
    }
    if (context) {
      const mode = typeof state.state?.mode === "string" ? state.state.mode.replaceAll("_", " ") : "project";
      context.textContent = `${entry?.name ?? "Project"} · ${mode}`;
    }
  } catch {
    if (link) link.textContent = "Project unavailable";
    if (context) context.textContent = "The project could not be read.";
  }
}

function updateNav(): void {
  document.querySelectorAll<HTMLAnchorElement>("a[data-nav]").forEach((anchor) => {
    const key = anchor.dataset.nav;
    const href = key === "projects" ? "/" : `/${key}/`;
    anchor.href = withProject(href);
  });
}

export function initShell(): void {
  startEvents();
  updateNav();
  void loadStatus();
  void updateProjectBar();
  const refresh = debounce(() => {
    void updateProjectBar();
    void loadStatus();
  }, 400);
  onEvent((event) => {
    if (["project.changed", "shoot.changed", "script.changed", "poll"].includes(event.type)) {
      refresh();
    }
  });
  window.addEventListener("cineo:project-changed", () => {
    updateNav();
    void updateProjectBar();
  });
}
