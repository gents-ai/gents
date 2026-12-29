import type { ReviewedEdit, SessionReview } from "@source-inc/gents-desktop-client";
import { describe, expect, it } from "vitest";
import { pendingCommands, pendingFiles, withUndoNote } from "@/ui/lib/sessionReview";

const edit = (toolCallDocId: string, sessionId = "s"): ReviewedEdit => ({
  toolCallDocId,
  sessionId,
  requestId: `request-${toolCallDocId}`,
  agentDid: `did:agent:${sessionId}`,
  editedAt: "2026-12-14T00:00:00Z",
  change: {
    root: "/p",
    path: "a.rs",
    before: { kind: "missing" },
    after: { kind: "file", content_hash: toolCallDocId },
  },
});

const review = (files: Record<string, ReviewedEdit[]>): SessionReview => ({
  nodeDid: "did:node",
  sessionId: "s",
  working: false,
  sessionsElsewhere: 0,
  unreadableEdits: 0,
  files: Object.entries(files).map(([path, edits]) => ({ path, edits })),
  commands: ["c1", "c2"].map((toolCallDocId) => ({
    toolCallDocId,
    sessionId: "s",
    requestId: "r",
    agentDid: "did:agent:s",
    ranAt: "2026-12-14T00:00:00Z",
  })),
});

describe("files still to review", () => {
  const changed = review({
    "/p/a.rs": [edit("1"), edit("2")],
    "/p/b.rs": [edit("3")],
  });
  const left = (marks: Record<string, string>) =>
    pendingFiles(changed, (path) => marks[path] ?? null).map(
      ({ file, from, through }) => [file.path, from, through],
    );

  it("lists every file until it is kept", () => {
    expect(left({})).toEqual([
      ["/p/a.rs", "1", "2"],
      ["/p/b.rs", "3", "3"],
    ]);
    expect(left({ "/p/a.rs": "2" })).toEqual([["/p/b.rs", "3", "3"]]);
  });

  it("brings a kept file back with only its later edits", () => {
    expect(left({ "/p/a.rs": "1", "/p/b.rs": "3" })).toEqual([["/p/a.rs", "2", "2"]]);
  });

  it("reviews everything again when a mark names no recorded edit", () => {
    expect(left({ "/p/a.rs": "gone" })[0]).toEqual(["/p/a.rs", "1", "2"]);
  });

  it("reads an edit from the session that made it and names its agent", () => {
    const [pending] = pendingFiles(
      review({ "/p/a.rs": [edit("1"), edit("2", "child")] }),
      () => null,
    );
    expect(pending!.file.edits.map((e) => e.sessionId)).toEqual(["s", "child"]);
    expect(pending!.file.helpers).toEqual(["did:agent:child"]);
  });

  it("mentions only commands run since everything was kept", () => {
    expect(pendingCommands(changed, "c1").map((c) => c.toolCallDocId)).toEqual(["c2"]);
  });
});

describe("the note that tells the agent about an undo", () => {
  it("goes before what was being written", () => {
    expect(withUndoNote("", ["/p/a.rs"])).toBe("I undid your changes to `/p/a.rs`");
    expect(withUndoNote("try again", ["/p/a.rs"])).toBe(
      "I undid your changes to `/p/a.rs`\n\ntry again",
    );
  });

  it("gathers further undos in one line", () => {
    const once = withUndoNote("try again", ["/p/a.rs"]);
    expect(withUndoNote(once, ["/p/b.rs", "/p/a.rs"])).toBe(
      "I undid your changes to `/p/a.rs`, `/p/b.rs`\n\ntry again",
    );
    expect(withUndoNote(once, [])).toBe(once);
  });
});
