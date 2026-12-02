import { describe, expect, it } from "vitest";

import type {
  DesktopApiAdapter,
  DesktopSessionSnapshot,
} from "@source-inc/gents-desktop-client";

import { CHAT_SEND_DEADLINE_MS } from "../src/hooks/chatDelivery";
import { chat } from "../src/hooks/chatStore";
import { createDesktopApp } from "../src/hooks/desktopApp";
import { writeSession } from "../src/hooks/sessionStore";
import { projectShell, projectionInputsOf } from "../src/hooks/shellProjection";

const NODE = "did:key:node";

/* a read of session `a` whose newest request is `latest` */
const read = (latest: string, turnState: string) =>
  ({
    sessionId: "a",
    nodeDid: NODE,
    agentDid: null,
    turnState,
    latestRequestId: latest,
    pendingTurn: null,
    queuedTurns: [],
    foldedInputs: [],
    timelineItems: [],
  }) as unknown as DesktopSessionSnapshot;

function sentIn(at = Date.now()) {
  const app = createDesktopApp({ api: {} as DesktopApiAdapter });
  const { stores } = app;
  stores.selection.setState({ nodeDid: NODE, sessionId: "a" });
  /* the read the app holds was taken before the new turn reached the node */
  writeSession(stores.session, read("earlier", "completed"));
  chat.awaitObservation(
    stores.chat,
    { nodeDid: NODE, sessionId: "a", requestId: "sent" },
    at,
  );
  return stores;
}

const shell = (stores: ReturnType<typeof sentIn>) =>
  projectShell(projectionInputsOf(stores));

describe("a sent turn across a switch to another session", () => {
  it("waits for the sent turn again on returning, so its reply streams at once", () => {
    const stores = sentIn();
    stores.selection.setState({ sessionId: "b" });
    expect(shell(stores).trackedRequestId).toBeNull();

    /* back to the session: the held read still predates the turn */
    stores.selection.setState({ sessionId: "a" });
    expect(stores.chat.getState().localWorkflow).toEqual({
      kind: "awaitingObservation",
      nodeDid: NODE,
      sessionId: "a",
      requestId: "sent",
    });
    expect(shell(stores).trackedRequestId).toBe("sent");
    expect(shell(stores).shellProjection.activeRequestId).toBe("sent");
  });

  it("never waits again for a turn a read has shown", () => {
    const stores = sentIn();
    writeSession(stores.session, read("sent", "completed"));
    stores.selection.setState({ sessionId: "b" });
    stores.selection.setState({ sessionId: "a" });
    expect(stores.chat.getState().localWorkflow).toEqual({ kind: "ready" });
    expect(stores.chat.getState().sentTurnRecall).toEqual([]);
  });

  it("forgets a turn past the send deadline, whose own failure speaks for it", () => {
    const sentAt = Date.now() - CHAT_SEND_DEADLINE_MS - 1;
    const stores = sentIn(sentAt);
    stores.selection.setState({ sessionId: "b" });
    stores.selection.setState({ sessionId: "a" });
    expect(stores.chat.getState().localWorkflow).toEqual({ kind: "ready" });
  });

  it("waits only in the sent turn's own session", () => {
    const stores = sentIn();
    stores.selection.setState({ sessionId: "b" });
    expect(stores.chat.getState().localWorkflow).toEqual({ kind: "ready" });
    stores.selection.setState({ sessionId: "c" });
    expect(stores.chat.getState().localWorkflow).toEqual({ kind: "ready" });
  });
});
