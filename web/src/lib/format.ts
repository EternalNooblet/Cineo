export function formatBytes(value: number | null | undefined): string {
  if (typeof value !== "number" || !Number.isFinite(value) || value <= 0) return "—";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let size = value;
  let unit = 0;
  while (size >= 1024 && unit < units.length - 1) {
    size /= 1024;
    unit += 1;
  }
  return `${size >= 10 || unit === 0 ? Math.round(size) : size.toFixed(1)} ${units[unit]}`;
}

export function formatDuration(seconds: number | null | undefined): string {
  if (typeof seconds !== "number" || !Number.isFinite(seconds) || seconds <= 0) return "—";
  const total = Math.round(seconds);
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  return h > 0 ? `${h}:${String(m).padStart(2, "0")}:${String(s).padStart(2, "0")}` : `${m}:${String(s).padStart(2, "0")}`;
}

export function formatFrames(frames: number | null | undefined, rate?: { num: number; den: number }): string {
  if (typeof frames !== "number") return "—";
  if (!rate || !rate.den) return `${frames} f`;
  return `${frames} f · ${formatDuration(frames * (rate.den / rate.num))}`;
}

export function formatDate(value: number | string | null | undefined): string {
  if (value === null || value === undefined) return "—";
  const date = typeof value === "number" ? new Date(value * 1000) : new Date(value);
  if (Number.isNaN(date.getTime())) return "—";
  return new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "short" }).format(date);
}

export function formatDimensions(width?: number | null, height?: number | null): string {
  return width && height ? `${width} × ${height}` : "—";
}

export function titleCase(value: string): string {
  return value.replace(/(^|[_\s-])([a-z])/g, (_, space, letter) => `${space ? " " : ""}${letter.toUpperCase()}`);
}
