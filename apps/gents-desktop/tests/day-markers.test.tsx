import { screen, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import type { DesktopSessionSnapshot } from "@source-inc/gents-desktop-client";

vi.mock("@/ui/screens/Markdown", () => ({
  CopyButton: () => null,
  Markdown: ({ children }: { children: string }) => <div>{children}</div>,
}));

import { TranscriptPanel } from "@/ui/screens/Transcript";
import { dayLabel, dayOf, dayOpenings } from "@/ui/screens/TranscriptMarker";
import { NO_PARENT } from "@/ui/screens/parentWork";
import { NO_WORKERS } from "@/ui/screens/workers";
import userEvent from "@testing-library/user-event";
import { renderIn, testApp } from "./app-fixture";
import { assistantMessage, sessionSnapshot, userMessage } from "./timeline-fixture";

const at = (daysAgo: number, hour: number) => {
  const date = new Date();
  date.setDate(date.getDate() - daysAgo);
  date.setHours(hour, 15, 0, 0);
  return date.toISOString();
};

const draw = (timelineItems: DesktopSessionSnapshot["timelineItems"]) =>
  renderIn(
    testApp(),
    <TranscriptPanel
      inFlight={false}
      scroller={null}
      session={sessionSnapshot({ timelineItems })}
      workers={NO_WORKERS}
      parentWork={NO_PARENT}
      workerActions={{ interrupt: () => {} }}
    />,
  );

/* made this morning, before today's first message */
const compaction: DesktopSessionSnapshot["timelineItems"][number] = {
  kind: "sessionCompaction",
  itemKey: "compaction",
  sequence: 3,
  messagesCompacted: 128,
  originalTokens: 182_400,
  compactedTokens: 11_900,
  timestamp: at(0, 8),
  summary: [
    "# Continuation checkpoint",
    "## Goal",
    "Fix the flaky parser test.",
    "## Progress",
    "### Done",
    "- Found the race: `parse_header` reads the buffer too early.",
    "## Next actions",
    "1. Add a regression test for an empty header.",
    "## Files read",
    "- src/old.rs",
  ].join("\n\n"),
  filesRead: ["src/parser.rs", "tests/parser.rs"],
  filesModified: ["src/parser.rs"],
};

describe("day labels", () => {
  const now = new Date(2026, 9, 27, 15, 0);
  const day = (y: number, m: number, d: number) => new Date(y, m, d).getTime();

  it("names today and yesterday, then the weekday and date", () => {
    expect(dayLabel(day(2026, 9, 27), now)).toBe("Today");
    expect(dayLabel(day(2026, 9, 26), now)).toBe("Yesterday");
    const earlier = dayLabel(day(2026, 9, 20), now);
    expect(earlier).toMatch(/Tuesday/);
    expect(earlier).toMatch(/20/);
    expect(earlier).not.toMatch(/2026/);
  });

  it("adds the year to a day from another year", () => {
    expect(dayLabel(day(2025, 11, 31), now)).toMatch(/2025/);
  });

  it("reads a timestamp's local day, and nothing from a missing or bad one", () => {
    expect(dayOf("2026-10-27T15:00:00")).toBe(day(2026, 9, 27));
    expect(dayOf(null)).toBeNull();
    expect(dayOf("not a time")).toBeNull();
  });

  it("opens a day at its first dated row and skips rows without a time", () => {
    const rows = [
      { key: "a", at: null },
      { key: "b", at: "2026-10-26T09:00:00" },
      { key: "c", at: "2026-10-26T18:00:00" },
      { key: "d", at: null },
      { key: "e", at: "2026-10-27T08:00:00" },
    ];
    const opens = dayOpenings(
      rows,
      (row) => row.key,
      (row) => row.at,
      day(2026, 9, 28),
    );
    expect([...opens.keys()]).toEqual(["b", "e"]);
  });

  it("opens no day above a first row from today, but marks today after an earlier day", () => {
    const opens = (...at: string[]) => [
      ...dayOpenings(
        at.map((time, n) => ({ key: String(n), at: time })),
        (row) => row.key,
        (row) => row.at,
        day(2026, 9, 27),
      ).keys(),
    ];
    expect(opens("2026-10-27T08:00:00", "2026-10-27T09:00:00")).toEqual([]);
    expect(opens("2026-10-26T18:00:00", "2026-10-27T08:00:00")).toEqual(["0", "1"]);
  });
});

describe("day markers in the transcript", () => {
  it("draws one above the first message of each day, whatever a compaction between is dated", () => {
    const earlier = at(4, 10);
    draw([
      userMessage({ itemKey: "u0", sequence: 0, content: "start", timestamp: earlier }),
      userMessage({
        itemKey: "u1",
        sequence: 1,
        content: "first",
        timestamp: at(1, 16),
      }),
      assistantMessage({
        itemKey: "a2",
        sequence: 2,
        content: "reply",
        timestamp: at(1, 16),
      }),
      compaction,
      userMessage({ itemKey: "u4", sequence: 4, content: "next", timestamp: at(0, 9) }),
    ]);
    const markers = screen.getAllByTestId("day-marker");
    expect(markers.map((marker) => marker.textContent)).toEqual([
      dayLabel(dayOf(earlier)!),
      "Yesterday",
      "Today",
    ]);
    expect(
      within(markers[2].closest("[data-timeline-key]")!).getByText("next"),
    ).toBeInTheDocument();
  });
});

describe("a compaction in the transcript", () => {
  it("shows what it saved, and opens what the agent kept", async () => {
    const user = userEvent.setup();
    draw([compaction]);
    const marker = screen.getByTestId("session-compaction-event");
    expect(marker).toHaveTextContent("182k → 11.9k tokens (−93%)");
    /* the runtime counts what the model was sent, so no count is shown */
    expect(marker).not.toHaveTextContent("128");
    const toggle = within(marker).getByRole("button", { name: /Compacted/ });
    expect(toggle).toHaveAttribute("aria-expanded", "false");
    expect(screen.queryByTestId("compaction-summary")).toBeNull();

    /* the whole middle of the marker opens it, not only its label */
    await user.click(within(marker).getByText(/182k → 11.9k tokens/));
    expect(toggle).toHaveAttribute("aria-expanded", "true");
    const summary = within(screen.getByRole("region", { name: "Compaction summary" }));
    const texts = (role: string) =>
      summary.getAllByRole(role).map((e) => e.textContent);
    /* the goal and next actions first, the rest behind one button */
    expect(texts("term")).toEqual(["Goal", "Next"]);
    expect(summary.getByText("Fix the flaky parser test.")).toBeVisible();
    expect(texts("listitem")).toEqual(["Add a regression test for an empty header."]);
    expect(summary.queryByText(/Continuation checkpoint/)).toBeNull();

    await user.click(summary.getByRole("button", { name: "Show 3 more" }));
    expect(texts("term")).toEqual(["Goal", "Done", "Next", "Read", "Changed"]);
    expect(summary.getByText("parse_header").tagName).toBe("CODE");
    /* the entry's file lists stand in for the ones written into the summary */
    const files = (name: string) =>
      within(summary.getByRole("list", { name }))
        .getAllByRole("listitem")
        .map((file) => file.textContent);
    expect(files("Files read")).toEqual(["src/parser.rs", "tests/parser.rs"]);
    expect(files("Files modified")).toEqual(["src/parser.rs"]);
    await user.click(summary.getByRole("button", { name: "Show less" }));
    expect(texts("term")).toEqual(["Goal", "Next"]);

    await user.click(toggle);
    expect(screen.queryByTestId("compaction-summary")).toBeNull();
  });
});

describe("when each message was sent", () => {
  it("sits in its actions: the time today, the date with it before", async () => {
    const sent = at(1, 16);
    const replied = at(0, 9);
    const { container } = draw([
      userMessage({ itemKey: "u1", sequence: 1, content: "first", timestamp: sent }),
      assistantMessage({
        itemKey: "a2",
        sequence: 2,
        content: "reply",
        timestamp: replied,
      }),
    ]);
    const times = [...container.querySelectorAll("time")];
    const sentTime = times.find((time) => time.dateTime === sent)!;
    const replyTime = times.find((time) => time.dateTime === replied)!;
    expect(sentTime.closest('[data-slot="message-actions"]')).not.toBeNull();
    expect(sentTime.textContent).toMatch(/\d/);
    expect(sentTime.textContent).not.toBe(replyTime.textContent!.trim());
    expect(replyTime.closest('[data-slot="message-actions"]')).not.toBeNull();
    await userEvent.hover(replyTime);
    expect(
      await screen.findByText(
        new Date(replied).toLocaleString(),
        {},
        { timeout: 2000 },
      ),
    ).toBeInTheDocument();
  });
});
