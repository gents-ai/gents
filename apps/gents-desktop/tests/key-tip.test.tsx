import { act, cleanup, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { StrictMode } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { clearCommands, registerCommand } from "@/ui/commands/commands";
import { dispatchKey } from "@/ui/commands/dispatch";
import { preferences, resetPreferences } from "@/ui/preferences";
import { KeyTip, KeyTipOnReturn } from "@/ui/screens/session/KeyTip";
import { node, publish, renderIn, testApp } from "./app-fixture";

const search = () =>
  registerCommand({
    id: "search",
    title: "Search",
    group: "Help",
    keys: { key: "k", mod: true },
    run: vi.fn(),
  });

let wide = true;
beforeEach(() => {
  wide = true;
  vi.spyOn(window, "matchMedia").mockImplementation(
    () =>
      ({
        matches: wide,
        addEventListener() {},
        removeEventListener() {},
      }) as unknown as MediaQueryList,
  );
});
afterEach(() => {
  cleanup();
  clearCommands();
  resetPreferences();
});

describe("a key tip on New session", () => {
  it("names a key that works here, and what it does", () => {
    search();
    render(<KeyTip />);
    expect(screen.getByText(/^Tip:/).textContent).toMatch(
      /^Tip: (⌘|Ctrl\+)K finds sessions, agents and nodes$/,
    );
  });

  it("says nothing without a key to tell about, and nothing about the app's own in a browser", () => {
    registerCommand({
      id: "page.new-session",
      title: "New session",
      group: "Pages",
      keys: { key: "n", mod: true },
      desktopOnly: true,
      run: vi.fn(),
    });
    render(<KeyTip />);
    expect(screen.queryByText(/^Tip:/)).toBeNull();
  });

  it("shows each a few times in turn, then none, whatever launch it is", () => {
    search();
    registerCommand({
      id: "node.switch",
      title: "Switch node",
      group: "Nodes",
      keys: { key: "o", mod: true },
      run: vi.fn(),
    });
    const visit = () => {
      const view = render(
        <StrictMode>
          <KeyTip />
        </StrictMode>,
      );
      const text = screen.queryByText(/^Tip:/)?.textContent;
      view.unmount();
      return text?.match(/finds|switches/)?.[0];
    };
    expect(Array.from({ length: 7 }, visit)).toEqual([
      "finds",
      "switches",
      "finds",
      "switches",
      "finds",
      "switches",
      undefined,
    ]);
    act(() => preferences.setKeyTips(true));
    expect(visit()).toBe("finds");
  });

  it("isn't counted as shown where there is no room for it", () => {
    search();
    wide = false;
    for (let visit = 0; visit < 4; visit++) {
      const view = render(<KeyTip />);
      expect(screen.queryByText(/^Tip:/)).toBeNull();
      view.unmount();
    }
    wide = true;
    render(<KeyTip />);
    expect(screen.getByText(/^Tip:/)).toBeInTheDocument();
  });

  it("is over once its key is used, also after tips are turned on again", () => {
    search();
    const view = render(<KeyTip />);
    act(() => {
      dispatchKey(
        new KeyboardEvent("keydown", { key: "k", ctrlKey: true }),
        undefined,
        false,
      );
    });
    /* not pulled away while it is being read */
    expect(screen.getByText(/^Tip:/)).toBeTruthy();
    view.unmount();
    act(() => preferences.setKeyTips(true));
    render(<KeyTip />);
    expect(screen.queryByText(/^Tip:/)).toBeNull();
  });

  it("goes for good when turned off, until Settings turns it on again", async () => {
    search();
    const view = render(<KeyTip />);
    await userEvent.click(screen.getByRole("button", { name: "Stop showing tips" }));
    expect(screen.queryByText(/^Tip:/)).toBeNull();
    view.unmount();
    render(<KeyTip />);
    expect(screen.queryByText(/^Tip:/)).toBeNull();
    act(() => preferences.setKeyTips(true));
    expect(screen.getByText(/^Tip:/)).toBeTruthy();
  });
});

it("waits for the first visit after the person has started a session", () => {
  search();
  const tip = () => screen.queryByText(/^Tip:/);
  const own = { sessionId: "own", nodeDid: "node", startedBy: null, tags: [] };
  /* one a schedule started isn't theirs */
  const nightly = { ...own, sessionId: "nightly", triggerId: "nightly" };
  const app = testApp({ deployments: [node({ sessions: [nightly] })] });
  const first = renderIn(app, <KeyTipOnReturn />);
  expect(tip()).toBeNull();
  act(() => publish(app, [node({ sessions: [nightly, own] })]));
  expect(tip()).toBeNull();
  first.unmount();
  renderIn(app, <KeyTipOnReturn />);
  expect(tip()).toBeInTheDocument();
});
