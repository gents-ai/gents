import { act, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ChangedFile, ChangedTurn } from "@/ui/lib/turnChanges";
import type { Route } from "@/ui/lib/router";
import { changesView, resetChangesView, type ShownChanges } from "@/ui/screens/changes";
import { ChangesSurface } from "@/ui/screens/ChangesSurface";
import { fileId, queued } from "@/lib/fileReads";
import { renderRouted, testApp } from "./app-fixture";

const SCOPE = { nodeDid: "did:node", sessionId: "s" };
vi.mock("@/ui/hooks/useSelectedSession", async (actual) => ({
  ...(await actual<typeof import("@/ui/hooks/useSelectedSession")>()),
  useSelectedSessionValue: (select: (session: typeof SCOPE) => unknown) =>
    select(SCOPE),
}));
vi.mock("@/ui/screens/TurnDiffs", () => ({
  TurnDiffs: ({ shown }: { shown: ShownChanges }) => (
    <output>
      {`${shown.turn} ${shown.path} [${shown.files
        .map(
          (f) =>
            `${f.path}:${f.edits.map((e) => e.toolCallDocId).join("+")}:${f.whole ? "whole" : "partial"}`,
        )
        .join(",")}]`}
    </output>
  ),
}));

const changedFile = (path: string, calls: string[], whole = true): ChangedFile => ({
  path,
  added: 1,
  removed: 0,
  edits: calls.map((toolCallDocId) => ({
    path,
    requestId: "r",
    toolCallDocId,
    added: 1,
    removed: 0,
  })),
  whole,
});

const turn = (n: number): ChangedTurn => ({
  turn: `t${n}`,
  label: `Message ${n}`,
  at: null,
  step: null,
  sequence: n,
  files: [changedFile(`${n}.rs`, [`c${n}`])],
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

  it("refreshes diffs live when earlier history loads for an auto-opened or chosen turn", () => {
    const partial: ChangedTurn = {
      turn: "t1",
      label: "Message not loaded",
      at: null,
      step: "s2",
      sequence: 5,
      files: [changedFile("b.rs", ["c2"], false)],
    };
    const full: ChangedTurn = {
      turn: "t1",
      label: "Fix the parser",
      at: null,
      step: "s1",
      sequence: 5,
      files: [
        changedFile("a.rs", ["c1"], true),
        changedFile("b.rs", ["c1b", "c2"], true),
      ],
    };

    load(partial);
    const autoOpened = open();
    expect(screen.getByText("Message not loaded")).toBeVisible();
    expect(screen.getByRole("status")).toHaveTextContent("t1 b.rs [b.rs:c2:partial]");

    load(full);
    expect(screen.getByText("Fix the parser")).toBeVisible();
    expect(screen.getByRole("status")).toHaveTextContent(
      "t1 a.rs [a.rs:c1:whole,b.rs:c1b+c2:whole]",
    );
    autoOpened.unmount();

    load(partial);
    act(() => changesView.showTurn(SCOPE, partial));
    open();
    expect(screen.getByRole("status")).toHaveTextContent("t1 b.rs [b.rs:c2:partial]");

    load(full);
    expect(screen.getByText("Fix the parser")).toBeVisible();
    expect(screen.getByRole("status")).toHaveTextContent(
      "t1 b.rs [a.rs:c1:whole,b.rs:c1b+c2:whole]",
    );
  });

  it("updates preferred-edit priority when auto-opening and when restoring a turn", async () => {
    const readOrder = async (items: Array<[string, string]>) => {
      const order: string[] = [];
      const fetch = async ({ toolCallDocId }: { toolCallDocId: string }) => {
        order.push(toolCallDocId);
        return null;
      };
      await Promise.all(
        items.map(([path, toolCallDocId]) =>
          queued(
            fetch as never,
            fileId(SCOPE, path),
          )({
            ...SCOPE,
            requestId: "r",
            toolCallDocId,
          }),
        ),
      );
      return order;
    };

    const t1: ChangedTurn = {
      ...turn(1),
      files: [changedFile("1a.rs", ["c1a"]), changedFile("1b.rs", ["c1b"])],
    };
    const t2: ChangedTurn = {
      ...turn(2),
      files: [changedFile("2a.rs", ["c2a"]), changedFile("2b.rs", ["c2b"])],
    };

    load(t1, t2);
    const first = open();
    expect(
      await readOrder([
        ["1a.rs", "c1a"],
        ["2b.rs", "c2b"],
        ["2a.rs", "c2a"],
      ]),
    ).toEqual(["c2a", "c2b", "c1a"]);
    first.unmount();

    act(() => changesView.showTurn(SCOPE, t1));
    const otherScope = { nodeDid: "did:node", sessionId: "other" };
    act(() => changesView.showTurn(otherScope, t2));
    open();
    expect(
      await readOrder([
        ["2a.rs", "c2a"],
        ["1b.rs", "c1b"],
        ["1a.rs", "c1a"],
      ]),
    ).toEqual(["c1a", "c1b", "c2a"]);
  });
});
