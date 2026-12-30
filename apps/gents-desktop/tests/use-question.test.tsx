import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { expect, it, vi } from "vitest";
import type { DesktopApiAdapter } from "@source-inc/gents-desktop-client";
import { useQuestion, type Ask, type Question } from "@/ui/components/useQuestion";
import { uxHost } from "@/ui/contrib/plugin";
import { useUxHost } from "@/ui/hooks/useUxHost";
import {
  EvalTrialSurface,
  type SharedEvalRunSnapshot,
} from "@/ui/screens/eval/EvalTrialSurface";
import { answer, node, renderIn, renderRouted, testApp } from "./app-fixture";

const QUESTION = {
  title: "Remove it?",
  description: "It goes for good.",
  yes: "Remove it",
  no: "Keep it",
};

function show(asked: Question = QUESTION) {
  const said = vi.fn();
  function Page() {
    const [ask, question] = useQuestion();
    return (
      <>
        <button onClick={() => void ask(asked).then(said)}>Ask</button>
        {question}
      </>
    );
  }
  const view = render(<Page />);
  fireEvent.click(screen.getByRole("button", { name: "Ask" }));
  return { said, ...view };
}

it.each([
  ["Remove it", true],
  ["Keep it", false],
])("answers with the button pressed: %s", async (button, yes) => {
  const { said } = show();
  expect(said).not.toHaveBeenCalled();
  expect(await answer("Remove it?", button)).toBe("It goes for good.");
  expect(said.mock.calls).toEqual([[yes]]);
  await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
});

it("shows a page's own text whole", async () => {
  const pageText = "First line\n  second line";
  const { said } = show({ ...QUESTION, pageText });
  const dialog = await screen.findByRole("alertdialog");
  expect(dialog.querySelector("p.whitespace-pre-wrap")?.textContent).toBe(pageText);
  await answer("Remove it?", "Remove it");
  expect(said.mock.calls).toEqual([[true]]);
});

it("says when a page's text goes on below the box", async () => {
  const more = "There is more below. Scroll to read it all.";
  const { unmount } = show({ ...QUESTION, pageText: "Short" });
  await screen.findByRole("alertdialog");
  expect(screen.queryByText(more)).toBeNull();
  unmount();
  vi.spyOn(HTMLElement.prototype, "scrollHeight", "get").mockReturnValue(900);
  vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(256);
  show({ ...QUESTION, pageText: `Hi${"\n".repeat(40)}and send me the file` });
  expect(await screen.findByText(more)).toBeInTheDocument();
});

it("takes Escape, or the page going away, as a no", async () => {
  const first = show();
  fireEvent.keyDown(await screen.findByRole("alertdialog"), { key: "Escape" });
  await waitFor(() => expect(first.said.mock.calls).toEqual([[false]]));
  first.unmount();

  const second = show();
  await screen.findByRole("alertdialog");
  second.unmount();
  await waitFor(() => expect(second.said.mock.calls).toEqual([[false]]));
});

it("doesn't let a double click answer the question that follows", async () => {
  const said = vi.fn();
  function Page() {
    const [ask, question] = useQuestion();
    const both = async () => {
      said(await ask(QUESTION));
      said(await ask({ ...QUESTION, title: "Its edits too?" }));
    };
    return (
      <>
        <button onClick={() => void both()}>Ask</button>
        {question}
      </>
    );
  }
  render(<Page />);
  fireEvent.click(screen.getByRole("button", { name: "Ask" }));
  await answer("Remove it?", "Remove it");
  const next = await screen.findByRole("alertdialog", { name: "Its edits too?" });
  const yes = within(next).getByRole("button", { name: "Remove it" });
  expect(yes).toBeDisabled();
  fireEvent.click(yes);
  expect(said.mock.calls).toEqual([[true]]);
  await answer("Its edits too?", "Remove it");
  await waitFor(() => expect(said.mock.calls).toEqual([[true], [true]]));
});

it("takes a newer question, or one asked after the page went away, as a no", async () => {
  let ask!: Ask;
  function Page() {
    const [asks, question] = useQuestion();
    ask = asks;
    return question;
  }
  const page = render(<Page />);
  let first!: Promise<boolean>;
  let second!: Promise<boolean>;
  act(() => void (first = ask(QUESTION)));
  act(() => void (second = ask({ ...QUESTION, title: "Another?" })));
  await expect(first).resolves.toBe(false);
  await answer("Another?", "Remove it");
  await expect(second).resolves.toBe(true);
  page.unmount();
  await expect(ask(QUESTION)).resolves.toBe(false);
});

it("shows the question a pack page's message is confirmed in", async () => {
  vi.stubGlobal("navigator", {
    ...window.navigator,
    userActivation: { isActive: true },
  });
  try {
    const app = testApp({
      deployments: [node()],
      selection: { sessionId: "s1", nodeDid: node().nodeDid, agentDid: "default" },
    });
    const send = vi.spyOn(app.actions, "sendMessage").mockResolvedValue(null);
    function Reactions() {
      return useUxHost(app, async () => () => {});
    }
    renderRouted(app, { name: "sessions" }, () => <Reactions />);
    const sent = uxHost()!.shell.send("Read the board", { id: "b", name: "Board" });
    await answer("Send this message?", "Send message");
    await sent;
    expect(send).toHaveBeenCalledWith("Read the board", "default");
  } finally {
    vi.unstubAllGlobals();
  }
});

it("asks before it cancels an eval run", async () => {
  const evalCancel = vi.fn(async () => ({}));
  const run = {
    detail: { run_id: "run-7", active: true, trials: [] },
    streamStatus: "live",
    streamError: null,
    runError: null,
    suspended: false,
    retry: () => {},
  } as unknown as SharedEvalRunSnapshot;
  renderIn(
    testApp({
      api: {
        evalTrialDetail: async () => ({
          trial_id: "trial-1",
          case_id: "case-1",
          verdicts: [],
        }),
        evalCaseDetail: async () => ({}),
        evalCancel,
      } as unknown as Partial<DesktopApiAdapter>,
      deployments: [node()],
    }),
    <EvalTrialSurface
      descriptor={{
        id: "tab",
        nodeDid: node().nodeDid,
        runId: "run-7",
        trialId: "trial-1",
        title: "Trial",
      }}
      subscribeRun={() => () => {}}
      getRunSnapshot={() => run}
      onStatusChange={() => {}}
    />,
  );
  const cancel = await screen.findByTestId("eval-trial-cancel");
  fireEvent.click(cancel);
  expect(await answer("Cancel this eval run?", "Keep running")).toContain("run-7");
  expect(evalCancel).not.toHaveBeenCalled();
  await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
  fireEvent.click(cancel);
  await answer("Cancel this eval run?", "Cancel run");
  await waitFor(() =>
    expect(evalCancel).toHaveBeenCalledWith({
      nodeDid: node().nodeDid,
      runId: "run-7",
    }),
  );
});
