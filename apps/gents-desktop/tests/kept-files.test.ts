import type { ReviewedEdit, SessionReview } from "@source-inc/gents-desktop-client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { pendingUnder } from "../src/hooks/sessionReview";

type KeptModule = typeof import("../src/ui/app/keptFiles");

const SCOPE = { nodeDid: "did:node", sessionId: "s" };
const at = (minute: number) =>
  new Date(Date.UTC(2026, 11, 14, 0, minute)).toISOString();

const edit = (toolCallDocId: string, minute: number): ReviewedEdit => ({
  toolCallDocId,
  sessionId: "s",
  requestId: "r",
  agentDid: "did:agent",
  editedAt: at(minute),
  change: {
    root: "/p",
    path: "a.rs",
    before: { kind: "missing" },
    after: { kind: "file", content_hash: toolCallDocId },
  },
});

const review: SessionReview = {
  ...SCOPE,
  working: false,
  sessionsElsewhere: 0,
  unreadableEdits: 0,
  files: [{ path: "/p/a.rs", edits: [edit("e1", 1), edit("e2", 2), edit("e3", 3)] }],
  commands: [],
};

/* one window's copy of the marks: a fresh module over the shared localStorage */
async function windowOf() {
  vi.resetModules();
  const kept: KeptModule = await import("../src/ui/app/keptFiles");
  return kept;
}

const left = (w: KeptModule) =>
  pendingUnder(review, w.keptFiles.current()).map(({ from, through }) => [
    from,
    through,
  ]);

describe("what a person kept", () => {
  const resets: (() => void)[] = [];
  beforeEach(() => localStorage.clear());
  afterEach(() => {
    for (const reset of resets.splice(0)) reset();
    localStorage.clear();
  });

  async function window() {
    const w = await windowOf();
    resets.push(w.resetKeptFiles);
    return w;
  }

  it("is seen by another window before it undoes anything", async () => {
    const a = await window();
    const b = await window();
    expect(left(b)).toEqual([["e1", "e3"]]);
    a.keptFiles.keep(SCOPE, [{ path: "/p/a.rs", through: "e2", at: at(2) }]);
    expect(left(b)).toEqual([["e3", "e3"]]);
  });

  it("is not taken back by a window behind on it", async () => {
    const a = await window();
    const b = await window();
    a.keptFiles.keep(SCOPE, [{ path: "/p/a.rs", through: "e2", at: at(2) }]);
    b.keptFiles.keep(SCOPE, [{ path: "/p/a.rs", through: "e1", at: at(1) }]);
    expect(left(a)).toEqual([["e3", "e3"]]);
    expect(left(b)).toEqual([["e3", "e3"]]);
  });

  it("is not taken back by an earlier edit in the same millisecond", async () => {
    const a = await window();
    const b = await window();
    a.keptFiles.keep(SCOPE, [
      { path: "/p/a.rs", through: "e2", at: "2026-12-14T00:00:00.123900000Z" },
    ]);
    b.keptFiles.keep(SCOPE, [
      { path: "/p/a.rs", through: "e1", at: "2026-12-14T00:00:00.123100000Z" },
    ]);
    expect(left(a)).toEqual([["e3", "e3"]]);
  });

  it("is listed but not undone once its mark is dropped for newer ones", async () => {
    const w = await window();
    w.keptFiles.keep(SCOPE, [{ path: "/p/a.rs", through: "e2", at: at(2) }]);
    w.keptFiles.keep(
      SCOPE,
      Array.from({ length: w.MARKS_KEPT }, (_, i) => ({
        path: `/p/other-${i}.rs`,
        through: `o${i}`,
        at: at(10),
      })),
    );
    expect(w.keptFiles.markOf(w.keptFiles.current(), SCOPE, "/p/a.rs")).toBeNull();
    const pending = pendingUnder(review, w.keptFiles.current());
    expect(
      pending.map(({ from, through, undoable }) => [from, through, undoable]),
    ).toEqual([["e1", "e3", false]]);
    const later = { ...review, files: [{ path: "/p/b.rs", edits: [edit("n1", 20)] }] };
    expect(pendingUnder(later, w.keptFiles.current())[0]?.undoable).toBe(true);
  });
});
