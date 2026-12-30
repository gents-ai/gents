import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
  within,
} from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { MemoryNavProvider } from "@gents/shell";
import type { AccessModeState } from "@source-inc/gents-desktop-client";

vi.mock("@/lib/nativeShell", async (original) => ({
  ...(await original<typeof import("@/lib/nativeShell")>()),
  canPickDirectory: () => true,
}));

import { ACCESS_RETRY_AFTER_MS } from "@/ui/hooks/useAccessMode";
import { AccessModeChip } from "@/ui/screens/session/AccessModeChip";
import { href } from "@/ui/lib/router";
import { SessionScreen } from "@/ui/screens/SessionScreen";
import { node, renderIn, testApp, withApp } from "./app-fixture";
import { deployment } from "./config-panel-wiring/fixtures";
import {
  type AccessModeSeed,
  createAccessModeHarness,
} from "./ui-harness/accessModeHarness";

beforeEach(() => {});

/* every call the chip makes of the node, so a test waits on the answers
   themselves and not on a clock */
const calls: Promise<unknown>[] = [];

afterEach(() => {
  cleanup();
  calls.length = 0;
  vi.useRealTimers();
});

function tracked<T extends object>(api: T): T {
  const watched: Record<string, unknown> = {};
  for (const [name, call] of Object.entries(api)) {
    watched[name] =
      typeof call !== "function"
        ? call
        : (...given: unknown[]) => {
            const answer: unknown = call(...given);
            if (answer instanceof Promise) calls.push(answer.catch(() => undefined));
            return answer;
          };
  }
  return watched as T;
}

/** lets every call that is out answer, with what those answers set off, and
    React draw the result */
const settled = () =>
  act(async () => {
    for (let seen = -1; seen !== calls.length;) {
      seen = calls.length;
      await Promise.all(calls);
      await new Promise((resolve) => setTimeout(resolve));
    }
  });

/** the same under a held clock, moved on by `ms` */
const after = (ms: number) =>
  act(async () => {
    await vi.advanceTimersByTimeAsync(ms);
  });

const NODE = deployment.nodeDid;
const FOLDER = "/work/notes";
const SCOPE = { nodeDid: NODE, agentDid: "default", workspacePath: FOLDER };

/** a node this desktop hosts, keeping modes as the runtime does */
function hosted(seed?: AccessModeSeed) {
  const store = createAccessModeHarness({ seed, hosted: () => true });
  return {
    readAccessMode: vi.fn(store.readAccessMode),
    saveAccessMode: vi.fn(store.saveAccessMode),
    forgetRememberedCommands: vi.fn(store.forgetRememberedCommands),
  };
}

function show(
  api: object,
  {
    folder = FOLDER,
    sessionId = null,
  }: { folder?: string | null; sessionId?: string | null } = {},
) {
  return renderIn(
    testApp({ api: tracked(api) }),
    <AccessModeChip
      nodeDid={NODE}
      agentDid="default"
      folder={folder}
      sessionId={sessionId}
    />,
  );
}

const CHAT = "chat-1";
const CHAT_SCOPE = { ...SCOPE, sessionId: CHAT };
/** what a write for the chat carries besides its mode */
const read = (revision: string, inherited: boolean) => ({
  scope: CHAT_SCOPE,
  expectedRevision: revision,
  expectedWorkspacePath: FOLDER,
  expectedInherited: inherited,
});

const button = (name: string) => screen.getByRole("button", { name });
const chip = () => screen.getByRole("button", { name: /^Permissions/ });
const popover = () => screen.getByRole("dialog", { name: "Permissions" });
/** the first read lands, the chip is pressed, and the read each opening
    makes lands too */
const openPopover = async () => {
  await settled();
  fireEvent.click(chip());
  await settled();
  return popover();
};
/* the popover is described by the one line it shows under the segments */
const LINE = {
  ask: "Ask Asks before commands and file changes.",
  auto: "Auto Runs routine actions; reviews the rest.",
  full: "Full access Runs without asking, within agent limits.",
  notSet: "Not set Runs without asking.",
  confirm: "Runs commands and edits without asking. Use Full access Cancel",
};
const SEGMENTS = ["Ask", "Auto", "Full access"];
const segments = () =>
  SEGMENTS.map((name) => [
    name,
    button(name).getAttribute("aria-pressed"),
    (button(name) as HTMLButtonElement).disabled,
  ]);
const confirmation = () => screen.queryByRole("button", { name: "Use Full access" });

/** a started chat that has already chosen `mode` for itself */
async function chatWith(mode: "ask" | "autoReview" | "fullAccess", remembered = 0) {
  const api = hosted({ mode: "ask", remembered });
  await api.saveAccessMode({ ...read("1", true), mode });
  api.readAccessMode.mockClear();
  api.saveAccessMode.mockClear();
  return api;
}

describe("the composer's access chip", () => {
  it("names the chat's mode, or just Permissions when none is set", async () => {
    const api = hosted();
    const { unmount } = show(api, { sessionId: CHAT });
    await settled();
    expect(chip()).toHaveTextContent(/^Permissions$/);
    expect(chip()).toHaveAccessibleName("Permissions: Not set");
    expect(chip()).not.toHaveAttribute("aria-disabled");
    expect(chip()).toHaveAccessibleDescription(FOLDER);
    expect(api.readAccessMode).toHaveBeenCalledWith(CHAT_SCOPE);
    unmount();

    show(await chatWith("autoReview"), { sessionId: CHAT });
    await settled();
    expect(chip()).toHaveTextContent(/^Auto$/);
    expect(chip()).toHaveAccessibleName("Permissions: Auto");
  });

  it("holds the segments, the chosen mode's line and the settings link, and nothing else to press", async () => {
    show(await chatWith("ask"), { sessionId: CHAT });
    const opened = await openPopover();
    expect(opened).toHaveAccessibleDescription(LINE.ask);
    for (const id of opened.getAttribute("aria-describedby")!.split(" "))
      expect(document.getElementById(id)).not.toBeNull();
    expect(
      within(opened).getByRole("group", { name: "Permission mode" }),
    ).toBeVisible();
    expect(segments()).toEqual([
      ["Ask", "true", false],
      ["Auto", "false", false],
      ["Full access", "false", false],
    ]);
    expect(
      within(opened)
        .getAllByRole("button")
        .map((each) => each.getAttribute("aria-label")),
    ).toEqual(SEGMENTS);
    expect(within(opened).queryByRole("alert")).toBeNull();
    expect(
      within(opened).getByRole("link", { name: "Runtime settings" }),
    ).toHaveAttribute("href", href({ name: "agent", nodeDid: NODE, section: "agent" }));
  });

  it("puts one description at a time within reach", async () => {
    show(await chatWith("ask"), { sessionId: CHAT });
    await openPopover();
    expect(popover()).toHaveAccessibleDescription(LINE.ask);
    expect(confirmation()).toBeNull();
    fireEvent.mouseEnter(button("Auto"));
    expect(popover()).toHaveAccessibleDescription(LINE.auto);
    expect(confirmation()).toBeNull();
    fireEvent.mouseLeave(button("Auto"));
    fireEvent.click(button("Full access"));
    expect(popover()).toHaveAccessibleDescription(LINE.confirm);
    expect(confirmation()).toBeEnabled();
  });

  it("describes a segment under the pointer or focus without choosing it", async () => {
    const api = await chatWith("ask");
    show(api, { sessionId: CHAT });
    await openPopover();
    fireEvent.mouseEnter(button("Full access"));
    expect(popover()).toHaveAccessibleDescription(LINE.full);
    expect(button("Ask")).toHaveAttribute("aria-pressed", "true");
    expect(button("Full access")).toHaveAttribute("aria-pressed", "false");
    fireEvent.mouseLeave(button("Full access"));
    expect(popover()).toHaveAccessibleDescription(LINE.ask);

    act(() => button("Auto").focus());
    expect(popover()).toHaveAccessibleDescription(LINE.auto);
    act(() => button("Auto").blur());
    expect(popover()).toHaveAccessibleDescription(LINE.ask);
    expect(api.saveAccessMode).not.toHaveBeenCalled();
    expect(chip()).toHaveTextContent(/^Ask$/);
  });

  it("selects no segment while no mode is set, and goes back to that line", async () => {
    show(hosted(), { sessionId: CHAT });
    await openPopover();
    expect(popover()).toHaveAccessibleDescription(LINE.notSet);
    expect(segments().map(([, pressed]) => pressed)).toEqual([
      "false",
      "false",
      "false",
    ]);
    fireEvent.mouseEnter(button("Auto"));
    expect(popover()).toHaveAccessibleDescription(LINE.auto);
    fireEvent.mouseLeave(button("Auto"));
    expect(popover()).toHaveAccessibleDescription(LINE.notSet);
  });

  it("shows the folder's default before the first message, and sets nothing", async () => {
    const api = hosted({ mode: "autoReview", remembered: 2 });
    show(api);
    await openPopover();
    expect(chip()).toHaveTextContent(/^Auto$/);
    expect(api.readAccessMode).toHaveBeenCalledWith(SCOPE);
    expect(popover()).toHaveAccessibleDescription(
      "Auto · from the folder default Runs routine actions; reviews the rest. You can choose a mode once you’ve sent the first message.",
    );
    expect(segments()).toEqual([
      ["Ask", "false", true],
      ["Auto", "true", true],
      ["Full access", "false", true],
    ]);
    expect(button("Forget all")).toBeDisabled();
    fireEvent.click(button("Ask"));
    fireEvent.click(button("Forget all"));
    await settled();
    expect(api.saveAccessMode).not.toHaveBeenCalled();
    expect(api.forgetRememberedCommands).not.toHaveBeenCalled();
  });

  it("says in one line that a new chat with no default has nothing set yet", async () => {
    show(hosted());
    await openPopover();
    expect(chip()).toHaveTextContent(/^Permissions$/);
    expect(popover()).toHaveAccessibleDescription(
      "Not set Runs without asking. You can choose a mode once you’ve sent the first message.",
    );
    expect(segments().map(([, , disabled]) => disabled)).toEqual([true, true, true]);
    expect(screen.queryByRole("button", { name: "Forget all" })).toBeNull();
  });

  it("shows a default the chat follows as such, and a pick becomes the chat's own", async () => {
    const api = hosted({ mode: "ask", remembered: 2 });
    show(api, { sessionId: CHAT });
    await openPopover();
    expect(chip()).toHaveTextContent(/^Ask$/);
    expect(popover()).toHaveAccessibleDescription(
      "Ask · from the folder default Asks before commands and file changes.",
    );
    /* the reason stays with the mode it is about */
    fireEvent.mouseEnter(button("Auto"));
    expect(popover()).toHaveAccessibleDescription(LINE.auto);
    fireEvent.mouseLeave(button("Auto"));
    expect(segments()).toEqual([
      ["Ask", "true", false],
      ["Auto", "false", false],
      ["Full access", "false", false],
    ]);
    /* what the folder's entry remembers is not this chat's to forget */
    expect(button("Forget all")).toBeDisabled();

    fireEvent.click(button("Auto"));
    await settled();
    expect(chip()).toHaveTextContent(/^Auto$/);
    /* written to the chat, against the default it was read under */
    expect(api.saveAccessMode).toHaveBeenCalledTimes(1);
    expect(api.saveAccessMode).toHaveBeenCalledWith({
      ...read("1", true),
      mode: "autoReview",
    });
    expect(await api.readAccessMode(SCOPE)).toMatchObject({ mode: "ask" });
    expect(screen.queryByRole("dialog")).toBeNull();

    await openPopover();
    expect(popover()).toHaveAccessibleDescription(LINE.auto);
  });

  it("makes the followed mode the chat's own when its segment is pressed", async () => {
    const api = hosted({ mode: "ask", remembered: 0 });
    show(api, { sessionId: CHAT });
    await openPopover();
    fireEvent.click(button("Ask"));
    await settled();
    expect(api.saveAccessMode).toHaveBeenCalledWith({
      ...read("1", true),
      mode: "ask",
    });
    expect(await api.readAccessMode(CHAT_SCOPE)).toMatchObject({
      mode: "ask",
      inherited: false,
    });
  });

  it("asks for a runtime update where a chat can't have its own mode", async () => {
    const store = hosted({ mode: "ask", remembered: 0 });
    const api = {
      ...store,
      readAccessMode: vi.fn(
        async (scope: Parameters<typeof store.readAccessMode>[0]) => {
          const answer = await store.readAccessMode(scope);
          return answer.kind === "local"
            ? { ...answer, support: { ...answer.support, sessionScoped: false } }
            : answer;
        },
      ),
    };
    show(api, { sessionId: CHAT });
    await openPopover();
    expect(popover()).toHaveAccessibleDescription(
      "Ask Update the runtime to choose permissions for this chat.",
    );
    expect(segments().map(([, , disabled]) => disabled)).toEqual([true, true, true]);
  });

  it("is disabled without a folder, and reads nothing", async () => {
    const api = hosted();
    show(api, { folder: null });
    await settled();
    expect(chip()).toHaveTextContent(/^Permissions$/);
    expect(chip()).toHaveAttribute("aria-disabled", "true");
    expect(chip()).toHaveAccessibleName("Permissions. Pick a folder to set access");
    fireEvent.click(chip());
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(api.readAccessMode).not.toHaveBeenCalled();
  });

  it("gives a remote node's reason even before a folder is picked", async () => {
    const api = hosted();
    renderIn(
      testApp({ api }),
      <AccessModeChip
        nodeDid={NODE}
        agentDid="default"
        folder={null}
        sessionId={null}
        local={false}
      />,
    );
    expect(chip()).toHaveAccessibleName(
      "Permissions. Set on the computer that runs this node",
    );
    expect(api.readAccessMode).not.toHaveBeenCalled();
  });

  it.each<[string, AccessModeState, string]>([
    [
      "a remote node",
      { kind: "remoteUnavailable", support: null },
      "Permissions. Set on the computer that runs this node",
    ],
    [
      "an old runtime",
      { kind: "unsupportedRuntime" },
      "Permissions. Update the runtime to set access",
    ],
  ])("is disabled for %s, with the reason", async (_case, answer, name) => {
    const api = { readAccessMode: vi.fn(async () => answer), saveAccessMode: vi.fn() };
    show(api, { sessionId: CHAT });
    await settled();
    expect(chip()).toHaveAttribute("aria-disabled", "true");
    expect(chip()).toHaveAccessibleName(name);
    fireEvent.click(chip());
    await settled();
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(api.readAccessMode).toHaveBeenCalledTimes(1);
    expect(api.saveAccessMode).not.toHaveBeenCalled();
  });

  it("saves a chat's first pick with the revision and folder it read", async () => {
    const api = hosted();
    show(api, { sessionId: CHAT });
    await openPopover();
    fireEvent.click(button("Ask"));
    await settled();
    expect(chip()).toHaveTextContent(/^Ask$/);
    expect(api.saveAccessMode).toHaveBeenCalledTimes(1);
    expect(api.saveAccessMode).toHaveBeenCalledWith({
      ...read("0", false),
      mode: "ask",
    });
    /* the folder's default is not the desktop's to set */
    expect(await api.readAccessMode(SCOPE)).toMatchObject({ mode: null });
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("shows what a write answered, without reading again", async () => {
    const api = await chatWith("ask");
    show(api, { sessionId: CHAT });
    await openPopover();
    const reads = api.readAccessMode.mock.calls.length;
    fireEvent.click(button("Auto"));
    await settled();
    expect(chip()).toHaveAccessibleName("Permissions: Auto");
    expect(api.readAccessMode).toHaveBeenCalledTimes(reads);
  });

  it("asks once more before Full access, in place of the description", async () => {
    const api = await chatWith("ask");
    show(api, { sessionId: CHAT });
    await openPopover();
    fireEvent.click(button("Full access"));
    expect(popover()).toHaveAccessibleDescription(LINE.confirm);
    expect(button("Full access")).toHaveAttribute("aria-pressed", "true");
    expect(api.saveAccessMode).not.toHaveBeenCalled();

    fireEvent.click(button("Cancel"));
    expect(popover()).toHaveAccessibleDescription(LINE.ask);
    expect(button("Ask")).toHaveAttribute("aria-pressed", "true");
    expect(api.saveAccessMode).not.toHaveBeenCalled();
    expect(chip()).toHaveTextContent(/^Ask$/);

    fireEvent.click(button("Full access"));
    fireEvent.click(button("Use Full access"));
    await settled();
    expect(chip()).toHaveTextContent(/^Full access$/);
    expect(api.saveAccessMode).toHaveBeenCalledWith({
      ...read("1", false),
      mode: "fullAccess",
    });
  });

  it("moves down from Full access without a second step", async () => {
    const api = await chatWith("fullAccess");
    show(api, { sessionId: CHAT });
    await openPopover();
    fireEvent.click(button("Ask"));
    await settled();
    expect(api.saveAccessMode).toHaveBeenCalledTimes(1);
    expect(api.saveAccessMode.mock.calls[0]![0]).toMatchObject({ mode: "ask" });
  });

  it("shows why a save was refused, and reads again", async () => {
    const api = await chatWith("ask");
    api.saveAccessMode.mockRejectedValueOnce(
      new Error(
        "Open Runtime Settings to connect this runtime's configuration before choosing Approve for me.",
      ),
    );
    show(api, { sessionId: CHAT });
    await openPopover();
    const reads = api.readAccessMode.mock.calls.length;
    fireEvent.click(button("Auto"));
    await settled();
    expect(screen.getByRole("alert")).toHaveTextContent(
      "Open Runtime Settings to connect this runtime's configuration before choosing Approve for me.",
    );
    expect(api.readAccessMode).toHaveBeenCalledTimes(reads + 1);
    expect(button("Ask")).toHaveAttribute("aria-pressed", "true");
    expect(chip()).toHaveTextContent(/^Ask$/);
  });

  it("counts the chat's remembered commands and forgets them all", async () => {
    const store = createAccessModeHarness({ hosted: () => true });
    await store.saveAccessMode({ ...read("0", false), mode: "autoReview" });
    let remembered = 3;
    const counted = async (answer: Promise<AccessModeState>) => {
      const state = await answer;
      return state.kind === "local"
        ? { ...state, rememberedCommands: remembered }
        : state;
    };
    const api = {
      readAccessMode: vi.fn((scope: Parameters<typeof store.readAccessMode>[0]) =>
        counted(store.readAccessMode(scope)),
      ),
      saveAccessMode: vi.fn(store.saveAccessMode),
      forgetRememberedCommands: vi.fn(
        (request: Parameters<typeof store.forgetRememberedCommands>[0]) => {
          remembered = 0;
          return counted(store.forgetRememberedCommands(request));
        },
      ),
    };
    show(api, { sessionId: CHAT });
    await openPopover();
    expect(screen.getByText(/remembered command/)).toHaveTextContent(
      /^3 remembered commands · Forget all$/,
    );
    expect(button("Forget all")).toBeEnabled();
    fireEvent.click(button("Forget all"));
    await settled();
    expect(screen.queryByText(/remembered command/)).toBeNull();
    expect(api.forgetRememberedCommands).toHaveBeenCalledWith({
      scope: CHAT_SCOPE,
      expectedRevision: "1",
      expectedWorkspacePath: FOLDER,
    });
    expect(api.saveAccessMode).not.toHaveBeenCalled();
  });

  it("has no remembered line when nothing is remembered", async () => {
    show(await chatWith("autoReview"), { sessionId: CHAT });
    await openPopover();
    expect(screen.queryByText(/remembered command/)).toBeNull();
  });

  it("reads again each time the popover opens", async () => {
    const api = await chatWith("ask");
    show(api, { sessionId: CHAT });
    await settled();
    expect(api.readAccessMode).toHaveBeenCalledTimes(1);
    await openPopover();
    expect(api.readAccessMode).toHaveBeenCalledTimes(2);
  });

  it("keeps a save that is out, and its refusal, with the chat they are about", async () => {
    const store = await chatWith("ask");
    let refuse: ((why: Error) => void) | null = null;
    const api = {
      ...store,
      saveAccessMode: vi.fn(
        () => new Promise<AccessModeState>((_, reject) => (refuse = reject)),
      ),
    };
    const app = testApp({ api: tracked(api) });
    const at = (sessionId: string) => (
      <AccessModeChip
        nodeDid={NODE}
        agentDid="default"
        folder={FOLDER}
        sessionId={sessionId}
      />
    );
    const { rerender } = renderIn(app, at(CHAT));
    await settled();
    fireEvent.click(chip());
    fireEvent.click(button("Auto"));
    expect(button("Auto")).toBeDisabled();

    /* another chat is opened while the first one's save is still out */
    rerender(at("chat-2"));
    await act(async () => {});
    fireEvent.click(chip());
    expect(segments().map(([, , disabled]) => disabled)).toEqual([false, false, false]);
    await act(async () => refuse?.(new Error("The node is busy")));
    expect(screen.queryByRole("alert")).toBeNull();
    expect(popover()).toBeVisible();
  });
});

describe("a read the chip cannot trust", () => {
  const failing = (store: ReturnType<typeof hosted>, times: number) => {
    let left = times;
    return {
      ...store,
      readAccessMode: vi.fn(
        async (scope: Parameters<typeof store.readAccessMode>[0]) => {
          if (left-- > 0) throw new Error("The node is busy");
          return store.readAccessMode(scope);
        },
      ),
    };
  };
  const FAILED = "Permissions. The node is busy. Retry";

  it("says a failed read failed and offers a retry, rather than guessing a mode", async () => {
    vi.useFakeTimers();
    const api = failing(await chatWith("fullAccess"), 1);
    show(api, { sessionId: CHAT });
    await after(0);
    expect(chip()).toHaveAccessibleName(FAILED);
    expect(chip()).not.toHaveAttribute("aria-disabled");
    /* the folder's default is not asked for in the chat's place */
    expect(api.readAccessMode.mock.calls).toEqual([[CHAT_SCOPE]]);

    fireEvent.click(chip());
    await after(0);
    expect(chip()).toHaveAccessibleName("Permissions: Full access");
    expect(api.readAccessMode.mock.calls).toEqual([[CHAT_SCOPE], [CHAT_SCOPE]]);
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("reads again by itself a few times, then waits to be asked", async () => {
    vi.useFakeTimers();
    const api = failing(await chatWith("fullAccess"), 5);
    show(api, { sessionId: CHAT });
    await after(0);
    expect(api.readAccessMode).toHaveBeenCalledTimes(1);
    for (const [wait, reads] of ACCESS_RETRY_AFTER_MS.map(
      (wait, index) => [wait, index + 2] as const,
    )) {
      await after(wait - 1);
      expect(api.readAccessMode).toHaveBeenCalledTimes(reads - 1);
      await after(1);
      expect(api.readAccessMode).toHaveBeenCalledTimes(reads);
      expect(chip()).toHaveAccessibleName(FAILED);
    }
    await after(60_000);
    expect(api.readAccessMode).toHaveBeenCalledTimes(4);

    /* the fifth read fails too, and the one after it answers */
    fireEvent.click(chip());
    await after(0);
    expect(chip()).toHaveAccessibleName(FAILED);
    await after(ACCESS_RETRY_AFTER_MS[0]);
    expect(chip()).toHaveAccessibleName("Permissions: Full access");
    await after(60_000);
    expect(api.readAccessMode).toHaveBeenCalledTimes(6);
  });

  it("stays failed for a chat the node refuses a mode of its own", async () => {
    vi.useFakeTimers();
    const store = hosted({ mode: "ask", remembered: 0 });
    const api = {
      ...store,
      readAccessMode: vi.fn(async () => {
        throw new Error("Start the chat before choosing its permissions.");
      }),
    };
    show(api, { sessionId: CHAT });
    await after(60_000);
    expect(chip()).toHaveAccessibleName(
      "Permissions. Start the chat before choosing its permissions.. Retry",
    );
    expect(api.readAccessMode).not.toHaveBeenCalledWith(SCOPE);
    expect(api.saveAccessMode).not.toHaveBeenCalled();
  });

  it("takes a second press of Full access as a change of mind, not as a choice", async () => {
    const api = hosted({ mode: "ask", remembered: 0 });
    show(api, { sessionId: CHAT });
    await openPopover();
    fireEvent.click(button("Full access"));
    expect(confirmation()).toBeEnabled();
    fireEvent.click(button("Full access"));
    expect(confirmation()).toBeNull();
    expect(button("Ask")).toHaveAttribute("aria-pressed", "true");
    expect(popover()).toBeVisible();
    await settled();
    expect(api.saveAccessMode).not.toHaveBeenCalled();
    expect(await api.readAccessMode(CHAT_SCOPE)).toMatchObject({ inherited: true });
  });

  it("does not take a chat's new entry for the folder default it read at the same revision", async () => {
    const api = hosted({ mode: "ask", remembered: 0 });
    show(api, { sessionId: CHAT });
    await openPopover();
    /* another window gives the chat its own entry: revision 1, as the
       folder's default the chip read */
    await api.saveAccessMode({ ...read("1", true), mode: "fullAccess" });
    api.saveAccessMode.mockClear();

    fireEvent.click(button("Auto"));
    await settled();
    expect(api.saveAccessMode).toHaveBeenCalledWith({
      ...read("1", true),
      mode: "autoReview",
    });
    expect(screen.getByRole("alert")).toHaveTextContent(
      "Workspace permissions changed. Reload them and try again.",
    );
    expect(await api.readAccessMode(CHAT_SCOPE)).toMatchObject({
      mode: "fullAccess",
      inherited: false,
    });
    expect(chip()).toHaveAccessibleName("Permissions: Full access");
  });

  /** a chat on Ask whose popover is opened while the read that opening
      makes is held back */
  async function openedWhileReading() {
    const store = await chatWith("ask");
    let release: (() => void) | null = null;
    let hold = false;
    const api = {
      ...store,
      readAccessMode: vi.fn(
        async (scope: Parameters<typeof store.readAccessMode>[0]) => {
          if (hold) await new Promise<void>((resolve) => (release = resolve));
          return store.readAccessMode(scope);
        },
      ),
    };
    show(api, { sessionId: CHAT });
    await settled();
    hold = true;
    fireEvent.click(chip());
    hold = false;
    return {
      store,
      answer: async () => {
        release?.();
        await settled();
      },
    };
  }

  it("drops a pending Full access when the read it was based on is replaced", async () => {
    const { store, answer } = await openedWhileReading();
    /* chosen while the opening's read is still out */
    fireEvent.click(button("Full access"));
    expect(confirmation()).toBeEnabled();
    /* another window moves the chat on before that read answers */
    await store.saveAccessMode({ ...read("1", false), mode: "autoReview" });
    store.saveAccessMode.mockClear();
    await answer();
    expect(chip()).toHaveAccessibleName("Permissions: Auto");
    expect(confirmation()).toBeNull();
    expect(button("Auto")).toHaveAttribute("aria-pressed", "true");
    expect(store.saveAccessMode).not.toHaveBeenCalled();
  });

  it("keeps a pending Full access when the read answers with what it was based on", async () => {
    const { store, answer } = await openedWhileReading();
    fireEvent.click(button("Full access"));
    await answer();
    expect(confirmation()).toBeEnabled();
    fireEvent.click(button("Use Full access"));
    await settled();
    expect(store.saveAccessMode).toHaveBeenCalledWith({
      ...read("1", false),
      mode: "fullAccess",
    });
    expect(chip()).toHaveAccessibleName("Permissions: Full access");
  });
});

describe("the access chip on the composer", () => {
  it("is drawn with the folder chip of a new chat, disabled until a folder is picked", async () => {
    const api = hosted();
    const app = testApp({
      api: {
        ...tracked(api),
        sessionProvenance: vi.fn().mockResolvedValue(null),
        fetchOperationsSnapshot: vi.fn().mockResolvedValue(null),
      },
      snapshot: {
        bootstrap: {},
        client: {
          clientDid: "test-client",
          operatorConfigAuthoritativeNodeDids: [NODE],
          deployments: [node()],
        },
      },
      selection: { nodeDid: NODE, sessionId: null },
    });
    render(
      <MemoryNavProvider initial={{ name: "session", sessionId: null }}>
        <SessionScreen />
      </MemoryNavProvider>,
      { wrapper: withApp(app) },
    );
    await settled();
    expect(chip()).toHaveAccessibleName("Permissions. Pick a folder to set access");
    expect(screen.getByTestId("chat-folder")).toBeVisible();

    act(() => app.actions.setChatFolder(FOLDER));
    await settled();
    expect(chip()).toHaveAccessibleName("Permissions: Not set");
    expect(api.readAccessMode).toHaveBeenCalledWith({
      nodeDid: NODE,
      agentDid: expect.any(String),
      workspacePath: FOLDER,
    });
  });
});
