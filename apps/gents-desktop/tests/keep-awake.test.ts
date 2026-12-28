import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { SessionSummary } from "@source-inc/gents-desktop-client";

import { keepAwakeWhileWorking, LET_GO_AFTER_MS } from "../src/hooks/keepAwake";
import { preferences, resetPreferences } from "../src/ui/preferences";
import { node, publish, testApp } from "./app-fixture";

const OWN = node().nodeDid;
const session = (nodeDid: string, turnState: string) =>
  ({ sessionId: "s", nodeDid, turnState }) as unknown as SessionSummary;

let stop = () => {};
beforeEach(() => {
  vi.useFakeTimers();
  resetPreferences();
});
afterEach(() => {
  stop();
  vi.useRealTimers();
});

function start() {
  const app = testApp({ snapshot: { bootstrap: { initNodeDid: OWN }, client: null } });
  const tell = vi.fn(async () => {});
  stop = keepAwakeWhileWorking(app.stores, { speaks: () => true, tell });
  const work = (nodeDid: string, turnState: string, runtimeConnection = "connected") =>
    publish(app, [
      node({ nodeDid, runtimeConnection, sessions: [session(nodeDid, turnState)] }),
    ]);
  return { tell, work };
}

it("holds this computer awake only while its own agents work", () => {
  const { tell, work } = start();
  expect(tell.mock.calls).toEqual([[false]]);
  work(OWN, "running");
  expect(tell).toHaveBeenLastCalledWith(true);
  work(OWN, "running");
  expect(tell).toHaveBeenCalledTimes(2);

  work(OWN, "completed");
  vi.advanceTimersByTime(LET_GO_AFTER_MS);
  expect(tell).toHaveBeenLastCalledWith(false);
  work("did:key:other", "running");
  expect(tell).toHaveBeenCalledTimes(3);
});

it("stays awake between one turn and the next", () => {
  const { tell, work } = start();
  work(OWN, "running");
  work(OWN, "completed");
  vi.advanceTimersByTime(LET_GO_AFTER_MS - 1);
  work(OWN, "running");
  vi.advanceTimersByTime(LET_GO_AFTER_MS);
  expect(tell.mock.calls).toEqual([[false], [true]]);
  work(OWN, "completed");
  vi.advanceTimersByTime(LET_GO_AFTER_MS - 1);
  work(OWN, "failed");
  vi.advanceTimersByTime(1);
  expect(tell).toHaveBeenLastCalledWith(false);
});

it("lets go when its own node stops in the middle of a turn", () => {
  const { tell, work } = start();
  work(OWN, "running");
  expect(tell).toHaveBeenLastCalledWith(true);
  work(OWN, "running", "disconnected");
  vi.advanceTimersByTime(LET_GO_AFTER_MS);
  expect(tell).toHaveBeenLastCalledWith(false);
  work(OWN, "running");
  expect(tell).toHaveBeenLastCalledWith(true);
});

it("lets go at once when turned off, or when the view stops", () => {
  const { tell, work } = start();
  work(OWN, "running");
  preferences.setKeepAwake(false);
  expect(tell).toHaveBeenLastCalledWith(false);
  preferences.setKeepAwake(true);
  stop();
  expect(tell).toHaveBeenLastCalledWith(false);
});
