export type MediaItem = {
  kind?: "image" | "video" | "audio" | string;
  item_id?: string;
  label?: string;
  name?: string;
  prompt?: string;
  width?: number;
  height?: number;
  duration_seconds?: number;
  kept?: boolean;
  kept_name?: string | null;
  rating?: number;
  rejected?: boolean;
  stream_url?: string;
  thumb_url?: string;
  stream_ref?: string;
};

export function mediaKind(item: MediaItem): "image" | "video" | "audio" {
  if (item.kind === "video" || item.kind === "audio") return item.kind;
  return "image";
}

export function mediaLabel(item: MediaItem): string {
  return item.kept_name ?? item.name ?? item.label ?? item.item_id ?? "Media";
}

export function mediaMeta(item: MediaItem): string {
  const parts: string[] = [];
  if (item.width && item.height) parts.push(`${item.width} × ${item.height}`);
  if (item.duration_seconds) parts.push(`${Math.round(item.duration_seconds)} s`);
  if (item.kept) parts.push("Kept");
  if (item.rejected) parts.push("Rejected");
  return parts.join(" · ");
}
