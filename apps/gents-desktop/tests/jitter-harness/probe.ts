/* The jitter harness: the in-page recorder and the stream driver.

   This is a recorder, not an app probe: it reads the DOM, wraps the scroller's
   scrollTop setter (as the spike did), listens to input events, and drives the
   bridge's own methods. No app code is changed. Everything inside `page.evaluate`
   must be self-contained (Playwright serialises the function), so the page code
   lives in one function, `installRecorder`, and the drivers take plain data. */

import type { Page } from "@playwright/test";

import type { Frame, RunEvent } from "./analyze";
import type { Send } from "./script";
import { DRAWN_CAP_MS, FIXTURE_LIVE_MARKER } from "./thresholds";

export const VIEWPORT = '[data-slot="scroll-area-viewport"][data-following]';

export type Recording = { frames: Frame[]; events: RunEvent[] };

/** Installs the recorder. Runs in the page. */
export function installRecorderInPage(config: {
  viewport: string;
  rects: boolean;
  /* the fixture's own label, not reply text (thresholds.ts FIXTURE_LIVE_MARKER) */
  marker?: string;
}) {
  type Win = Window & { __jitterProbe?: Record<string, unknown> };
  const win = window as Win;
  const scroller = document.querySelector<HTMLElement>(config.viewport);
  if (!scroller) throw new Error("recorder: no transcript scroller on the page");

  const frames: Array<Record<string, unknown>> = [];
  const events: Array<Record<string, unknown>> = [];
  const state = {
    frames,
    events,
    setup: true,
    rects: config.rects,
    sentTotal: 0,
    sent: 0,
    driver: { done: false, sent: 0 },
    mutLive: 0,
    mutOther: 0,
    lastLiveH: null as number | null,
    lastLiveLen: -1,
    observedLive: null as HTMLElement | null,
    /* the reply's draw key, latched while the live row is drawn */
    replyKey: null as string | null,
    /* the reply's own text, latched from the live row (normalised): the text the saved row must contain */
    replyText: "",
    marker: config.marker ?? "",
    lastWriteFrame: -1,
    writesThisFrame: 0,
  };
  win.__jitterProbe = state as unknown as Record<string, unknown>;
  const now = () => performance.now();
  const frameIndex = () => frames.length;

  /* rects in layout px. Under CSS zoom getBoundingClientRect is zoomed and scrollTop is not;
     every rect-derived length is divided by the scroller's effective zoom. Inline twin of
     zoom-units.ts effectiveZoom and layoutPx (this function cannot import): keep in step. */
  const zoomNow = (): number => {
    const measured = (scroller as HTMLElement & { currentCSSZoom?: number })
      .currentCSSZoom;
    if (typeof measured === "number" && Number.isFinite(measured) && measured > 0)
      return Math.round(measured * 1e6) / 1e6;
    const computed = Number.parseFloat(
      (
        getComputedStyle(document.documentElement) as CSSStyleDeclaration & {
          zoom?: string;
        }
      ).zoom ?? "",
    );
    return Number.isFinite(computed) && computed > 0 ? computed : 1;
  };
  const layoutPx = (zoomedPx: number, zoom: number) =>
    zoom === 1 ? zoomedPx : zoomedPx / zoom;

  /* the reply's own text. NON_REPLY is row content that is not reply text:
     the Reasoning block (ActivityGroup.tsx L422-500: its trigger is a button, L458; its body is data-find-part reasoning:, L470, mounted only when open), the buttons (copy, show all at L499), time stamps (Transcript.tsx L222), and the status and
     alert lines (Transcript.tsx L549-550 and the loading notice). The reply itself is Markdown with no
     wrapper element (Markdown.tsx L161-177), so the reply text is every other text node of the row. */
  const NON_REPLY =
    'button, [data-find-part^="reasoning:"], time, [role=status], [role=alert]';
  const normaliseText = (text: string) => text.replace(/\s+/g, " ").trim();
  /* the same rule as reply-identity.ts (REPLY_MATCH_MIN, replyRowMatch); keep in step */
  const REPLY_MATCH_MIN = 20;
  const ownText = (root: HTMLElement): string => {
    const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
    let out = "";
    for (let node = walker.nextNode(); node; node = walker.nextNode()) {
      const text = node as Text;
      const hit = text.parentElement?.closest(NON_REPLY);
      if (hit && root.contains(hit)) continue;
      if (state.marker && text.data.trim() === state.marker) continue;
      out += text.data;
    }
    return out;
  };

  /* scrollTop: every write, with its caller (the first owner function named in
     the stack, else the browser). Names survive Vite's transform. */
  const real = Object.getOwnPropertyDescriptor(Element.prototype, "scrollTop")!;
  const read = () => real.get!.call(scroller) as number;
  /* each write's read-back one frame later (back1 is filled in tick) */
  const pendingBack: Array<{ back1?: number }> = [];
  /* the owner functions named in a stack, mapped to writer names; the
     legacy `caller` keeps its old names so the earlier owner-write filter is unchanged */
  const WRITERS: Array<[needle: string, name: string]> = [
    ["landCarried", "landCarried"],
    ["comeToRest", "comeToRest"],
    ["reconcile", "reconcile"],
    ["useKeptScroll", "useKeptScroll"],
    ["scroll.ts", "scroll.ts"],
    ["transcriptList", "owner-write"],
  ];
  /* one record per write, whichever call made it: the caller and writer come from
     the stack at the call site; the read-back is taken after the write */
  const attribute = (stack: string) => ({
    caller:
      ["landCarried", "comeToRest", "reconcile"].find((name) => stack.includes(name)) ??
      "browser",
    writer: WRITERS.find(([needle]) => stack.includes(needle))?.[1] ?? "unattributed",
  });
  const record = (kind: string, from: number, to: number, stack: string) => {
    const { caller, writer } = attribute(stack);
    const event = {
      type: "write" as const,
      kind,
      i: frameIndex(),
      t: now(),
      from,
      to,
      caller,
      writer,
      back: read(),
      back1: undefined as number | undefined,
      stack: stack
        .split("\n")
        .slice(1, 7)
        .map((line) => line.trim())
        .join(" | "),
    };
    events.push(event);
    pendingBack.push(event);
    state.writesThisFrame += 1;
  };
  Object.defineProperty(scroller, "scrollTop", {
    configurable: true,
    get: read,
    set: (value: number) => {
      const stack = new Error().stack ?? "";
      const from = read();
      const to = Number(value);
      real.set!.call(scroller, to);
      record("setter", from, to, stack);
    },
  });

  /* the three scroll methods, wrapped on the scroller (scrollTo, scrollBy)
     and on Element.prototype (scrollIntoView, which is called on rows and on the
     scroller alike). A call that names no vertical target is not a write. Smooth
     scrolls settle after the call, so their read-back is the value at call time. */
  type ScrollMethods = Record<
    "scrollTo" | "scrollBy" | "scrollIntoView",
    (...args: unknown[]) => unknown
  >;
  const targetTop = (kind: "scrollTo" | "scrollBy", args: unknown[], from: number) => {
    const first = args[0];
    const top =
      typeof first === "object" && first !== null
        ? (first as { top?: unknown }).top
        : args[1];
    if (typeof top !== "number") return null;
    return kind === "scrollBy" ? from + top : top;
  };
  const own = scroller as unknown as ScrollMethods;
  for (const kind of ["scrollTo", "scrollBy"] as const) {
    const original = own[kind];
    if (typeof original !== "function") continue;
    own[kind] = (...args: unknown[]) => {
      const stack = new Error().stack ?? "";
      const from = read();
      const to = targetTop(kind, args, from);
      const result = original.apply(scroller, args);
      if (to !== null) record(kind, from, to, stack);
      return result;
    };
  }
  /* the holder: the nearest prototype that owns scrollIntoView (Element.prototype in
     browsers; HTMLElement.prototype where a polyfill defines it) */
  let holder: object | null = scroller;
  while (holder && !Object.prototype.hasOwnProperty.call(holder, "scrollIntoView")) {
    holder = Object.getPrototypeOf(holder);
  }
  const proto = (holder ?? {}) as ScrollMethods;
  const intoView = proto.scrollIntoView;
  if (holder && typeof intoView === "function") {
    proto.scrollIntoView = function (this: Element, ...args: unknown[]) {
      if (this !== scroller && !scroller.contains(this))
        return intoView.apply(this, args);
      const stack = new Error().stack ?? "";
      const from = read();
      const result = intoView.apply(this, args);
      const to = read();
      if (to !== from) record("scrollIntoView", from, to, stack);
      return result;
    };
  }

  /* input: capture on window, so the page's own handlers cannot hide it */
  const inputTypes = [
    "wheel",
    "pointerdown",
    "pointerup",
    "pointermove",
    "mousedown",
    "mouseup",
    "mousemove",
    "click",
    "keydown",
    "keyup",
    "touchstart",
    "touchmove",
    "touchend",
    "contextmenu",
    "focus",
  ];
  for (const type of inputTypes) {
    window.addEventListener(
      type,
      (event) => {
        /* the raw event; analyze.ts isLayoutInput decides layout from the movement,
           for mousemove and pointermove alike */
        const mouse = event as MouseEvent;
        const wheel = event as WheelEvent;
        events.push({
          type: "input",
          i: frameIndex(),
          t: event.timeStamp,
          kind: type,
          trusted: event.isTrusted,
          setup: state.setup,
          movementX: mouse.movementX,
          movementY: mouse.movementY,
          ...(type === "wheel" ? { deltaY: wheel.deltaY } : {}),
        });
      },
      { capture: true, passive: true },
    );
  }
  scroller.addEventListener("scroll", () => {
    events.push({ type: "scroll", i: frameIndex(), t: now(), top: read() });
  });

  /* carried margin: MutationObserver on the content block's style attribute */
  const content = () =>
    scroller.querySelector<HTMLElement>("[data-transcript-content]");
  const hiddenObserver = new MutationObserver(() => {
    const el = content();
    events.push({
      type: "hidden",
      i: frameIndex(),
      t: now(),
      value: parseFloat(el?.style.marginTop || "0") || 0,
    });
  });
  let observedContent: HTMLElement | null = null;
  const attachHidden = () => {
    const el = content();
    if (el === observedContent) return;
    hiddenObserver.disconnect();
    observedContent = el;
    if (el)
      hiddenObserver.observe(el, { attributes: true, attributeFilter: ["style"] });
  };
  attachHidden();

  /* render counts: DOM mutations inside the live row and outside it */
  new MutationObserver((records) => {
    for (const record of records) {
      const target =
        record.target instanceof Element ? record.target : record.target.parentElement;
      if (target?.closest('[data-testid="live-assistant"]')) state.mutLive += 1;
      else state.mutOther += 1;
    }
  }).observe(scroller, {
    subtree: true,
    childList: true,
    characterData: true,
    attributes: true,
  });

  /* live row resize, after layout and before paint */
  const resizer = new ResizeObserver((entries) => {
    for (const entry of entries) {
      events.push({
        type: "resize",
        i: frameIndex(),
        t: now(),
        h: layoutPx(entry.target.getBoundingClientRect().height, zoomNow()),
      });
    }
  });

  /* long tasks, if WebKit exposes them (unverified; the long-frame rule stands in) */
  try {
    new PerformanceObserver((list) => {
      for (const entry of list.getEntries()) {
        events.push({ type: "longtask", t: entry.startTime, duration: entry.duration });
      }
    }).observe({ type: "longtask", buffered: false });
  } catch {
    /* not exposed: nothing recorded */
  }

  /* per-frame sample: the sampler reads at the start of a frame (3.1) */
  let last = now();
  const tick = (t: number) => {
    const scrollerRect = scroller.getBoundingClientRect();
    /* this frame's zoom; every rect-derived length below is in layout px */
    const zoom = zoomNow();
    attachHidden();
    const live = scroller.querySelector<HTMLElement>('[data-testid="live-assistant"]');
    /* the reply's row key, from the live row's virtual row (data-row-key,
       set by transcriptList.ts attributes, keyed by Transcript.tsx entryKey = drawKey). drawKey gives
       the saved row the same key after the swap (stream-reveal.ts drawKey L228-235, drawKeys L184-188) */
    const liveRow = live?.closest<HTMLElement>("[data-row-key]");
    if (liveRow?.dataset.rowKey) state.replyKey = liveRow.dataset.rowKey;
    if (live) {
      const own = normaliseText(ownText(live));
      if (own.length > 0) state.replyText = own;
    }
    if (live !== state.observedLive) {
      if (state.observedLive) resizer.unobserve(state.observedLive);
      if (live) resizer.observe(live);
      state.observedLive = live;
    }
    const drawn = Array.from(scroller.querySelectorAll<HTMLElement>("[data-row-key]"));
    const rows: Array<[string, number, number, number]> = [];
    const heads = new Map<string, number>();
    let heldKey: string | null = null;
    let heldY: number | null = null;
    if (state.rects) {
      for (const row of drawn) {
        const rect = row.getBoundingClientRect();
        const key = row.dataset.rowKey ?? "";
        /* the computed translateY (m42), not snapped; 0 when no transform */
        const ty = new DOMMatrix(getComputedStyle(row).transform).m42;
        const top = layoutPx(rect.top - scrollerRect.top, zoom);
        const height = layoutPx(rect.height, zoom);
        rows.push([key, top, height, ty]);
        const head = (row.textContent ?? "").replace(/\s+/g, " ").trim().slice(0, 80);
        if (head) heads.set(head, (heads.get(head) ?? 0) + 1);
        /* the reading line, 72 layout px below the scroller's top */
        if (heldKey === null && top + height > 72 && top <= 72) {
          heldKey = key;
          heldY = top - 72;
        }
      }
    }
    /* the Thinking trigger on the reply row, whatever its type. null when
       no reply row has been latched, that row is not drawn, or rects are off */
    /* the reply row. The latched row is used while it is drawn (live, or the
       saved row that inherited its key: variants c and d). When it is gone, the reply is the one other
       drawn row whose own text contains the latched text (variant b: the saved row has its own key,
       large-reply). One match: switch to it and keep measuring. None or several: no reply row (null). */
    let replyThinking: boolean | null = null;
    /* the reply row's height, from the same row, so a shrink of the saved or stand-in row is counted */
    let replyH: number | null = null;
    if (state.rects && state.replyKey !== null) {
      const latched = state.replyKey;
      let replyRow = drawn.find((row) => row.dataset.rowKey === latched);
      const want = normaliseText(state.replyText);
      if (!replyRow && want.length >= REPLY_MATCH_MIN) {
        const hits = drawn.filter(
          (row) =>
            row.dataset.rowKey !== latched &&
            normaliseText(ownText(row)).includes(want),
        );
        if (hits.length === 1) {
          replyRow = hits[0];
          state.replyKey = hits[0].dataset.rowKey ?? latched;
        }
      }
      if (replyRow) {
        replyThinking = /Thinking\s*·\s*\d+\s+words?/.test(replyRow.textContent ?? "");
        replyH = layoutPx(replyRow.getBoundingClientRect().height, zoom);
      }
    }
    let liveH: number | null = null;
    let liveTop: number | null = null;
    let liveInView = false;
    let liveLen: number | null = null;
    let liveOwnLen: number | null = null;
    let liveSnippet: string | undefined;
    if (live) {
      liveLen = (live.textContent ?? "").length;
      liveOwnLen = ownText(live).length;
      if (state.rects) {
        const rect = live.getBoundingClientRect();
        liveH = layoutPx(rect.height, zoom);
        liveTop = layoutPx(rect.top - scrollerRect.top, zoom);
        liveInView = rect.bottom > scrollerRect.top && rect.top < scrollerRect.bottom;
        /* the END of the row, whenever its text length changes: a reveal or a
           retraction happens at the end, so the head (the old 160 characters)
           cannot name what shrank */
        const text = live.textContent ?? "";
        if (text.length !== state.lastLiveLen) {
          liveSnippet = text.slice(-80);
          state.lastLiveLen = text.length;
        }
        state.lastLiveH = liveH;
      }
    } else {
      state.lastLiveH = null;
    }
    let dupHeads = 0;
    heads.forEach((count) => {
      if (count > 1) dupHeads += count - 1;
    });
    const frame: Record<string, unknown> = {
      type: "frame",
      i: frameIndex(),
      t,
      dt: t - last,
      liveH,
      liveTop,
      liveInView,
      liveLen,
      /* the matrix's name for the same measurement, the live row's
         textContent length; kept as its own key so existing `liveLen` readers are untouched */
      liveChars: liveOwnLen,
      replyKey: state.replyKey,
      /* the Thinking trigger on the reply row (see replyThinking above) */
      replyThinking,
      replyH,
      ...(liveSnippet !== undefined ? { liveSnippet } : {}),
      targetLen: state.sentTotal,
      top: read(),
      height: scroller.scrollHeight,
      clientHeight: scroller.clientHeight,
      clientWidth: scroller.clientWidth,
      /* the zoom the rect lengths of this frame were divided by (1: no CSS zoom) */
      cssZoom: zoom,
      following: scroller.getAttribute("data-following") === "true",
      landing:
        scroller.hasAttribute("data-landing") ||
        !!document.querySelector("[data-landing]"),
      hidden: parseFloat(content()?.style.marginTop || "0") || 0,
      rows,
      rowCount: drawn.length,
      /* the follow target and the late-commit gap */
      maxTop: scroller.scrollHeight - scroller.clientHeight,
      footGap:
        liveTop !== null && liveH !== null
          ? scroller.clientHeight - (liveTop + liveH)
          : null,
      dupHeads,
      heldKey,
      heldY,
      mutLive: state.mutLive,
      mutOther: state.mutOther,
      streamed: state.driver.sent,
    };
    for (const e of pendingBack.splice(0)) e.back1 = read();
    frames.push(frame);
    state.mutLive = 0;
    state.mutOther = 0;
    state.writesThisFrame = 0;
    last = t;
    requestAnimationFrame(tick);
  };
  requestAnimationFrame(tick);

  /* the driver: one `streamText` per send, with the seeded waits, and any
     action (reasoning, a tool group) at its send index */
  win.__jitterProbe = Object.assign(state, {
    drive(sends: Send[], actions: Record<string, string>, drawCapMs: number) {
      const harness = (
        window as unknown as {
          __GENTS_MOBILE_PERFORMANCE__?: {
            streamText(text: string): void;
            streamReasoning(text: string): void;
            liveTool(state: "running" | "done", placement: "end" | "beforeLive"): void;
          };
        }
      ).__GENTS_MOBILE_PERFORMANCE__;
      if (!harness) throw new Error("driver: no mobile-performance harness");
      state.driver = { done: false, sent: 0 };
      /* a cut is held only once it is DRAWN, not just delivered: poll the live row's text, hold `waitMs` after it shows, or give
         up after `drawCapMs` and record the timeout as a mark */
      const waitDrawn = (send: Send) => {
        const started = now();
        const needle = send.drawnWhen ?? "";
        const poll = () => {
          const live = scroller.querySelector('[data-testid="live-assistant"]');
          const shown = (live?.textContent ?? "").includes(needle);
          if (shown) {
            events.push({
              type: "mark",
              i: frameIndex(),
              t: now(),
              name: `drawn:${send.cut}`,
            });
            setTimeout(step, send.waitMs);
            return;
          }
          if (now() - started > drawCapMs) {
            events.push({
              type: "mark",
              i: frameIndex(),
              t: now(),
              name: `drawn-timeout:${send.cut}`,
            });
            setTimeout(step, send.waitMs);
            return;
          }
          requestAnimationFrame(poll);
        };
        requestAnimationFrame(poll);
      };
      let index = 0;
      const step = () => {
        if (index >= sends.length) {
          state.driver.done = true;
          return;
        }
        const action = actions[String(index)];
        if (action) {
          /* every action is marked; the named ones also drive the bridge */
          events.push({ type: "mark", i: frameIndex(), t: now(), name: action });
          if (action === "reasoning")
            harness.streamReasoning("Weighing the options before writing the answer. ");
          if (action === "tool-running") harness.liveTool("running", "beforeLive");
          if (action === "tool-done") harness.liveTool("done", "beforeLive");
        }
        const send = sends[index];
        harness.streamText(send.text);
        state.sentTotal += send.text.length;
        state.sent += 1;
        events.push({
          type: "store",
          i: frameIndex(),
          t: now(),
          sent: send.text,
          total: state.sentTotal,
          tokenKind: send.kind,
        });
        state.driver.sent = index + 1;
        index += 1;
        if (send.drawnWhen) waitDrawn(send);
        else setTimeout(step, send.waitMs);
      };
      step();
    },
    mark(name: string) {
      events.push({ type: "mark", i: frameIndex(), t: now(), name });
    },
    setSetup(flag: boolean) {
      state.setup = flag;
    },
  }) as unknown as Record<string, unknown>;
}

/** Installs the recorder on the open session. */
export async function installRecorder(page: Page, rects = true) {
  await page.evaluate(installRecorderInPage, {
    viewport: VIEWPORT,
    rects,
    marker: FIXTURE_LIVE_MARKER,
  });
}

export async function markEvent(page: Page, name: string) {
  await page.evaluate((name) => {
    (
      window as unknown as { __jitterProbe: { mark(n: string): void } }
    ).__jitterProbe.mark(name);
  }, name);
}

export async function setSetup(page: Page, flag: boolean) {
  await page.evaluate((flag) => {
    (
      window as unknown as { __jitterProbe: { setSetup(f: boolean): void } }
    ).__jitterProbe.setSetup(flag);
  }, flag);
}

/** Starts the seeded driver. Returns at once; the driver runs on timers in the page. */
export async function startDriver(
  page: Page,
  sends: Send[],
  actions: Record<string, string>,
) {
  await page.evaluate(
    ({ sends, actions, drawCapMs }) => {
      (
        window as unknown as {
          __jitterProbe: {
            drive(s: unknown[], a: Record<string, string>, cap: number): void;
          };
        }
      ).__jitterProbe.drive(sends, actions, drawCapMs);
    },
    { sends, actions, drawCapMs: DRAWN_CAP_MS },
  );
}

export async function driverDone(page: Page): Promise<boolean> {
  return page.evaluate(
    () =>
      (window as unknown as { __jitterProbe: { driver: { done: boolean } } })
        .__jitterProbe.driver.done,
  );
}

export async function waitDriverDone(page: Page, timeoutMs: number) {
  await page.waitForFunction(
    () =>
      (window as unknown as { __jitterProbe: { driver: { done: boolean } } })
        .__jitterProbe.driver.done,
    undefined,
    { timeout: timeoutMs, polling: 50 },
  );
}

/** The recording so far. Frames and events come back as the page stored them. */
export async function readRecording(page: Page): Promise<Recording> {
  const raw = await page.evaluate(() => {
    const state = (
      window as unknown as { __jitterProbe: { frames: unknown[]; events: unknown[] } }
    ).__jitterProbe;
    return { frames: state.frames, events: state.events };
  });
  return {
    frames: raw.frames as Frame[],
    events: raw.events as RunEvent[],
  };
}

/** The app bridge's own log (the harness's `performance` option), merged by time. */
export async function bridgeEvents(page: Page): Promise<RunEvent[]> {
  const snapshot = await page.evaluate(() => {
    const controller = (
      window as unknown as {
        __GENTS_MOBILE_PERFORMANCE__?: { snapshot(): unknown };
      }
    ).__GENTS_MOBILE_PERFORMANCE__;
    return controller ? controller.snapshot() : null;
  });
  if (!snapshot) return [];
  const data = snapshot as {
    bridgeCalls: Array<{
      command: string;
      durationMs: number;
      startedAt?: number;
      outcome?: string;
      mode?: string;
      deliveredChars?: number;
    }>;
    commits: Array<{ phase: string; actualDurationMs: number; commitTimeMs: number }>;
  };
  const bridge: RunEvent[] = data.bridgeCalls.map((call) => ({
    type: "bridge" as const,
    t: call.startedAt ?? 0,
    command: call.command,
    durationMs: call.durationMs,
    outcome: call.outcome,
    mode: call.mode,
    deliveredChars: call.deliveredChars,
  }));
  const commits: RunEvent[] = data.commits.map((commit) => ({
    type: "commit" as const,
    t: commit.commitTimeMs,
    phase: commit.phase,
    actualDurationMs: commit.actualDurationMs,
  }));
  return [...bridge, ...commits];
}
