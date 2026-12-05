export function relativeTime(unix: number): string {
  const seconds = Math.max(0, Math.floor(Date.now() / 1000) - unix);
  if (seconds < 60) return "Just now";
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `${minutes}m ago`;
  const hours = Math.floor(minutes / 60);
  if (hours < 48) return `${hours}h ago`;
  return `${Math.floor(hours / 24)}d ago`;
}

export function exactTime(unix: number): string {
  return new Date(unix * 1000).toLocaleString([], {
    day: "numeric",
    month: "short",
    year: "numeric",
    hour: "2-digit",
    minute: "2-digit",
    hourCycle: "h23",
  });
}

export function retentionLabel(expiresAt: number): { text: string; warning: boolean } {
  const seconds = expiresAt - Math.floor(Date.now() / 1000);
  if (seconds <= 86400) return { text: "Drops today", warning: true };
  if (seconds <= 2 * 86400) return { text: "Drops tomorrow", warning: true };
  if (seconds <= 7 * 86400) {
    return { text: `Drops in ${Math.floor(seconds / 86400)} days`, warning: true };
  }
  return { text: `${Math.ceil(seconds / 86400)} days left`, warning: false };
}

export function openLabel(resourceType: string): string {
  switch (resourceType) {
    case "stack": return "Open stack";
    case "container": return "Open container";
    case "image": return "Open image";
    case "endpoint": return "Open endpoint";
    case "network": return "Open network";
    case "volume": return "Open volume";
    case "proposal": return "Open proposal";
    default: return "Open notice";
  }
}
