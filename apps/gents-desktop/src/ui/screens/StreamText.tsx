import { useEffect, useMemo, useRef, useState } from "react";
import { Markdown } from "./Markdown";
import { reducedMotion } from "@/motion";
import {
  closeOpenFence,
  initialReveal,
  revealedLength,
  stepReveal,
  type RevealState,
} from "./stream-reveal";

/* how much of each streamed reply has been shown, so a reply drawn again
   (its session reopened, its row scrolled back into view) starts where the
   reader left it instead of typing out from its first character */
const SHOWN_KEPT = 64;
const shownBefore = new Map<string, number>();
function keepShown(key: string, length: number) {
  shownBefore.delete(key);
  shownBefore.set(key, length);
  if (shownBefore.size > SHOWN_KEPT)
    shownBefore.delete(shownBefore.keys().next().value!);
}

export function StreamText({
  text,
  directives = false,
  onRevealed,
  revealKey,
}: {
  text: string;
  /** as Markdown's: the caller says whether this is the model's own reply */
  directives?: boolean;
  /** told the length of `text` once every character of it is shown, and
      null while some are not */
  onRevealed?: (length: number | null) => void;
  /** names the reply, so a fresh mount resumes from what was shown */
  revealKey?: string;
}) {
  const [enabled] = useState(() => !reducedMotion());
  const [initial] = useState(() =>
    initialReveal(
      enabled
        ? Math.min(text.length, (revealKey && shownBefore.get(revealKey)) || 0)
        : text.length,
      text.length,
    ),
  );
  const reveal = useRef<RevealState>(initial);
  const [{ visible, targetLen }, setFrame] = useState(() => ({
    visible: enabled ? revealedLength(text, initial.shown, initial.shown) : text.length,
    targetLen: text.length,
  }));
  const drawn = useRef(visible);
  const target = useRef(text);
  target.current = text;
  const running = enabled && visible < text.length;
  /* the text is now shorter than what was drawn (a delivery replaced it): the
     new text is shown, and development builds say so, whether the reveal was
     still typing or had caught up */
  const shownLength = !enabled || visible >= text.length ? text.length : visible;
  const lastShown = useRef(shownLength);
  useEffect(() => {
    if (import.meta.env.DEV && lastShown.current > text.length)
      console.warn(
        `reply text got shorter while drawn (${lastShown.current} -> ${text.length} characters)`,
      );
    lastShown.current = shownLength;
  });
  useEffect(() => {
    if (revealKey) keepShown(revealKey, visible);
  }, [revealKey, visible]);
  const report = useRef(onRevealed);
  report.current = onRevealed;
  useEffect(
    () => report.current?.(running ? null : text.length),
    [running, text.length],
  );

  useEffect(() => {
    if (!running) return;
    let frame = 0;
    let last = performance.now();
    const tick = (now: number) => {
      const dt = now - last;
      last = now;
      const next = stepReveal(reveal.current, target.current.length, now, dt);
      reveal.current = next;
      const length = revealedLength(target.current, next.shown, drawn.current);
      if (length !== drawn.current) {
        drawn.current = length;
        setFrame({ visible: length, targetLen: next.targetLen });
      }
      frame = requestAnimationFrame(tick);
    };
    frame = requestAnimationFrame(tick);
    return () => cancelAnimationFrame(frame);
  }, [running]);

  const shown = !enabled || visible >= text.length ? text : text.slice(0, visible);
  const display = shown.length < text.length ? closeOpenFence(shown) : shown;
  /* A delivery after catching up must not reparse the same complete frame
     as partial before the next word is drawn. */
  const partialReply = running && visible < targetLen ? (revealKey ?? "") : undefined;
  return useMemo(
    () =>
      display ? (
        <Markdown directives={directives} partialReply={partialReply}>
          {display}
        </Markdown>
      ) : null,
    [display, directives, partialReply],
  );
}
