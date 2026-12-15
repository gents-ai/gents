import type { ReasoningEffort } from "@source-inc/gents-desktop-client";

const LABEL: Record<ReasoningEffort, string> = {
  none: "No reasoning",
  minimal: "Minimal",
  low: "Low",
  medium: "Medium",
  high: "High",
  xhigh: "Extra high",
  max: "Max",
  ultra: "Ultra",
};

export function effortLabel(effort: ReasoningEffort): string {
  return LABEL[effort];
}

export function effortPhrase(effort: ReasoningEffort | null): string {
  if (effort === "none") return LABEL.none;
  return `${effort ? LABEL[effort] : "Provider default"} effort`;
}
