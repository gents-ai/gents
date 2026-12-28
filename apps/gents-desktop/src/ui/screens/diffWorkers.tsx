import { useEffect, useState, type ReactNode } from "react";
import { WorkerPoolContextProvider, useWorkerPool } from "@pierre/diffs/react";
// oxlint-disable-next-line import/default -- the bundler resolves a ?worker&url import to its URL
import WorkerUrl from "@pierre/diffs/worker/worker.js?worker&url";
import type { CodeThemes } from "@/ui/lib/codeAppearance";
import { usePreferences } from "@/ui/preferences";
import { HIGHLIGHTER } from "./pierreDiff";

/* All colouring runs in worker threads. On the page's own thread a long
   file held the view for seconds, and the first file in a language held it
   for about a second while the highlighter built that language's grammar,
   which stalled scrolling through a turn's files. A diff shows plain at
   once and takes its colours, fading in, when they are ready. Every diff
   shares one pool, which ends when the last diff goes. */
const POOL = {
  workerFactory: () => new Worker(WorkerUrl, { type: "module" }),
  poolSize: 2,
};

/* the pool keeps the theme it started with, so a theme chosen while a diff is
   open is given to it; one it already has is ignored */
function FollowTheme({ theme }: { theme: CodeThemes }) {
  const pool = useWorkerPool();
  useEffect(() => {
    /* a theme that can't load leaves the colors as they are */
    void pool?.setRenderOptions({ theme }).catch(() => {});
  }, [pool, theme]);
  return null;
}

export function DiffWorkers({ children }: { children: ReactNode }) {
  const theme = usePreferences((p) => p.codeThemes);
  const [highlighting] = useState(() => ({
    theme,
    langs: [],
    preferredHighlighter: HIGHLIGHTER,
  }));
  return (
    <WorkerPoolContextProvider poolOptions={POOL} highlighterOptions={highlighting}>
      <FollowTheme theme={theme} />
      {children}
    </WorkerPoolContextProvider>
  );
}
