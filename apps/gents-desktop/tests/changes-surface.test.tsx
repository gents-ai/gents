import { act, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ChangedTurn } from "@/lib/turnChanges";
import type { Route } from "@/lib/router";
import { changesView, resetChangesView } from "@/screens/changes";
import { ChangesSurface } from "@/screens/ChangesSurface";
import { renderRouted, testApp } from "./app-fixture";

const SCOPE = { nodeDid: "did:node", sessionId: "s" };
vi.mock("@/hooks/useSelectedSession", async (actual) => ({
  ...(await actual<typeof import("@/hooks/useSelectedSession")>()),
  useSelectedSessionValue: (select: (session: typeof SCOPE) => unknown) =>
    select(SCOPE),
}));
vi.mock("@/screens/TurnDiffs", () => ({
  TurnDiffs: ({ shown }: { shown: { turn: string; path: string } }) => (
    <output>{`${shown.turn} ${shown.path}`}</output>
  ),
}));

const turn = (n: number): ChangedTurn => ({
  turn: `t${n}`,
  label: `Message ${n}`,
  at: null,
  step: null,
  sequence: n,
  files: [{ path: `${n}.rs`, added: 1, removed: 0, edits: [], whole: true }],
});
const load = (...turns: ChangedTurn[]) =>
  act(() => changesView.setLoadedTurns(SCOPE, { turns, earlier: false }));
const open = () =>
  renderRouted(testApp(), { name: "sessions" } as Route, () => (
    <ChangesSurface placement="dock" sessionId="s" />
  ));

describe("opening the Changes panel", () => {
  afterEach(() => act(resetChangesView));

  it("shows the latest turn, and stays on it while later ones finish", () => {
    load(turn(1), turn(2));
    const { unmount } = open();
    expect(screen.getByRole("status")).toHaveTextContent("t2 2.rs");
    load(turn(1), turn(2), turn(3));
    expect(screen.getByRole("status")).toHaveTextContent("t2 2.rs");
    expect(screen.getByRole("button", { name: "Next turn" })).toBeEnabled();

    unmount();
    open();
    expect(screen.getByRole("status")).toHaveTextContent("t3 3.rs");
  });

  it("shows the first turn to change files once there is one", () => {
    load();
    open();
    expect(screen.getByText("No changes yet")).toBeVisible();
    load(turn(1));
    expect(screen.getByRole("status")).toHaveTextContent("t1 1.rs");
  });

  it("comes back to the turn that was chosen, after the chat was left", () => {
    load(turn(1), turn(2));
    changesView.showTurn(SCOPE, turn(1));
    const { unmount } = open();
    expect(screen.getByRole("status")).toHaveTextContent("t1 1.rs");

    unmount();
    changesView.dropLoadedTurns(SCOPE);
    load(turn(1), turn(2), turn(3));
    open();
    expect(screen.getByRole("status")).toHaveTextContent("t1 1.rs");
  });
});
