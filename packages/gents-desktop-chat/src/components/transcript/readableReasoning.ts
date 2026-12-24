const WITHHELD = /^\s*\[(encrypted|redacted) reasoning\]\s*$/;

export function readableReasoning(
  reasoning: string | null | undefined,
): string | null {
  if (!reasoning) return null;
  const kept = reasoning
    .split("\n")
    .filter((line) => !WITHHELD.test(line))
    .join("\n")
    .trim();
  return kept || null;
}
