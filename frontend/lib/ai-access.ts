import type { AiAccessState, AuditEvent } from "./types";

export const levels = ["locked", "read", "operate", "immediate"] as const;
export const labels = { locked: "Locked", read: "Read", operate: "Operate", immediate: "Immediate" };
export const tones = { locked: "muted", read: "ok", operate: "warn", immediate: "ai" };

export function arrowChoice(current: AiAccessState, key: string) {
  const step = key === "ArrowRight" || key === "ArrowDown" ? 1
    : key === "ArrowLeft" || key === "ArrowUp" ? -1 : 0;
  if (!step) return null;
  return levels[(levels.indexOf(current) + step + levels.length) % levels.length];
}

// The radio group has no transition that saves Immediate. Only the separate
// confirmation button can do that, including when the arrow keys wrap.
export function selectPolicy(saved: AiAccessState, choice: AiAccessState) {
  if (choice === saved) return { preview: false, save: null };
  if (choice === "immediate") return { preview: true, save: null };
  return { preview: false, save: choice };
}

export function grantScopeHelp(noun: "container" | "stack") {
  return noun === "stack"
    ? "This stack policy applies to stack actions only. Each container keeps its own policy for container actions."
    : "This container policy is independent of any stack policy.";
}

export function immediateGrantHelp(noun: "container" | "stack") {
  return `Direct start, stop and ordinary restart of this ${noun} still need an Immediate credential. An Operate credential queues a proposal.`;
}

export function auditLabel({ executionMode, outcome }: Pick<AuditEvent, "executionMode" | "outcome">) {
  if (outcome === "unknown") return "Completion unknown";
  if (executionMode === "denied") return "Denied";
  if (executionMode === "proposal" && outcome === "queued") return "Proposal queued";
  if (executionMode === "immediate") return outcome === "success" ? "Applied immediately" : "Immediate action failed";
  return outcome === "success" ? "Success" : "Failure";
}
