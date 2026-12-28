import { useMemo, type CSSProperties } from "react";
import type { ToolDiffLineView } from "@source-inc/gents-desktop-client";
import { PatchDiff } from "@pierre/diffs/react";
import { cn } from "@gents/ui/lib/utils";
import { excerptPatch } from "@/ui/lib/excerptPatch";
import { thinScrollbar } from "@/ui/lib/scrollbar";
import { useTheme } from "@/ui/preferences";
import type { Theme } from "@/ui/theme";
import { DiffWorkers } from "./diffWorkers";
import { optionsFor, TOKENS } from "./pierreDiff";

/* on the tool card's own surface rather than the page's */
const INLINE = { ...TOKENS, "--diff-view-bg": "transparent" } as CSSProperties;

/** A file tool's reported diff, drawn like the Changes panel's. */
export default function InlineDiff({
  path,
  lines,
  theme: fixed,
}: {
  path: string;
  lines: readonly ToolDiffLineView[];
  /** drawn in this theme rather than the app's */
  theme?: Theme;
}) {
  const followed = useTheme();
  const theme = fixed ?? followed;
  const patch = useMemo(() => excerptPatch(path, lines), [path, lines]);
  return (
    <DiffWorkers>
      <div
        style={INLINE}
        className={cn("max-h-72 overflow-y-auto rounded-md", thinScrollbar)}
      >
        <PatchDiff
          patch={patch}
          options={optionsFor(theme, lines[0]?.lineNumber ? "excerpt" : "unnumbered")}
        />
      </div>
    </DiffWorkers>
  );
}
