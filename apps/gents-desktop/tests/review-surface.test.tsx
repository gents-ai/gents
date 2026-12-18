import type {
  DesktopSessionSnapshot,
  ReviewedEdit,
  SessionReview,
} from "@source-inc/gents-desktop-client";
import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { resetKeptFiles } from "@/app/keptFiles";
import { ReviewSurface } from "@/screens/ReviewSurface";
import { resetSessionReviews } from "../src/hooks/sessionReview";
import { sessionDraftKey } from "../src/hooks/shellView";
import { renderIn, testApp } from "./app-fixture";

const SCOPE = { nodeDid: "did:node", sessionId: "s" };

const edit = (path: string, call: string): ReviewedEdit => ({
  toolCallDocId: call,
  sessionId: "s",
  requestId: "r",
  agentDid: "did:agent",
  editedAt: "2026-12-14T00:00:00Z",
  change: {
    root: "/p",
    path,
    before: { kind: "missing" },
    after: { kind: "file", content_hash: call },
  },
});

const REVIEW: SessionReview = {
  ...SCOPE,
  working: false,
  sessionsElsewhere: 0,
  unreadableEdits: 0,
  files: [
    { path: "/p/a.rs", edits: [edit("a.rs", "1"), edit("a.rs", "2")] },
    { path: "/p/b.rs", edits: [edit("b.rs", "3")] },
  ],
  commands: [
    {
      toolCallDocId: "c",
      sessionId: "s",
      requestId: "r",
      agentDid: "did:agent",
      ranAt: "2026-12-14T00:00:00Z",
    },
  ],
};

beforeEach(() => {
  vi.stubGlobal(
    "IntersectionObserver",
    class {
      observe() {}
      disconnect() {}
    },
  );
});

afterEach(() => {
  vi.unstubAllGlobals();
  resetKeptFiles();
  resetSessionReviews();
});

async function open(
  review: SessionReview = REVIEW,
  undoReviewedFile = vi.fn(async () => "restored" as const),
) {
  const app = testApp({
    api: {
      fetchSessionReview: async () => review,
      fetchToolFileChanges: async () => null,
      undoReviewedFile,
    },
    session: { ...SCOPE, timelineItems: [] } as unknown as DesktopSessionSnapshot,
  });
  await act(async () => void renderIn(app, <ReviewSurface scope={SCOPE} />));
  return { app, undoReviewedFile };
}

const undo = (name: string) =>
  screen.getByRole("button", { name: `Undo changes to ${name}` });

describe("reviewing what a session changed", () => {
  it("lists what is left until each file is kept", async () => {
    await open();
    expect(screen.getByText("2 files to review")).toBeVisible();
    expect(screen.getByText(/1 command also ran/)).toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: "Keep changes to a.rs" }));
    expect(screen.getByText("1 file to review")).toBeVisible();
    expect(screen.queryByRole("region", { name: "/p/a.rs" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Keep all" }));
    expect(screen.getByText("Nothing to review")).toBeVisible();
    expect(screen.queryByText(/also ran/)).toBeNull();
  });

  it("says when this desktop cannot read the agent's edits", async () => {
    await open({ ...REVIEW, files: [], commands: [], unreadableEdits: 4 });
    expect(
      screen.getByText(/made 4 edits that this desktop has no access to/),
    ).toBeVisible();
    expect(screen.queryByText("Nothing to review")).toBeNull();
  });

  it("undoes the edits shown and tells the agent in the next message", async () => {
    const { app, undoReviewedFile } = await open();
    await act(async () => void fireEvent.click(undo("a.rs")));
    expect(undoReviewedFile).toHaveBeenCalledWith({
      ...SCOPE,
      path: "/p/a.rs",
      from: "1",
      through: "2",
    });
    expect(screen.getByText("1 file to review")).toBeVisible();
    expect(
      app.drafts.getState().drafts[sessionDraftKey(SCOPE.nodeDid, SCOPE.sessionId)],
    ).toBe("I undid your changes to `/p/a.rs`");
  });

  it("leaves a file that was refused for review and says nothing to the agent", async () => {
    const { app } = await open(
      REVIEW,
      vi.fn(async () => {
        throw new Error("This file changed after the agent's last edit.");
      }),
    );
    await act(async () => void fireEvent.click(undo("a.rs")));
    expect(screen.getByText("2 files to review")).toBeVisible();
    expect(app.drafts.getState().drafts).toEqual({});
  });

  it("asks before undoing everything", async () => {
    const { undoReviewedFile } = await open();
    fireEvent.click(screen.getByRole("button", { name: "Undo all" }));
    expect(undoReviewedFile).not.toHaveBeenCalled();
    const dialog = await screen.findByRole("alertdialog");
    fireEvent.click(within(dialog).getByRole("button", { name: "Undo all" }));
    await waitFor(() => expect(undoReviewedFile).toHaveBeenCalledTimes(2));
    expect(await screen.findByText("Nothing to review")).toBeVisible();
  });

  it("offers no undo of everything for files on another computer", async () => {
    const { app } = await open();
    act(() =>
      app.stores.client.setState({
        snapshot: { bootstrap: { initNodeDid: "did:elsewhere" } },
      } as never),
    );
    expect(screen.getByRole("button", { name: "Undo all" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Keep all" })).toBeEnabled();
  });

  it("says sessions ran on another runtime when nothing here is listed", async () => {
    await open({ ...REVIEW, files: [], commands: [], sessionsElsewhere: 2 });
    expect(screen.getByText("Nothing to review")).toBeVisible();
    expect(screen.getByText(/2 sessions ran on another runtime/)).toBeVisible();
  });

  it("offers no undo while the agent works", async () => {
    await open({ ...REVIEW, working: true });
    expect(undo("a.rs")).toBeDisabled();
    expect(screen.getByRole("button", { name: "Undo all" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Keep all" })).toBeEnabled();
  });
});
