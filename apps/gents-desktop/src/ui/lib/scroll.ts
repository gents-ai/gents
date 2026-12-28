import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type RefObject,
} from "react";

export function scrollViewport(owner: HTMLElement | null) {
  return owner?.querySelector<HTMLElement>("[data-slot=scroll-area-viewport]") ?? null;
}

export const distanceFromFoot = (scroller: HTMLElement) =>
  scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight;

const EDGE_PX = 4;

/* a scroll this soon after the reader's input is the reader's */
export const INTENT_MS = 300;

const UP_KEYS = new Set(["ArrowUp", "PageUp", "Home"]);
const DOWN_KEYS = new Set(["ArrowDown", "PageDown", " "]);
/* keys typed into a field edit it, and keys in a dialog, menu or list move
   within it; they never scroll what is behind */
const editing = (target: EventTarget | null) =>
  target instanceof HTMLElement &&
  (target.isContentEditable ||
    target.closest(
      'input, textarea, select, [role="dialog"], [role="alertdialog"], [role="menu"], [role="listbox"]',
    ) !== null);

export function scrollKeyOf(event: KeyboardEvent): "up" | "down" | "end" | null {
  if (
    event.defaultPrevented ||
    event.metaKey ||
    event.ctrlKey ||
    event.altKey ||
    editing(event.target)
  )
    return null;
  /* Shift+Space pages up */
  if (UP_KEYS.has(event.key) || (event.key === " " && event.shiftKey)) return "up";
  if (event.key === "End") return "end";
  return DOWN_KEYS.has(event.key) ? "down" : null;
}

export const inScrollbar = (event: Event) => {
  const target = event.target as Element | null;
  if (target?.closest("[data-slot=scroll-area-scrollbar]") != null) return true;
  if (
    event instanceof PointerEvent &&
    event.button === 0 &&
    target instanceof HTMLElement &&
    target.dataset.slot === "scroll-area-viewport" &&
    target.offsetWidth > target.clientWidth
  ) {
    const rect = target.getBoundingClientRect();
    if (
      event.clientX < rect.left ||
      event.clientX > rect.right ||
      event.clientY < rect.top ||
      event.clientY > rect.bottom
    )
      return false;
    return (
      event.clientX >= rect.left + target.clientLeft + target.clientWidth ||
      event.clientX < rect.left + target.clientLeft
    );
  }
  return false;
};

export function useScrollEdges(owner: RefObject<HTMLElement | null>) {
  const [edges, setEdges] = useState({ above: false, below: false });
  useEffect(() => {
    const viewport = scrollViewport(owner.current);
    if (!viewport) return;
    const measure = () => {
      const above = viewport.scrollTop > EDGE_PX;
      const below = distanceFromFoot(viewport) > EDGE_PX;
      setEdges((e) => (e.above === above && e.below === below ? e : { above, below }));
    };
    viewport.addEventListener("scroll", measure, { passive: true });
    const sizes = new ResizeObserver(measure);
    sizes.observe(viewport);
    if (viewport.firstElementChild) sizes.observe(viewport.firstElementChild);
    measure();
    return () => {
      viewport.removeEventListener("scroll", measure);
      sizes.disconnect();
    };
  }, [owner]);
  return edges;
}

export function useFollowNewest(
  owner: RefObject<HTMLElement | null>,
  { rows, paused, enabled }: { rows: number; paused: boolean; enabled: boolean },
) {
  const stick = useRef(true);
  /* where the hook last put the box, until the scroll that write makes is seen */
  const wrote = useRef<number | null>(null);
  useEffect(() => {
    const box = owner.current;
    const viewport = scrollViewport(box);
    if (!box || !viewport) return;
    let inputAt = -Infinity;
    let held = false;
    const input = () => {
      inputAt = performance.now();
    };
    const onKey = (event: KeyboardEvent) => {
      if (scrollKeyOf(event)) input();
    };
    /* a pointer held in the box scrolls it for as long as it is down: on the
       scrollbar, or dragging a selection past an edge */
    const onPointerDown = () => {
      held = true;
    };
    const onPointerEnd = () => {
      if (!held) return;
      held = false;
      input();
    };
    /* a scroll the browser makes, as what is below shrinks or the layout
       shifts, neither drops nor regains the follow. A wheel or fling moves
       the view for frames after the reader's last input, so each of their
       scrolls counts as input for the next; the scroll the hook's own write
       makes does not */
    const onScroll = () => {
      const mine = wrote.current === viewport.scrollTop;
      wrote.current = null;
      if (mine) return;
      if (!held && performance.now() - inputAt >= INTENT_MS) return;
      input();
      stick.current = distanceFromFoot(viewport) < EDGE_PX;
    };
    viewport.addEventListener("scroll", onScroll, { passive: true });
    viewport.addEventListener("wheel", input, { passive: true });
    viewport.addEventListener("touchstart", input, { passive: true });
    viewport.addEventListener("touchmove", input, { passive: true });
    box.addEventListener("keydown", onKey);
    /* focus moved to a step, by Tab or a screen reader's cursor, brings it
       into view */
    box.addEventListener("focusin", input);
    box.addEventListener("pointerdown", onPointerDown, true);
    window.addEventListener("pointerup", onPointerEnd, true);
    window.addEventListener("pointercancel", onPointerEnd, true);
    return () => {
      viewport.removeEventListener("scroll", onScroll);
      viewport.removeEventListener("wheel", input);
      viewport.removeEventListener("touchstart", input);
      viewport.removeEventListener("touchmove", input);
      box.removeEventListener("keydown", onKey);
      box.removeEventListener("focusin", input);
      box.removeEventListener("pointerdown", onPointerDown, true);
      window.removeEventListener("pointerup", onPointerEnd, true);
      window.removeEventListener("pointercancel", onPointerEnd, true);
    };
  }, [owner]);
  const wasPaused = useRef(paused);
  useLayoutEffect(() => {
    const viewport = scrollViewport(owner.current);
    const resuming = wasPaused.current && !paused;
    wasPaused.current = paused;
    if (!viewport || !enabled || paused) return;
    if (resuming) {
      stick.current = distanceFromFoot(viewport) < EDGE_PX;
      return;
    }
    if (!stick.current) return;
    const was = viewport.scrollTop;
    viewport.scrollTop = viewport.scrollHeight - viewport.clientHeight;
    /* a write that moves the box is followed by its scroll event */
    if (viewport.scrollTop !== was) wrote.current = viewport.scrollTop;
  }, [owner, rows, paused, enabled]);
}

export function useScroller(): [
  HTMLElement | null,
  (owner: HTMLDivElement | null) => void,
] {
  const [scroller, setScroller] = useState<HTMLElement | null>(null);
  const owner = useCallback((element: HTMLDivElement | null) => {
    setScroller(scrollViewport(element));
  }, []);
  return [scroller, owner];
}

/* a row asks the transcript to keep it where it is: the reader opened or
   closed something in it. `lower` rests it that much further down: what
   the reader pressed is drawn that far below the row's top, stuck to the
   view, and returns to the top once the row is shorter */
export function holdRow(el: Element | null, lower = 0) {
  el?.dispatchEvent(
    new CustomEvent("transcript:hold", { bubbles: true, detail: lower }),
  );
}
