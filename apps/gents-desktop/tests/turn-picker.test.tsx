import { useState } from "react";
import { act, fireEvent, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";
import type { RenderedToolCallView } from "@source-inc/gents-desktop-client";
import { messagePlaces } from "@/ui/app/messagePlaces";
import type { ChangedTurn } from "@/ui/lib/turnChanges";
import type { Route } from "@/ui/lib/router";
import {
  changesView,
  resetChangesView,
  useLoadedTurns,
  useShownChanges,
} from "@/ui/screens/changes";
import { TranscriptPanel } from "@/ui/screens/Transcript";
import { TurnPicker } from "@/ui/screens/TurnPicker";
import { NO_PARENT } from "@/ui/screens/parentWork";
import { NO_WORKERS } from "@/ui/screens/workers";
import { renderRouted, testApp } from "./app-fixture";
import {
  assistantMessage,
  liveAssistant,
  sessionSnapshot,
  userMessage,
} from "./timeline-fixture";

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
      <TurnPicker scope={SCOPE} turn={shown.turn} sequence={shown.sequence} />
      <output>{`${shown.turn} ${shown.path}`}</output>
    </>
  );
}

const show = (
  at: string,
  turns: ChangedTurn[],
  {
    earlier = false,
    newer = false,
    sequence,
  }: { earlier?: boolean; newer?: boolean; sequence?: number | null } = {},
) => {
  changesView.setLoadedTurns(SCOPE, { turns, earlier, newer });
  changesView.show({
    scope: SCOPE,
    turn: at,
    files: turn(1).files,
    path: "/p/1-1.rs",
    sequence,
  });
  renderRouted(testApp(), { name: "sessions" } as Route, () => <Panel />);
};
const button = (name: string | RegExp) => screen.getByRole("button", { name });

describe("moving between turns in the Changes panel", () => {
  afterEach(() => {
    const pending = messagePlaces.request();
    if (pending) messagePlaces.landed(pending.id, false);
    act(resetChangesView);
  });

  it("steps from turn to turn, opening each on its first file, and stops at the ends", () => {
    show("t1", [turn(1), turn(2), turn(3)]);
    expect(button("Previous turn")).toBeDisabled();
    fireEvent.click(button("Next turn"));
    expect(screen.getByRole("status")).toHaveTextContent("t2 /p/2-1.rs");
    expect(screen.getByText("Message 2")).toBeVisible();
    /* and takes the chat to the turn's first edit, opening its collapsed group */
    expect(messagePlaces.request()).toMatchObject({
      ...SCOPE,
      itemKey: "edit-2",
      open: true,
    });
    fireEvent.click(button("Next turn"));
    expect(button("Next turn")).toBeDisabled();
    fireEvent.click(button("Previous turn"));
    expect(screen.getByRole("status")).toHaveTextContent("t2");
  });

  it("says where earlier turns are when they are not loaded", async () => {
    show("t1", [turn(1), turn(2)], { earlier: true });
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

  it("keeps Next and Previous oriented on disconnected history windows", () => {
    show("t9", [turn(2), turn(3)], { earlier: true, newer: true, sequence: 9 });
    expect(button("Next turn")).toBeDisabled();
    expect(button("Next turn")).toHaveAccessibleDescription(
      "Scroll down in the chat for later turns",
    );
    expect(button("Previous turn")).toBeEnabled();
    fireEvent.click(button("Previous turn"));
    expect(screen.getByRole("status")).toHaveTextContent("t3 /p/3-1.rs");
  });

  it("disables stepping for an unloaded selection without a sequence on a disconnected window", () => {
    show("gone", [turn(2), turn(3)], { newer: true, sequence: null });
    expect(button("Previous turn")).toBeDisabled();
    expect(button("Next turn")).toBeDisabled();
  });

  it("only names the turn when it is the only one", () => {
    show("t1", [turn(1)]);
    expect(screen.getByText("Message 1")).toBeVisible();
    expect(screen.queryByRole("button")).toBeNull();
  });

  it("matches TurnChanges and TurnPicker when a saved reply inherits a streaming drawKey", () => {
    const fileEdit = (id: string, path: string): RenderedToolCallView =>
      ({
        itemKey: `tool-${id}`,
        toolName: "edit",
        statusKind: "success",
        requestId: `req-${id}`,
        toolCallDocId: `call-${id}`,
        presentation: {
          kind: "fileEdit",
          operation: "edit",
          path,
          applied: true,
          created: false,
          replacementsApplied: 1,
          diff: [{ kind: "added", text: "+line" }],
          fallbackOutput: null,
        },
        reconstruction: { state: "ready" },
      }) as unknown as RenderedToolCallView;

    const firstTurn = [
      userMessage({ itemKey: "u1", sequence: 1, content: "First change" }),
      {
        kind: "toolGroup" as const,
        itemKey: "g2",
        messageSequence: 2,
        tools: [fileEdit("1", "src/one.rs")],
      },
      assistantMessage({ itemKey: "a3", sequence: 3, content: "First done." }),
    ];
    const streaming = sessionSnapshot({
      sessionId: SCOPE.sessionId,
      nodeDid: SCOPE.nodeDid,
      turnState: "running",
      timelineItems: [
        ...firstTurn,
        userMessage({ itemKey: "u4", sequence: 4, content: "Second change" }),
        {
          kind: "toolGroup",
          itemKey: "g5",
          messageSequence: 5,
          tools: [fileEdit("2", "src/two.rs")],
        },
        liveAssistant({ itemKey: "live-2", content: "Second done." }),
      ],
    });
    const settled = sessionSnapshot({
      sessionId: SCOPE.sessionId,
      nodeDid: SCOPE.nodeDid,
      turnState: "idle",
      timelineItems: [
        ...firstTurn,
        userMessage({ itemKey: "u4", sequence: 4, content: "Second change" }),
        {
          kind: "toolGroup",
          itemKey: "g5",
          messageSequence: 5,
          tools: [fileEdit("2", "src/two.rs")],
        },
        assistantMessage({ itemKey: "a6", sequence: 6, content: "Second done." }),
      ],
    });

    const app = testApp();
    let finish!: () => void;
    function Harness() {
      const [done, setDone] = useState(false);
      finish = () => setDone(true);
      return (
        <>
          <TranscriptPanel
            inFlight={!done}
            scroller={null}
            session={done ? settled : streaming}
            workers={NO_WORKERS}
            parentWork={NO_PARENT}
            workerActions={{ interrupt: () => {} }}
          />
          <div data-testid="picker">
            <Panel />
          </div>
        </>
      );
    }

    const view = renderRouted(app, { name: "sessions" } as Route, () => <Harness />);
    act(() => finish());

    expect(
      view.container.querySelector('[data-timeline-key="reply-1"]'),
    ).not.toBeNull();
    const row = screen.getByRole("button", { name: /two\.rs/ });
    fireEvent.click(row);

    const picker = within(screen.getByTestId("picker"));
    expect(picker.getByText("Second change")).toBeVisible();
    expect(picker.queryByText("Changes from one turn")).toBeNull();
    expect(row).toHaveAttribute("aria-current", "true");
    expect(picker.getByRole("button", { name: "Previous turn" })).toBeEnabled();
    fireEvent.click(picker.getByRole("button", { name: "Previous turn" }));
    expect(picker.getByText("First change")).toBeVisible();
  });

  it("never lets a readOnly transcript overwrite or drop shared loaded turns", () => {
    const fileEdit: RenderedToolCallView = {
      itemKey: "tool-1",
      toolName: "edit",
      statusKind: "success",
      requestId: "req-1",
      toolCallDocId: "call-1",
      presentation: {
        kind: "fileEdit",
        operation: "edit",
        path: "src/app.rs",
        applied: true,
        created: false,
        replacementsApplied: 1,
        diff: [{ kind: "added", text: "+line" }],
        fallbackOutput: null,
      },
      reconstruction: { state: "ready" },
    } as unknown as RenderedToolCallView;

    function LoadedCount() {
      const loaded = useLoadedTurns(SCOPE);
      return (
        <output data-testid="loaded-turns">
          {loaded ? loaded.turns.map((t) => t.turn).join(",") : "dropped"}
        </output>
      );
    }

    changesView.setLoadedTurns(SCOPE, { turns: [turn(1), turn(2)], earlier: false });
    const app = testApp();
    const readOnlySession = sessionSnapshot({
      sessionId: SCOPE.sessionId,
      nodeDid: SCOPE.nodeDid,
      turnState: "idle",
      timelineItems: [
        userMessage({ itemKey: "u1", sequence: 1, content: "Trial turn" }),
        {
          kind: "toolGroup",
          itemKey: "g2",
          messageSequence: 2,
          tools: [fileEdit],
        },
        assistantMessage({ itemKey: "trial-reply", sequence: 3, content: "Done." }),
      ],
    });

    let hide!: () => void;
    function Harness() {
      const [shown, setShown] = useState(true);
      hide = () => setShown(false);
      return (
        <>
          {shown && (
            <TranscriptPanel
              readOnly
              inFlight={false}
              scroller={null}
              session={readOnlySession}
              workers={NO_WORKERS}
              parentWork={NO_PARENT}
              workerActions={{ interrupt: () => {} }}
            />
          )}
          <LoadedCount />
        </>
      );
    }

    renderRouted(app, { name: "sessions" } as Route, () => <Harness />);
    expect(screen.getByTestId("loaded-turns")).toHaveTextContent("t1,t2");

    act(() => hide());
    expect(screen.getByTestId("loaded-turns")).toHaveTextContent("t1,t2");
  });
});
