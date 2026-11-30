type Kind = "info" | "error" | "ok";

export function toast(message: string, kind: Kind = "info"): void {
  const region = document.getElementById("toasts");
  if (!region) return;
  const node = document.createElement("div");
  const tone =
    kind === "error"
      ? "border-danger/50 bg-danger/15 text-danger"
      : kind === "ok"
        ? "border-ok/50 bg-ok/15 text-ok"
        : "border-line bg-surface-raised text-ink";
  node.className = `pointer-events-auto rounded-lg border px-4 py-3 text-sm shadow-xl ${tone}`;
  node.textContent = message;
  region.append(node);
  window.setTimeout(() => {
    node.classList.add("opacity-0", "transition-opacity", "duration-300");
    window.setTimeout(() => node.remove(), 350);
  }, 4200);
}
