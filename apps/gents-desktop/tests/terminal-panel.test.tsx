import { act, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { TerminalEvent } from "../src/lib/nativeShell";

const native = vi.hoisted(() => ({
  terminalAllow: vi.fn(),
  terminalDisallow: vi.fn(),
  terminalOpen: vi.fn(),
  terminalInput: vi.fn(),
  terminalNow: vi.fn(),
  terminalDrawn: vi.fn(),
  terminalResize: vi.fn(),
  terminalClose: vi.fn(),
  terminalReset: vi.fn(),
}));
const shell = vi.hoisted(() => ({ mac: false }));
vi.mock("../src/lib/shellPlatform", async (original) => ({
  ...(await original<object>()),
  isMacTauriShell: () => shell.mac,
}));
vi.mock("../src/lib/nativeShell", async (original) => ({
  ...(await original<object>()),
  ...native,
  windowLabel: () => "main",
  homeFolder: () => Promise.resolve("/Users/someone"),
}));

const xterm = vi.hoisted(() => ({
  made: [] as {
    text: string;
    disposed: boolean;
    type: (data: string) => void;
    options: { disableStdin?: boolean };
  }[],
}));
vi.mock("@xterm/xterm", () => ({
  Terminal: class {
    cols = 80;
    rows = 24;
    text = "";
    disposed = false;
    options: { disableStdin?: boolean };
    type: (data: string) => void = () => {};
    constructor(options: object) {
      this.options = options;
      xterm.made.push(this);
    }
    loadAddon() {}
    open(el: HTMLElement) {
      el.append(document.createElement("textarea"));
    }
    focus() {}
    paste(text: string) {
      this.type(text);
    }
    onData(listen: (data: string) => void) {
      this.type = listen;
    }
    onResize() {}
    write(bytes: Uint8Array, done: () => void) {
      this.text += new TextDecoder().decode(bytes);
      done();
    }
    dispose() {
      this.disposed = true;
    }
  },
}));
vi.mock("@xterm/addon-fit", () => ({
  FitAddon: class {
    fit() {}
  },
}));
vi.mock("@xterm/addon-web-links", () => ({ WebLinksAddon: class {} }));

import { flag, resetPreferences } from "../src/ui/preferences";
import { ExperimentalPanel } from "../src/ui/screens/settings/ExperimentalPanel";
import { TerminalSurface } from "../src/ui/screens/TerminalSurface";
import { closeShellsWithoutTab, inOrder } from "../src/ui/screens/shells";
import { node, renderIn, testApp } from "./app-fixture";

const bytes = (text: string) =>
  new Uint8Array(new TextEncoder().encode(text)).buffer as ArrayBuffer;
const opened = (n = 0) =>
  native.terminalOpen.mock.calls[n] as [
    { id: string; cwd: string | null },
    (event: TerminalEvent) => void,
  ];

const app = (local = true) =>
  testApp({
    deployments: [
      node({
        nodeDid: "node",
        local,
        label: "studio",
        node: { nodeDid: "node", displayName: null },
        sessions: [
          { sessionId: "s1", nodeDid: "node", cwd: "/Users/someone/work" },
          { sessionId: "s2", nodeDid: "node" },
        ],
      }),
    ],
    selection: { nodeDid: "node", sessionId: "s1" },
  });
const panel = (sessionId: string | null = "s1") => (
  <TerminalSurface placement="dock" sessionId={sessionId} />
);

beforeEach(() => {
  closeShellsWithoutTab(() => false);
  xterm.made.length = 0;
  for (const call of Object.values(native))
    call.mockReset().mockResolvedValue(undefined);
  native.terminalOpen.mockResolvedValue({ program: "zsh", cwd: "/Users/someone/work" });
});

describe("the Terminal panel", () => {
  it("starts a shell in the session's folder, and says where it is", async () => {
    renderIn(app(), panel());
    expect(await screen.findByText("~/work")).toBeVisible();
    expect(screen.getByText("zsh")).toBeVisible();
    expect(opened()[0].cwd).toBe("/Users/someone/work");
    act(() => opened()[1](bytes("hello")));
    expect(xterm.made[0].text).toBe("hello");
  });

  it("starts none for a session on another computer, or before a session exists", () => {
    const { unmount } = renderIn(app(false), panel());
    expect(screen.getByText("Not on other computers yet")).toBeVisible();
    unmount();
    renderIn(app(), panel(null));
    expect(screen.getByText("No terminal yet")).toBeVisible();
    expect(native.terminalOpen).not.toHaveBeenCalled();
  });

  it("keeps a session's shell while the panel is away, and ends it with its tab", async () => {
    const first = renderIn(app(), panel());
    await screen.findByText("~/work");
    first.unmount();
    expect(native.terminalClose).not.toHaveBeenCalled();
    act(() => opened()[1](bytes("while away")));
    const again = renderIn(app(), panel());
    expect(screen.getByText("~/work")).toBeVisible();
    expect(native.terminalOpen).toHaveBeenCalledOnce();
    expect(xterm.made[0].text).toBe("while away");
    again.unmount();

    closeShellsWithoutTab((id) => id === "s1");
    expect(native.terminalClose).not.toHaveBeenCalled();
    closeShellsWithoutTab(() => false);
    expect(native.terminalClose).toHaveBeenCalledExactlyOnceWith(opened()[0].id);
    expect(xterm.made[0].disposed).toBe(true);
  });

  it("follows the program in front and the shell's folder", async () => {
    native.terminalNow
      .mockResolvedValueOnce({ program: "vim", cwd: "/Users/someone/work/src" })
      .mockResolvedValue({ program: null, cwd: null });
    renderIn(app(), panel());
    await screen.findByText("zsh");
    act(() => opened()[1](bytes("a")));
    act(() => opened()[1](bytes("b")));
    expect(await screen.findByText("vim")).toBeVisible();
    expect(screen.getByText("~/work/src")).toBeVisible();
    expect(native.terminalNow).toHaveBeenCalledOnce();
    /* a shell that can't tell keeps what was last known */
    act(() => opened()[1](bytes("c")));
    await waitFor(() => expect(native.terminalNow).toHaveBeenCalledTimes(2));
    expect(screen.getByText("vim")).toBeVisible();
  });

  it("pastes text without what could end the paste early", async () => {
    renderIn(app(), panel());
    await screen.findByText("~/work");
    const paste = new Event("paste", { bubbles: true, cancelable: true });
    Object.assign(paste, {
      clipboardData: { getData: () => "ls\t-l\u001b[201~\u009b201~\ncafé\r\n" },
    });
    screen.getByTestId("terminal").querySelector("textarea")!.dispatchEvent(paste);
    expect(paste.defaultPrevented).toBe(true);
    expect(native.terminalInput).toHaveBeenCalledExactlyOnceWith(
      opened()[0].id,
      "ls\t-l[201~201~\ncafé\r\n",
    );
  });

  it("offers a new shell when one ends", async () => {
    renderIn(app(), panel());
    await screen.findByText("~/work");
    act(() => opened()[1]({ exit: 3 }));
    expect(screen.getByRole("status")).toHaveTextContent(
      "The shell ended with code 3.",
    );
    expect(xterm.made[0].options.disableStdin).toBe(true);
    await userEvent.click(screen.getByRole("button", { name: "New shell" }));
    await waitFor(() => expect(native.terminalOpen).toHaveBeenCalledTimes(2));
    expect(opened(1)[0].id).not.toBe(opened()[0].id);
    await waitFor(() => expect(screen.queryByRole("status")).toBeNull());
  });

  it("says when the person declined, and can ask again", async () => {
    native.terminalOpen.mockRejectedValueOnce("The terminal wasn't allowed.");
    renderIn(app(), panel());
    expect(await screen.findByText("The terminal wasn't allowed.")).toBeVisible();
    await userEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(await screen.findByText("~/work")).toBeVisible();
  });

  it("ends a shell whose tab closed before it had started", async () => {
    let answer: (ready: object) => void = () => {};
    native.terminalOpen.mockReturnValue(new Promise((done) => (answer = done)));
    renderIn(app(), panel()).unmount();
    await waitFor(() => expect(native.terminalOpen).toHaveBeenCalled());
    closeShellsWithoutTab(() => false);
    native.terminalClose.mockClear();
    await act(async () => answer({ program: "zsh", cwd: "/" }));
    expect(native.terminalClose).toHaveBeenCalledWith(opened()[0].id);
  });
});

describe("switching the Terminal feature on", () => {
  beforeEach(() => {
    shell.mac = true;
    resetPreferences();
    return () => {
      shell.mac = false;
      resetPreferences();
    };
  });
  const flip = () => userEvent.click(screen.getByRole("switch", { name: "Terminal" }));

  it("asks the person first, and stays off if they decline", async () => {
    native.terminalAllow.mockResolvedValueOnce(false).mockResolvedValueOnce(true);
    renderIn(app(), <ExperimentalPanel />);
    await flip();
    expect(native.terminalAllow).toHaveBeenCalledOnce();
    expect(flag("terminal")).toBe(false);
    await flip();
    await waitFor(() => expect(flag("terminal")).toBe(true));
  });

  it("asks nothing to switch it off, or for another feature", async () => {
    resetPreferences({ terminal: "on" });
    renderIn(app(), <ExperimentalPanel />);
    await flip();
    expect(flag("terminal")).toBe(false);
    await userEvent.click(screen.getByRole("switch", { name: "Get started" }));
    expect(flag("get-started")).toBe(true);
    expect(native.terminalAllow).not.toHaveBeenCalled();
  });
});

it("sends what is typed one call at a time, in order", async () => {
  const sent: string[] = [];
  let finish = () => {};
  const type = inOrder((data) => {
    sent.push(data);
    return new Promise<void>((done) => (finish = done));
  });
  type("a");
  type("b");
  type("c");
  expect(sent).toEqual(["a"]);
  finish();
  await waitFor(() => expect(sent).toEqual(["a", "bc"]));
});
