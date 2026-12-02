import type { ToolDiffLineView } from "@source-inc/gents-desktop-client";

const SIGN = { context: " ", removed: "-", added: "+" } as const;

export function excerptPatch(path: string, lines: readonly ToolDiffLineView[]): string {
  const side = (omitted: "added" | "removed") => {
    const shown = lines.filter((line) => line.kind !== omitted);
    const start = shown[0]?.lineNumber ?? lines[0]?.lineNumber ?? 1;
    return `${shown.length ? start : start - 1},${shown.length}`;
  };
  return [
    `--- a/${path}`,
    `+++ b/${path}`,
    `@@ -${side("added")} +${side("removed")} @@`,
    ...lines.map((line) => SIGN[line.kind] + line.text),
    "",
  ].join("\n");
}

export function excerptHunks(lines: readonly ToolDiffLineView[]): ToolDiffLineView[][] {
  const hunks: ToolDiffLineView[][] = [];
  for (const line of lines) {
    if (!hunks.length || line.hunkStart) hunks.push([]);
    hunks[hunks.length - 1].push(line);
  }
  return hunks;
}
