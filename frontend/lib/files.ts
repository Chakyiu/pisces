import type { ContainerFileEntry } from "./types";

export function sortFileEntries(entries: ContainerFileEntry[]): ContainerFileEntry[] {
  return [...entries].sort((a, b) => {
    if (a.kind !== b.kind) return a.kind === "folder" ? -1 : 1;
    const lower = a.name.toLowerCase().localeCompare(b.name.toLowerCase());
    return lower || a.name.localeCompare(b.name);
  });
}

export function joinPath(base: string, name: string): string {
  return `${base === "/" ? "" : base}/${name}`;
}

export function parentPath(path: string): string | null {
  if (path === "/") return null;
  const trimmed = path.replace(/\/+$/, "") || "/";
  if (trimmed === "/") return null;
  const index = trimmed.lastIndexOf("/");
  return index <= 0 ? "/" : trimmed.slice(0, index);
}

export function fileSize(value: number | null): string {
  if (value == null) return "--";
  if (!value) return "0 B";
  const gb = value / 1024 ** 3;
  if (gb >= 1) return `${gb < 10 ? gb.toFixed(1) : Math.round(gb)} GB`;
  const mb = value / 1024 ** 2;
  if (mb >= 1) return `${mb < 10 ? mb.toFixed(1) : Math.round(mb)} MB`;
  return `${Math.max(1, Math.round(value / 1024))} KB`;
}

const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

export function modifiedLabel(unix: number, nowMs = Date.now()): string {
  const thenMs = unix * 1000;
  const seconds = Math.floor((nowMs - thenMs) / 1000);
  if (seconds >= 0 && seconds < 24 * 3600) {
    if (seconds < 3600) return `${Math.max(1, Math.floor(seconds / 60))}m ago`;
    return `${Math.floor(seconds / 3600)}h ago`;
  }
  if (seconds >= 0 && seconds < 30 * 24 * 3600) {
    return `${Math.max(1, Math.floor(seconds / (24 * 3600)))}d ago`;
  }
  const date = new Date(thenMs);
  const now = new Date(nowMs);
  const day = `${MONTHS[date.getMonth()]} ${date.getDate()}`;
  return date.getFullYear() === now.getFullYear() ? day : `${day}, ${date.getFullYear()}`;
}
