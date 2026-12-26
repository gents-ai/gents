import { act, fireEvent, render, screen } from "@testing-library/react";
import { useRef } from "react";
import type { RenderedToolCallView } from "@source-inc/gents-desktop-client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { INTENT_MS, useFollowNewest, useScrollEdges } from "../src/ui/lib/scroll";
import {
  ActivityGroup,
  GroupStateContext,
  useGroupState,
} from "../src/ui/screens/ActivityGroup";
import { groupTranscript } from "../src/ui/screens/transcript-groups";
import { NO_WORKERS } from "../src/ui/screens/workers";
import { renderIn, testApp } from "./app-fixture";

function Box({
  rows,
  paused = false,
  edges,
}: {
  rows: number;
  paused?: boolean;
  edges?: (seen: { above: boolean; below: boolean }) => void;
}) {
  const owner = useRef<HTMLDivElement>(null);
  const seen = useScrollEdges(owner);
  useFollowNewest(owner, { rows, paused, enabled: true });
  edges?.(seen);
  return (
    <div ref={owner}>
      <div data-slot="scroll-area-viewport" data-testid="viewport">
        <div />
      </div>
      <div data-slot="scroll-area-scrollbar" data-testid="scrollbar" />
    </div>
  );
}

function sized(viewport: HTMLElement, scrollHeight = 500) {
  Object.defineProperty(viewport, "scrollHeight", {
    configurable: true,
    value: scrollHeight,
  });
  Object.defineProperty(viewport, "clientHeight", { configurable: true, value: 100 });
  return viewport;
}

function renderBox(props: Parameters<typeof Box>[0]) {
  const view = render(<Box {...props} />);
  return { view, viewport: sized(view.getByTestId("viewport")) };
}

const scrollTo = (viewport: HTMLElement, top: number) =>
  act(() => {
    viewport.scrollTop = top;
    viewport.dispatchEvent(new Event("scroll"));
  });

let now = 0;
beforeEach(() => {
  now = 0;
  vi.spyOn(performance, "now").mockImplementation(() => now);
});
afterEach(() => {
  vi.restoreAllMocks();
});

const scrollbar = (viewport: HTMLElement) =>
  viewport.parentElement!.querySelector("[data-slot=scroll-area-scrollbar]")!;

const READER_INPUTS = [
  { by: "a wheel", input: (v: HTMLElement) => fireEvent.wheel(v, { deltaY: -20 }) },
  { by: "a finger", input: (v: HTMLElement) => fireEvent.touchMove(v) },
  { by: "a key", input: (v: HTMLElement) => fireEvent.keyDown(v, { key: "PageUp" }) },
  {
    by: "a held scrollbar",
    input: (v: HTMLElement) => {
      fireEvent.pointerDown(scrollbar(v));
      now += INTENT_MS;
    },
  },
  {
    by: "a pointer held on its text",
    input: (v: HTMLElement) => {
      fireEvent.pointerDown(v.firstElementChild!);
      now += INTENT_MS;
    },
  },
  { by: "focus moving in it", input: (v: HTMLElement) => fireEvent.focusIn(v) },
];

describe("a capped box that follows its newest row", () => {
  it("follows new rows while at its foot, through a scroll the reader did not make", () => {
    const { view, viewport } = renderBox({ rows: 1 });
    view.rerender(<Box rows={2} />);
    /* the foot: the content's height less the view's */
    expect(viewport.scrollTop).toBe(400);

    scrollTo(viewport, 200);
    view.rerender(<Box rows={3} />);
    expect(viewport.scrollTop).toBe(400);
  });

  it.each(READER_INPUTS)(
    "stays where $by took the reader until they come back to the foot",
    ({ input }) => {
      const { view, viewport } = renderBox({ rows: 1 });
      input(viewport);
      scrollTo(viewport, 0);
      view.rerender(<Box rows={2} />);
      expect(viewport.scrollTop).toBe(0);

      fireEvent.pointerUp(window);
      now += INTENT_MS;
      scrollTo(viewport, 400);
      sized(viewport, 700);
      view.rerender(<Box rows={3} />);
      expect(viewport.scrollTop).toBe(400);

      input(viewport);
      scrollTo(viewport, 600);
      sized(viewport, 900);
      view.rerender(<Box rows={4} />);
      expect(viewport.scrollTop).toBe(800);
    },
  );

  it("takes the later frames of the reader's scroll as theirs, and none after it rests", () => {
    const { view, viewport } = renderBox({ rows: 1 });
    fireEvent.wheel(viewport, { deltaY: -20 });
    now += INTENT_MS - 1;
    scrollTo(viewport, 400);
    now += INTENT_MS - 1;
    scrollTo(viewport, 0);
    view.rerender(<Box rows={2} />);
    expect(viewport.scrollTop).toBe(0);

    now += INTENT_MS;
    scrollTo(viewport, 400);
    sized(viewport, 700);
    view.rerender(<Box rows={3} />);
    expect(viewport.scrollTop).toBe(400);
  });

  it("does not take the scroll its own write makes as the reader's", () => {
    const { view, viewport } = renderBox({ rows: 1 });
    view.rerender(<Box rows={2} />);
    /* the reader's wheel at the foot */
    fireEvent.wheel(viewport, { deltaY: 20 });
    let height = 500;
    for (let rows = 3; rows < 8; rows++) {
      /* a row arrives: the box is put at its foot, and the browser says so */
      now += INTENT_MS / 2;
      height += 100;
      sized(viewport, height);
      view.rerender(<Box rows={rows} />);
      expect(viewport.scrollTop).toBe(height - 100);
      act(() => void viewport.dispatchEvent(new Event("scroll")));
      /* then a scroll nobody made, sooner after that than a reader's would be */
      now += INTENT_MS / 2;
      scrollTo(viewport, 50);
    }
    sized(viewport, height + 100);
    view.rerender(<Box rows={8} />);
    expect(viewport.scrollTop).toBe(height);
  });

  it("lets go of a pointer the system took away", () => {
    const { view, viewport } = renderBox({ rows: 1 });
    fireEvent.pointerDown(scrollbar(viewport));
    fireEvent.pointerCancel(window);
    now += INTENT_MS;
    scrollTo(viewport, 0);
    view.rerender(<Box rows={2} />);
    expect(viewport.scrollTop).toBe(400);
  });

  it("leaves keys typed in a field of the box to the field", () => {
    const { view, viewport } = renderBox({ rows: 1 });
    const field = viewport.firstElementChild!.appendChild(
      document.createElement("input"),
    );
    fireEvent.keyDown(field, { key: "PageUp" });
    scrollTo(viewport, 0);
    view.rerender(<Box rows={2} />);
    expect(viewport.scrollTop).toBe(400);
  });

  it("waits while a step is open, then decides again from where the box is", () => {
    const { view, viewport } = renderBox({ rows: 1 });
    fireEvent.wheel(viewport, { deltaY: -20 });
    scrollTo(viewport, 0);
    view.rerender(<Box rows={1} paused />);
    viewport.scrollTop = 400;
    view.rerender(<Box rows={1} />);
    expect(viewport.scrollTop).toBe(400);
    view.rerender(<Box rows={2} />);
    expect(viewport.scrollTop).toBe(400);
  });
});

const step = (index: number): RenderedToolCallView =>
  ({
    itemKey: `step-${index}`,
    toolName: "command",
    statusKind: "running",
    reconstruction: { state: "ready" },
    presentation: {
      kind: "command",
      command: `make part-${index}`,
      exitCode: null,
      timedOut: false,
      failed: false,
      durationMs: null,
      cwd: "~",
      executionMode: "sandboxed",
      networkMode: "disabled",
      stdout: "",
      stderr: "",
      fallbackOutput: null,
    },
  }) as unknown as RenderedToolCallView;

/* a group of a turn that still runs, as the transcript draws it */
function Working({ steps }: { steps: number }) {
  const state = useGroupState("session-1");
  const [entry] = groupTranscript([
    {
      kind: "toolGroup",
      itemKey: "group",
      messageSequence: 1,
      tools: Array.from({ length: steps }, (_, index) => step(index)),
    },
  ] as never);
  return (
    <GroupStateContext.Provider value={state}>
      <ActivityGroup entry={entry as never} workers={NO_WORKERS} />
    </GroupStateContext.Provider>
  );
}

describe("a group's box that follows its newest step", () => {
  it("still follows after the group is folded and opened again as steps arrive", () => {
    const view = renderIn(testApp(), <Working steps={2} />);
    const header = () => screen.getByRole("button", { name: /make part/ });
    /* the header takes the whole click: it is outside the box */
    const click = () => {
      const button = header();
      fireEvent.pointerDown(button);
      fireEvent.pointerUp(button);
      fireEvent.click(button);
    };
    const viewport = view.container.querySelector<HTMLElement>(
      "[data-slot=scroll-area-viewport]",
    )!;
    let height = 500;
    let steps = 2;
    /* a step arrives, and the browser reports the scroll that put it in view */
    const arrive = () => {
      height += 100;
      steps += 1;
      sized(viewport, height);
      view.rerender(<Working steps={steps} />);
      act(() => void viewport.dispatchEvent(new Event("scroll")));
    };
    const foot = () => height - 100;

    /* a group that still works starts folded */
    click();
    expect(header().getAttribute("aria-expanded")).toBe("true");
    sized(viewport, height);
    arrive();
    expect(viewport.scrollTop).toBe(foot());

    click();
    expect(header().getAttribute("aria-expanded")).toBe("false");
    /* a scroll the layout makes as the group shuts is not the reader's,
       however soon after their click */
    now += INTENT_MS / 2;
    scrollTo(viewport, 50);
    arrive();
    expect(viewport.scrollTop).toBe(foot());
    arrive();
    expect(viewport.scrollTop).toBe(foot());

    now += 5 * INTENT_MS;
    click();
    expect(header().getAttribute("aria-expanded")).toBe("true");
    now += INTENT_MS / 2;
    scrollTo(viewport, 50);
    arrive();
    expect(viewport.scrollTop).toBe(foot());
    arrive();
    expect(viewport.scrollTop).toBe(foot());
  });
});

describe("the fades at a box's edges", () => {
  it("says which edges hide rows as the box scrolls", () => {
    let seen = { above: false, below: false };
    const { viewport } = renderBox({ rows: 1, edges: (next) => (seen = next) });
    scrollTo(viewport, 0);
    expect(seen).toEqual({ above: false, below: true });
    scrollTo(viewport, 400);
    expect(seen).toEqual({ above: true, below: false });
  });
});
