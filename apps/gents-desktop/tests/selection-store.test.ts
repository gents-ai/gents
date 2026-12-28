import { describe, expect, it } from "vitest";

import { createSelectionStore, selection } from "../src/hooks/selectionStore";

describe("the selection store", () => {
  it("advances the intent on navigation, so an older async result is dropped", () => {
    const store = createSelectionStore({ nodeDid: "node-a" });
    const captured = selection.captureIntent(store);
    selection.settleAgent(store, "engineer");
    expect(selection.acceptsIntent(store, captured)).toBe(true);
    selection.selectSession(store, "session-1");
    expect(selection.acceptsIntent(store, captured)).toBe(false);
  });

  it("selecting the same node again keeps its session", () => {
    const store = createSelectionStore({ nodeDid: "node-a", sessionId: "session-1" });
    expect(selection.selectNode(store, "node-a")).toBe(false);
    expect(store.getState().sessionId).toBe("session-1");
    expect(selection.selectNode(store, "node-b")).toBe(true);
    expect(store.getState()).toMatchObject({ sessionId: null, agentDid: null });
  });
});
