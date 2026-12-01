import { basicSetup } from "codemirror";
import { EditorState } from "@codemirror/state";
import { Decoration, EditorView, ViewPlugin, type ViewUpdate } from "@codemirror/view";
import { keymap } from "@codemirror/view";
import { api, ApiError, errorMessage } from "../lib/api";
import { onEvent, startEvents, debounce } from "../lib/events";
import { projectId } from "../lib/session";
import { clear, el, showEmpty } from "../lib/dom";
import { toast } from "../lib/toast";

type Scene = { text?: string; synopsis?: string; omitted?: boolean };
type Derived = {
  pages?: { total?: number };
  numbers?: Record<string, string>;
  lines?: unknown[];
  shots?: unknown[];
  characters?: unknown[];
};
type ScriptRead = {
  exists?: boolean;
  revision?: number;
  fountain?: string;
  state?: { scenes?: Record<string, Scene>; order?: string[] };
  derived?: Derived;
  error?: { message?: string };
};
type ScriptSave = { saved?: boolean; revision?: number; error?: { message?: string } };

let view: EditorView | null = null;
let revision = 0;
let dirty = false;
let loading = false;
let suppressDirty = false;

function classify(text: string): string | null {
  if (!text.trim()) return null;
  if (/^#{1,6} /.test(text)) return "cm-fountain-section";
  if (/^\[\[.*\]\]\s*$/.test(text)) return "cm-fountain-note";
  if (/^>.*<\s*$/.test(text)) return "cm-fountain-centered";
  if (/^[A-Za-z][A-Za-z0-9 ]*:\s+\S/.test(text)) return "cm-fountain-title";
  if (/^(INT|EXT|EST|INT\.\/EXT|INT\/EXT|I\/E)[. ]/.test(text)) return "cm-fountain-scene";
  if (/^[A-Z0-9 .'’\-]+ TO:\s*$/.test(text)) return "cm-fountain-transition";
  if (/^\(.*\)\s*$/.test(text)) return "cm-fountain-parenthetical";
  if (/^[A-Z][A-Z0-9 .'’\-()]*$/.test(text) && text.length < 64) return "cm-fountain-character";
  return null;
}

const fountainHighlighter = ViewPlugin.fromClass(
  class {
    decorations;
    constructor(editor: EditorView) {
      this.decorations = this.build(editor);
    }
    update(update: ViewUpdate) {
      if (update.docChanged || update.viewportChanged) this.decorations = this.build(update.view);
    }
    build(editor: EditorView) {
      const ranges = [];
      for (const { from, to } of editor.visibleRanges) {
        let pos = from;
        while (pos <= to) {
          const line = editor.state.doc.lineAt(pos);
          const className = classify(line.text);
          if (className) ranges.push(Decoration.line({ class: className }).range(line.from));
          pos = line.to + 1;
        }
      }
      return Decoration.set(ranges, true);
    }
  },
  { decorations: (plugin) => plugin.decorations }
);

const editorTheme = EditorView.theme({
  "&": { height: "36rem", backgroundColor: "transparent" },
  ".cm-scroller": { overflow: "auto", fontFamily: "var(--font-mono)", lineHeight: "1.7" },
  ".cm-content": { padding: "1rem 0", caretColor: "var(--color-accent)" },
  ".cm-gutters": {
    backgroundColor: "transparent",
    color: "var(--color-muted)",
    border: "none",
    paddingLeft: ".5rem"
  },
  ".cm-activeLine": { backgroundColor: "color-mix(in oklab, var(--color-accent) 5%, transparent)" },
  ".cm-activeLineGutter": { backgroundColor: "transparent", color: "var(--color-accent)" },
  ".cm-selectionBackground, &.cm-focused .cm-selectionBackground": {
    backgroundColor: "color-mix(in oklab, var(--color-accent) 24%, transparent) !important"
  },
  "&.cm-focused": { outline: "none" }
});

function markDirty(): void {
  dirty = true;
  const state = document.getElementById("script-state");
  if (state) {
    state.textContent = "Unsaved changes";
    state.className = "text-xs text-accent";
  }
}

function createEditor(container: HTMLElement, doc: string): void {
  view = new EditorView({
    parent: container,
    state: EditorState.create({
      doc,
      extensions: [
        basicSetup,
        fountainHighlighter,
        editorTheme,
        keymap.of([{ key: "Mod-s", preventDefault: true, run: () => { void save(); return true; } }]),
        EditorView.updateListener.of((update) => {
          if (update.docChanged && !suppressDirty) markDirty();
        })
      ]
    })
  });
}

function setDoc(text: string): void {
  if (!view) return;
  suppressDirty = true;
  view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: text } });
  suppressDirty = false;
  dirty = false;
}

function sceneHeading(scene: Scene | undefined, id: string): string {
  const first = scene?.text?.split("\n")[0]?.trim();
  return first || id;
}

function renderFacts(derived: Derived, text: string): void {
  const container = document.getElementById("script-facts");
  if (!container) return;
  const pages = typeof derived.pages?.total === "number" ? derived.pages.total.toFixed(2) : "—";
  const words = text.trim() ? text.trim().split(/\s+/).length : 0;
  const facts: Array<[string, string]> = [
    ["Pages", String(pages)],
    ["Words", words.toLocaleString()],
    ["Lines", String(derived.lines?.length ?? 0)],
    ["Shots", String(derived.shots?.length ?? 0)],
    ["Characters", String(derived.characters?.length ?? 0)],
    ["Scenes", String(Object.keys(derived.numbers ?? {}).length)]
  ];
  clear(container);
  for (const [label, value] of facts) {
    const card = el("div", "rounded-lg border border-line bg-surface px-2.5 py-2");
    card.append(el("p", "text-[10px] uppercase tracking-[0.12em] text-muted", label));
    card.append(el("p", "mt-1 truncate text-sm font-medium", value));
    container.append(card);
  }
}

function jumpToScene(heading: string): void {
  if (!view) return;
  const text = view.state.doc.toString();
  const at = text.indexOf(heading);
  if (at < 0) {
    toast("Scene heading is not in the editor", "error");
    return;
  }
  view.dispatch({
    selection: { anchor: at, head: Math.min(text.length, at + heading.length) },
    scrollIntoView: true
  });
  view.focus();
}

function renderScenes(data: ScriptRead): void {
  const container = document.getElementById("script-scenes");
  const count = document.getElementById("script-scene-count");
  if (!container) return;
  const scenes = data.state?.scenes ?? {};
  const order = (data.state?.order ?? Object.keys(scenes)).filter((id) => id in scenes);
  if (count) count.textContent = String(order.length);
  clear(container);
  if (order.length === 0) {
    container.append(el("p", "text-xs text-muted", "No scenes yet. Write a scene heading to start."));
    return;
  }
  for (const id of order) {
    const scene = scenes[id];
    if (scene?.omitted) continue;
    const button = el("button", "block w-full rounded-lg border border-line bg-surface px-2.5 py-2 text-left hover:border-accent/60");
    button.type = "button";
    const heading = sceneHeading(scene, id);
    button.append(el("p", "truncate text-xs font-medium", heading));
    const number = data.derived?.numbers?.[id];
    button.append(el("p", "mt-0.5 font-mono text-[10px] text-muted", `${number ? `${number} · ` : ""}${id}`));
    button.addEventListener("click", () => jumpToScene(heading));
    container.append(button);
  }
}

function applyData(data: ScriptRead): void {
  revision = typeof data.revision === "number" ? data.revision : 0;
  const revisionNode = document.getElementById("script-revision");
  if (revisionNode) revisionNode.textContent = revision ? `rev ${revision}` : "new";
  const state = document.getElementById("script-state");
  if (state) {
    state.textContent = data.exists ? `Saved · rev ${revision}` : "New script · rev 0";
    state.className = "text-xs text-muted";
  }
  const text = data.fountain ?? "";
  if (!view) {
    const container = document.getElementById("script-editor");
    if (container) createEditor(container, text);
  } else {
    setDoc(text);
  }
  renderFacts(data.derived ?? {}, text);
  renderScenes(data);
}

async function load(): Promise<void> {
  const pid = projectId();
  const body = document.getElementById("script-body");
  const empty = document.getElementById("script-empty");
  const subtitle = document.getElementById("script-subtitle");
  if (!pid) {
    body?.classList.add("hidden");
    empty?.classList.remove("hidden");
    if (empty) showEmpty(empty, "No project selected", "Open a project to edit its screenplay.");
    return;
  }
  body?.classList.remove("hidden");
  empty?.classList.add("hidden");
  if (loading) return;
  loading = true;
  const state = document.getElementById("script-state");
  if (state) state.textContent = "Loading…";
  try {
    const data = await api<ScriptRead>("/api/projects/script/read", {
      method: "POST",
      body: JSON.stringify({ project_ref: { project_id: pid }, view: "both" })
    });
    if (data.error) throw new Error(data.error.message ?? "Script unavailable");
    applyData(data);
    if (subtitle) subtitle.textContent = `${pid} · Fountain editor · scene ids preserved`;
  } catch (error) {
    if (error instanceof ApiError && error.status === 401) {
      if (empty) showEmpty(empty, "Not signed in", "Run cineo open and open the bootstrap link.");
      return;
    }
    if (state) {
      state.textContent = errorMessage(error);
      state.className = "text-xs text-danger";
    }
    toast(errorMessage(error), "error");
  } finally {
    loading = false;
  }
}

async function save(): Promise<void> {
  const pid = projectId();
  if (!pid || !view) return;
  const button = document.getElementById("script-save") as HTMLButtonElement | null;
  const state = document.getElementById("script-state");
  if (button) button.disabled = true;
  if (state) {
    state.textContent = "Saving…";
    state.className = "text-xs text-muted";
  }
  const body = view.state.doc.toString();
  try {
    const result = await api<ScriptSave>("/api/projects/script/write", {
      method: "POST",
      body: JSON.stringify({
        project_ref: { project_id: pid },
        expected_revision: revision,
        fountain: body,
        by: "artist"
      })
    });
    if (result.error) throw new Error(result.error.message ?? "Save refused");
    revision = typeof result.revision === "number" ? result.revision : revision + 1;
    dirty = false;
    if (state) {
      state.textContent = `Saved · rev ${revision}`;
      state.className = "text-xs text-ok";
    }
    toast("Script saved", "ok");
    await load();
  } catch (error) {
    if (state) {
      state.textContent = errorMessage(error);
      state.className = "text-xs text-danger";
    }
    const conflict = error instanceof ApiError && error.status === 409;
    toast(conflict ? `${errorMessage(error)} · reload to merge` : errorMessage(error), "error");
  } finally {
    if (button) button.disabled = false;
  }
}

export function initScript(): void {
  startEvents();
  document.getElementById("script-save")?.addEventListener("click", () => void save());
  document.getElementById("script-reload")?.addEventListener("click", () => {
    if (dirty && !window.confirm("Discard unsaved changes and reload?")) return;
    void load();
  });
  window.addEventListener("beforeunload", (event) => {
    if (dirty) event.preventDefault();
  });
  const refresh = debounce(() => {
    if (!dirty) void load();
    else {
      const state = document.getElementById("script-state");
      if (state) {
        state.textContent = "Changed elsewhere · save or reload";
        state.className = "text-xs text-accent";
      }
    }
  }, 400);
  onEvent((event) => {
    if (event.type === "script.changed" || event.type === "poll") refresh();
  });
  void load();
}
