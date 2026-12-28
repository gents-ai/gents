import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { DesktopSessionSnapshot } from "@source-inc/gents-desktop-client";
import { MemoryNavProvider } from "@gents/shell";
import { SessionScreen } from "@/ui/screens/SessionScreen";
import { chat } from "@/hooks/chatStore";
import { node, testApp, withApp } from "./app-fixture";
import { deployment } from "./config-panel-wiring/fixtures";
import { composerText } from "./composer-field";

vi.mock("sonner", () => ({ toast: vi.fn() }));
vi.mock("@/ui/screens/Markdown", () => ({
  CopyButton: () => null,
  Markdown: ({ children }: { children: string }) => <div>{children}</div>,
}));
vi.mock("@/ui/screens/BehaviorPicker", () => ({ AgentPicker: () => null }));
beforeEach(() => {
  vi.stubGlobal(
    "IntersectionObserver",
    class {
      observe() {}
      disconnect() {}
    },
  );
});

const NODE = deployment.nodeDid;

/* the session as the node last answered it: the first message, its turn done */
const held = {
  sessionId: "session",
  nodeDid: NODE,
  agentDid: "default",
  title: "Session",
  turnState: "completed",
  timelineItems: [
    {
      kind: "userMessage",
      itemKey: "user:first",
      requestId: "first",
      inputRequestId: "first",
      ownsTurn: true,
      sequence: 1,
      content: "first message",
      selectedSkillIds: [],
      timestamp: null,
    },
  ],
  timelinePage: { hasOlder: false },
  latestRequestId: "first",
  latestRequestOutcome: null,
  goal: null,
  context: null,
  queuedTurns: [],
  pendingQueue: [],
  foldedInputs: [],
} as unknown as DesktopSessionSnapshot;

/* the session's page over `session`, with the caret in its composer */
async function open(session: DesktopSessionSnapshot, pending?: string) {
  const user = userEvent.setup();
  const app = testApp({
    api: {
      fetchSessionSnapshot: vi.fn().mockResolvedValue(session),
      sessionProvenance: vi.fn().mockResolvedValue(null),
      fetchOperationsSnapshot: vi.fn().mockResolvedValue(null),
    },
    deployments: [node({})],
    session,
    selection: { nodeDid: NODE, sessionId: "session" },
  });
  if (pending)
    chat.showPendingTurn(app.stores.chat, {
      sessionId: "session",
      requestId: "second",
      content: pending,
      selectedSkillIds: [],
      lifecycleState: "pending",
      foldedIntoRequestId: null,
      origin: null,
      createdAt: null,
    });
  render(
    <MemoryNavProvider initial={{ name: "session", sessionId: "session" }}>
      <SessionScreen />
    </MemoryNavProvider>,
    { wrapper: withApp(app) },
  );
  const composer = within(screen.getByTestId("composer")).getByRole("textbox");
  return { user, composer };
}
const history = () => screen.queryByTestId("composer-history");

describe("↑ in an empty composer", () => {
  const first = held.timelineItems[0]!;
  const session = {
    ...held,
    timelineItems: [
      first,
      {
        ...first,
        itemKey: "user:second",
        requestId: "second",
        inputRequestId: "second",
        sequence: 2,
        content: "please /host-diagnostics now",
        selectedSkillIds: ["host-diagnostics"],
      },
    ],
    latestRequestId: "second",
  } as DesktopSessionSnapshot;
  const chips = (composer: HTMLElement) =>
    [...composer.querySelectorAll('[data-slot="command-chip"]')].map(
      (chip) => chip.textContent,
    );

  it("steps back to the oldest message, and ↓ past the newest to an empty composer", async () => {
    const { user, composer } = await open(session);
    await user.click(composer);
    await user.keyboard("{ArrowUp}");
    expect(history()).toHaveTextContent("History 2/2");
    expect(composerText(composer)).toBe("please /host-diagnostics now");
    expect(chips(composer)).toEqual(["/host-diagnostics"]);
    await user.keyboard("{ArrowUp}");
    expect(history()).toHaveTextContent("History 1/2");
    expect(composerText(composer)).toBe("first message");
    expect(chips(composer)).toEqual([]);
    /* the oldest stays put */
    await user.keyboard("{ArrowUp}");
    expect(history()).toHaveTextContent("History 1/2");
    await user.keyboard("{ArrowDown}");
    expect(history()).toHaveTextContent("History 2/2");
    expect(chips(composer)).toEqual(["/host-diagnostics"]);
    await user.keyboard("{ArrowDown}");
    expect(history()).toBeNull();
    expect(composerText(composer)).toBe("");
  });

  it("puts history away on Escape and leaves the composer empty", async () => {
    const { user, composer } = await open(session);
    await user.click(composer);
    await user.keyboard("{ArrowUp}{ArrowUp}");
    expect(composerText(composer)).toBe("first message");
    await user.keyboard("{Escape}");
    expect(history()).toBeNull();
    expect(composerText(composer)).toBe("");
  });
});

describe("↑ right after a send", () => {
  /* the transcript draws a message the moment it is sent; the session's read
     brings it later, and over a slow link ↑ can come first */
  it("brings back the message just sent, before the session's read holds it", async () => {
    const { user, composer } = await open(held, "second message");
    await waitFor(() =>
      expect(screen.getByTestId("transcript-panel")).toHaveTextContent(
        "second message",
      ),
    );

    await user.click(composer);
    await user.keyboard("{ArrowUp}");

    expect(history()).toHaveTextContent("History 2/2");
    expect(composerText(composer)).toBe("second message");
    await user.keyboard("{ArrowUp}");
    expect(history()).toHaveTextContent("History 1/2");
    expect(composerText(composer)).toBe("first message");
  });
});
