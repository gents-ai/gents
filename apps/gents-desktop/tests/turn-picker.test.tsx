import { act, fireEvent, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";
import { messagePlaces } from "@/app/messagePlaces";
import type { ChangedTurn } from "@/lib/turnChanges";
import type { Route } from "@/lib/router";
import { changesView, resetChangesView, useShownChanges } from "@/screens/changes";
import { TurnPicker } from "@/screens/TurnPicker";
import { renderRouted, testApp } from "./app-fixture";

const SCOPE = { nodeDid: "did:node", sessionId: "s" };
const turn = (n: number): ChangedTurn => ({
  turn: `t${n}`,
  label: `Message ${n}`,
  at: null,
  step: `edit-${n}`,
  sequence: n,
  files: [1, 2].map((f) => ({
    path: `/p/${n}-${f}.rs`,
    added: 1,
    removed: 0,
    edits: [],
    whole: true,
  })),
});

function Panel() {
  const shown = useShownChanges(SCOPE);
  if (!shown) return null;
  return (
    <>
      <TurnPicker scope={SCOPE} turn={shown.turn} />
      <output>{`${shown.turn} ${shown.path}`}</output>
    </>
  );
}

const show = (at: string, turns: ChangedTurn[], earlier = false) => {
  changesView.setLoadedTurns(SCOPE, { turns, earlier });
  changesView.show({ scope: SCOPE, turn: at, files: turn(1).files, path: "/p/1-1.rs" });
  renderRouted(testApp(), { name: "sessions" } as Route, () => <Panel />);
};
const button = (name: string | RegExp) => screen.getByRole("button", { name });

describe("moving between turns in the Changes panel", () => {
  afterEach(() => act(resetChangesView));

  it("steps from turn to turn, opening each on its first file, and stops at the ends", () => {
    show("t1", [turn(1), turn(2), turn(3)]);
    expect(button("Previous turn")).toBeDisabled();
    fireEvent.click(button("Next turn"));
    expect(screen.getByRole("status")).toHaveTextContent("t2 /p/2-1.rs");
    expect(screen.getByText("Message 2")).toBeVisible();
    /* and takes the chat to the turn's first edit */
    expect(messagePlaces.request()).toMatchObject({ ...SCOPE, itemKey: "edit-2" });
    fireEvent.click(button("Next turn"));
    expect(button("Next turn")).toBeDisabled();
    fireEvent.click(button("Previous turn"));
    expect(screen.getByRole("status")).toHaveTextContent("t2");
  });

  it("says where earlier turns are when they are not loaded", async () => {
    show("t1", [turn(1), turn(2)], true);
    expect(button("Previous turn")).toBeDisabled();
    expect(button("Previous turn")).toHaveAccessibleDescription(
      "Scroll up in the chat for earlier turns",
    );
    await userEvent.hover(button("Previous turn").parentElement!);
    expect(
      await screen.findByText("Scroll up in the chat for earlier turns"),
    ).toBeVisible();
  });

  it("steps from a turn that is no longer loaded to the oldest that is", () => {
    show("gone", [turn(2), turn(3)]);
    expect(screen.getByText("Changes from one turn")).toBeVisible();
    expect(button("Previous turn")).toBeDisabled();
    fireEvent.click(button("Next turn"));
    expect(screen.getByRole("status")).toHaveTextContent("t2");
  });

  it("only names the turn when it is the only one", () => {
    show("t1", [turn(1)]);
    expect(screen.getByText("Message 1")).toBeVisible();
    expect(screen.queryByRole("button")).toBeNull();
  });
});
