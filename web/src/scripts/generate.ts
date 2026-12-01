import { api, ApiError, errorMessage } from "../lib/api";
import { projectId } from "../lib/session";
import { clear, el, showEmpty } from "../lib/dom";
import { toast } from "../lib/toast";

type Control = {
  id: string;
  label?: string;
  kind?: string;
  default?: unknown;
  min?: number;
  max?: number;
  step?: number;
  options?: Array<string | number>;
  required?: boolean;
};
type Workflow = {
  target_id?: string;
  controls?: Control[];
  availability?: string;
  reason?: string | null;
};
type Variant = {
  id: string;
  label: string;
  health?: { state?: string; selectable?: boolean; missing_files?: string[] };
  workflow?: Workflow;
};
type Family = {
  id: string;
  label: string;
  kind?: string;
  variants: Variant[];
};
type ImageCatalog = { data?: { families?: Family[] }; families?: Family[] };
type Target = {
  id: string;
  label: string;
  input_kind?: string;
  controls?: Control[];
  health?: { state?: string };
};
type VideoCatalog = {
  data?: { providers?: Array<{ id: string; label: string; targets: Target[] }> };
  providers?: Array<{ id: string; label: string; targets: Target[] }>;
};

let imageFamilies: Family[] = [];
let imageControls: Control[] = [];
let videoTargets: Array<{ provider: string; target: Target }> = [];
let videoControls: Control[] = [];

function inputFor(control: Control): HTMLElement {
  const wrap = el("label", "block text-xs text-muted");
  wrap.append(document.createTextNode(control.label ?? control.id));
  const kind = control.kind ?? "text";
  if (kind === "select") {
    const select = el("select", "mt-1 w-full rounded-lg border border-line bg-surface px-3 py-2 text-sm");
    select.dataset.kind = typeof control.options?.[0] === "number" ? "number" : "text";
    for (const option of control.options ?? []) {
      const node = el("option", "", String(option));
      node.value = String(option);
      select.append(node);
    }
    if (control.default !== undefined) select.value = String(control.default);
    select.dataset.control = control.id;
    wrap.append(select);
    return wrap;
  }
  if (kind === "boolean") {
    const row = el("div", "mt-1 flex items-center gap-2");
    const input = el("input");
    input.type = "checkbox";
    input.checked = Boolean(control.default);
    input.dataset.control = control.id;
    input.dataset.kind = "boolean";
    row.append(input, el("span", "text-xs text-ink", "On"));
    wrap.append(row);
    return wrap;
  }
  const input = el("input", "mt-1 w-full rounded-lg border border-line bg-surface px-3 py-2 text-sm outline-none focus:border-accent");
  input.type = kind === "number" || kind === "integer" ? "number" : "text";
  if (control.min !== undefined) input.min = String(control.min);
  if (control.max !== undefined) input.max = String(control.max);
  if (control.step !== undefined) input.step = String(control.step);
  if (control.default !== undefined) input.value = String(control.default);
  input.dataset.control = control.id;
  input.dataset.kind = kind;
  wrap.append(input);
  return wrap;
}

function renderControls(container: HTMLElement | null, controls: Control[]): void {
  if (!container) return;
  clear(container);
  for (const control of controls) {
    if (control.id === "prompt") continue;
    container.append(inputFor(control));
  }
}

function values(container: HTMLElement | null): Record<string, unknown> {
  const result: Record<string, unknown> = {};
  if (!container) return result;
  container.querySelectorAll<HTMLInputElement | HTMLSelectElement>("[data-control]").forEach((node) => {
    const id = node.dataset.control;
    if (!id) return;
    if (node instanceof HTMLInputElement && node.type === "checkbox") {
      result[id] = node.checked;
    } else if (node.dataset.kind === "number") {
      result[id] = Number(node.value);
    } else if (node.dataset.kind === "integer") {
      result[id] = Math.round(Number(node.value));
    } else {
      result[id] = node.value;
    }
  });
  return result;
}

function operationId(prefix: string): string {
  return prefix + crypto.randomUUID().replaceAll("-", "");
}

function setStatus(id: string, text: string, tone = "muted"): void {
  const node = document.getElementById(id);
  if (!node) return;
  node.textContent = text;
  node.className = "text-xs " + (tone === "error" ? "text-danger" : tone === "ok" ? "text-ok" : "text-muted");
}

function fillImageFamilies(): void {
  const select = document.getElementById("image-family") as HTMLSelectElement | null;
  if (!select) return;
  select.replaceChildren();
  for (const family of imageFamilies) {
    const option = el("option", "", family.label || family.id);
    option.value = family.id;
    select.append(option);
  }
  fillImageVariants();
}

function fillImageVariants(): void {
  const familySelect = document.getElementById("image-family") as HTMLSelectElement | null;
  const variantSelect = document.getElementById("image-variant") as HTMLSelectElement | null;
  const state = document.getElementById("image-target-state");
  if (!familySelect || !variantSelect) return;
  const family = imageFamilies.find((item) => item.id === familySelect.value) ?? imageFamilies[0];
  variantSelect.replaceChildren();
  for (const variant of family?.variants ?? []) {
    const option = el("option", "", `${variant.label || variant.id}${variant.health?.state ? ` · ${variant.health.state}` : ""}`);
    option.value = variant.id;
    variantSelect.append(option);
  }
  const variant = family?.variants.find((item) => item.id === variantSelect.value) ?? family?.variants[0];
  imageControls = variant?.workflow?.controls ?? [];
  renderControls(document.getElementById("image-controls"), imageControls);
  if (state) {
    state.textContent = variant?.workflow?.availability ?? variant?.health?.state ?? "";
    state.className = "text-xs " + (variant?.workflow?.availability === "runnable" ? "text-ok" : "text-muted");
  }
}

function fillVideoTargets(): void {
  const select = document.getElementById("video-target") as HTMLSelectElement | null;
  if (!select) return;
  select.replaceChildren();
  for (const item of videoTargets) {
    const option = el("option", "", `${item.target.label || item.target.id}`);
    option.value = `${item.provider}::${item.target.id}`;
    select.append(option);
  }
  fillVideoControls();
}

function fillVideoControls(): void {
  const select = document.getElementById("video-target") as HTMLSelectElement | null;
  const state = document.getElementById("video-target-state");
  if (!select) return;
  const item = videoTargets.find((entry) => `${entry.provider}::${entry.target.id}` === select.value) ?? videoTargets[0];
  videoControls = item?.target.controls ?? [];
  renderControls(document.getElementById("video-controls"), videoControls);
  if (state) {
    state.textContent = item?.target.health?.state ?? "";
    state.className = "text-xs " + (item?.target.health?.state === "ready" ? "text-ok" : "text-muted");
  }
}

function findId(value: unknown, keys: string[]): string | null {
  if (typeof value === "string") return null;
  if (Array.isArray(value)) {
    for (const item of value) {
      const found = findId(item, keys);
      if (found) return found;
    }
    return null;
  }
  if (value && typeof value === "object") {
    const record = value as Record<string, unknown>;
    for (const key of keys) {
      if (typeof record[key] === "string") return record[key] as string;
    }
    for (const item of Object.values(record)) {
      const found = findId(item, keys);
      if (found) return found;
    }
  }
  return null;
}

function jobState(value: unknown): string | null {
  const found = findId(value, ["state", "status", "raw_state"]);
  return found?.toLowerCase() ?? null;
}

async function pollImage(pid: string, jobId: string): Promise<void> {
  setStatus("image-status", "Rendering…");
  for (let i = 0; i < 180; i += 1) {
    await new Promise((resolve) => setTimeout(resolve, 2000));
    try {
      const poll = await api<unknown>("/api/projects/image-producer/status", {
        method: "POST",
        body: JSON.stringify({
          schema: "studio.image-producer-operation/1",
          kind: "image_producer_status",
          owner_scope: `film_owner:${pid}`,
          image_producer_job_id: jobId
        })
      });
      const state = jobState(poll);
      setStatus("image-status", state ? `${state} · ${jobId}` : "Rendering…");
      if (state && ["published", "failed", "cancelled", "error"].includes(state)) {
        setStatus("image-status", state === "published" ? "Published · open Media" : `Ended: ${state}`,
          state === "published" ? "ok" : "error");
        toast(state === "published" ? "Image published" : `Image ${state}`, state === "published" ? "ok" : "error");
        return;
      }
    } catch (error) {
      setStatus("image-status", errorMessage(error), "error");
      return;
    }
  }
  setStatus("image-status", "Still rendering · check Jobs", "error");
}

async function submitImage(event: SubmitEvent): Promise<void> {
  event.preventDefault();
  const pid = projectId();
  if (!pid) return;
  const familySelect = document.getElementById("image-family") as HTMLSelectElement | null;
  const variantSelect = document.getElementById("image-variant") as HTMLSelectElement | null;
  const family = imageFamilies.find((item) => item.id === familySelect?.value);
  const variant = family?.variants.find((item) => item.id === variantSelect?.value);
  const prompt = (document.getElementById("image-prompt") as HTMLTextAreaElement | null)?.value.trim() ?? "";
  const targetId = variant?.workflow?.target_id;
  if (!targetId) {
    toast("This model has no workflow target", "error");
    return;
  }
  if (!prompt) {
    toast("Write a prompt first", "error");
    return;
  }
  const button = document.getElementById("image-submit") as HTMLButtonElement | null;
  if (button) button.disabled = true;
  try {
    const body = {
      schema: "studio.image-workflow-request/1",
      owner_scope: `film_owner:${pid}`,
      operation_id: operationId("imgop_"),
      target_id: targetId,
      prompt,
      controls: values(document.getElementById("image-controls")),
      references: [],
      batch: 1
    };
    const result = await api<unknown>("/api/projects/image-producer/workflow-submit", {
      method: "POST",
      body: JSON.stringify(body)
    });
    const jobId = findId(result, ["image_producer_job_id"]);
    if (!jobId) {
      setStatus("image-status", "Submit refused", "error");
      toast("The image submit was refused", "error");
      return;
    }
    setStatus("image-status", `Queued · ${jobId}`, "ok");
    toast("Image queued", "ok");
    void pollImage(pid, jobId);
  } catch (error) {
    setStatus("image-status", errorMessage(error), "error");
    toast(errorMessage(error), "error");
  } finally {
    if (button) button.disabled = false;
  }
}

async function pollVideo(pid: string, jobId: string): Promise<void> {
  setStatus("video-status", "Rendering…");
  for (let i = 0; i < 180; i += 1) {
    await new Promise((resolve) => setTimeout(resolve, 2000));
    try {
      const poll = await api<unknown>("/api/poll", {
        method: "POST",
        body: JSON.stringify({ id: jobId, expected_project_id: pid })
      });
      const state = jobState(poll);
      setStatus("video-status", state ? `${state} · ${jobId}` : "Rendering…");
      if (state && ["published", "ready", "failed", "cancelled", "error"].includes(state)) {
        setStatus("video-status", ["published", "ready"].includes(state) ? "Published · open Media" : `Ended: ${state}`,
          ["published", "ready"].includes(state) ? "ok" : "error");
        return;
      }
    } catch (error) {
      setStatus("video-status", errorMessage(error), "error");
      return;
    }
  }
  setStatus("video-status", "Still rendering · check Jobs", "error");
}

async function pollWan(pid: string, jobId: string): Promise<void> {
  setStatus("video-status", "Rendering…");
  for (let i = 0; i < 600; i += 1) {
    await new Promise((resolve) => setTimeout(resolve, 2000));
    try {
      const poll = await api<{ ok?: boolean; job?: { state?: string; progress?: number } }>(
        `/api/projects/${pid}/wan/${jobId}`
      );
      const job = poll.job ?? {};
      const state = (job.state ?? "").toLowerCase();
      const percent = typeof job.progress === "number" ? ` · ${Math.round(Math.min(1, Math.max(0, job.progress)) * 100)}%` : "";
      setStatus("video-status", state ? `${state}${percent} · ${jobId}` : "Rendering…");
      if (state && ["published", "failed", "cancelled", "error"].includes(state)) {
        setStatus("video-status", state === "published" ? "Published · open Media" : `Ended: ${state}`,
          state === "published" ? "ok" : "error");
        toast(state === "published" ? "Wan clip published" : `Wan ${state}`, state === "published" ? "ok" : "error");
        return;
      }
    } catch (error) {
      setStatus("video-status", errorMessage(error), "error");
      return;
    }
  }
  setStatus("video-status", "Still rendering · check Jobs", "error");
}

async function submitVideo(event: SubmitEvent): Promise<void> {
  event.preventDefault();
  const pid = projectId();
  if (!pid) return;
  const select = document.getElementById("video-target") as HTMLSelectElement | null;
  const item = videoTargets.find((entry) => `${entry.provider}::${entry.target.id}` === select?.value) ?? videoTargets[0];
  const prompt = (document.getElementById("video-prompt") as HTMLTextAreaElement | null)?.value.trim() ?? "";
  if (!item || !prompt) {
    toast("Choose a target and write a prompt", "error");
    return;
  }
  const button = document.getElementById("video-submit") as HTMLButtonElement | null;
  if (button) button.disabled = true;
  try {
    const controls = values(document.getElementById("video-controls"));
    if (item.provider === "wan-local") {
      const result = await api<{ ok?: boolean; job?: { id?: string }; job_id?: string }>(
        `/api/projects/${pid}/wan`,
        { method: "POST", body: JSON.stringify({ prompt, ...controls }) }
      );
      const jobId = result.job?.id ?? result.job_id ?? findId(result, ["job_id", "id"]);
      if (!jobId) {
        setStatus("video-status", "Submit refused", "error");
        toast("The Wan submit was refused", "error");
        return;
      }
      setStatus("video-status", `Queued · ${jobId}`, "ok");
      toast("Wan clip queued", "ok");
      void pollWan(pid, jobId);
      return;
    }
    const args = { ...controls, prompt };
    const body = {
      schema: "studio.generation-request/1",
      provider_id: item.provider,
      target_id: item.target.id,
      client_request_id: operationId("web_"),
      args,
      project_id: pid,
      approved_roots: []
    };
    const result = await api<unknown>("/api/submit", { method: "POST", body: JSON.stringify(body) });
    const jobId = findId(result, ["id", "job_id"]);
    if (!jobId) {
      setStatus("video-status", "Submit refused", "error");
      toast("The video submit was refused", "error");
      return;
    }
    setStatus("video-status", `Queued · ${jobId}`, "ok");
    toast("Video queued", "ok");
    void pollVideo(pid, jobId);
  } catch (error) {
    setStatus("video-status", errorMessage(error), "error");
    toast(errorMessage(error), "error");
  } finally {
    if (button) button.disabled = false;
  }
}

async function load(): Promise<void> {
  const pid = projectId();
  const empty = document.getElementById("generate-empty");
  if (!pid) {
    showEmpty(empty, "No project selected", "Open a project to generate media.");
    return;
  }
  try {
    const [models, targets, wan] = await Promise.all([
      api<ImageCatalog>("/api/models/catalog", {
        method: "POST",
        body: JSON.stringify({ check_classes: false })
      }),
      api<VideoCatalog>("/api/generation/catalog"),
      api<VideoCatalog>("/api/wan/catalog")
    ]);
    imageFamilies = (models.data?.families ?? models.families ?? []).filter((family) => family.kind === "image");
    videoTargets = [];
    for (const provider of [
      ...(targets.data?.providers ?? targets.providers ?? []),
      ...(wan.data?.providers ?? wan.providers ?? [])
    ]) {
      for (const target of provider.targets ?? []) {
        videoTargets.push({ provider: provider.id, target });
      }
    }
    fillImageFamilies();
    fillVideoTargets();
  } catch (error) {
    if (error instanceof ApiError && error.status === 401) {
      showEmpty(empty, "Not signed in", "Run cineo open and open the bootstrap link.");
      return;
    }
    toast(errorMessage(error), "error");
  }
}

export function initGenerate(): void {
  document.getElementById("image-form")?.addEventListener("submit", (event) => void submitImage(event as SubmitEvent));
  document.getElementById("video-form")?.addEventListener("submit", (event) => void submitVideo(event as SubmitEvent));
  document.getElementById("image-family")?.addEventListener("change", fillImageVariants);
  document.getElementById("image-variant")?.addEventListener("change", fillImageVariants);
  document.getElementById("video-target")?.addEventListener("change", fillVideoControls);
  void load();
}
