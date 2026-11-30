export function el<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  className?: string,
  text?: string
): HTMLElementTagNameMap[K] {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
}

export function clear(node: Element | null): void {
  if (node) node.replaceChildren();
}

export function showEmpty(node: Element | null, title: string, body: string): void {
  if (!node) return;
  node.replaceChildren();
  const wrap = el("div", "rounded-xl border border-line bg-surface-raised p-8 text-center");
  wrap.append(el("p", "text-sm font-medium text-ink", title), el("p", "mt-2 text-sm text-muted", body));
  node.append(wrap);
}

export function showError(node: Element | null, message: string): void {
  if (!node) return;
  node.replaceChildren();
  const wrap = el("div", "rounded-xl border border-danger/40 bg-danger/10 p-5 text-sm text-danger");
  wrap.textContent = message;
  node.append(wrap);
}

export function setText(id: string, value: string): void {
  const node = document.getElementById(id);
  if (node) node.textContent = value;
}

export function setStatusDot(id: string, ok: boolean | null): void {
  const node = document.getElementById(id);
  if (!node) return;
  node.className = "inline-block h-2 w-2 rounded-full";
  node.classList.add(ok === true ? "bg-ok" : ok === false ? "bg-danger" : "bg-muted");
}
