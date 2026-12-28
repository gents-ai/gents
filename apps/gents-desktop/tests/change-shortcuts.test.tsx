import { act, fireEvent, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import {
  choosing,
  otherWith,
  registerCommand,
  resetting,
  useKeysHint,
} from "../src/ui/commands/commands";
import { CommandKeys, dispatchKey } from "../src/ui/commands/dispatch";
import {
  chordOf,
  chosenKeys,
  isKept,
  isUsable,
  restoreKeys,
} from "../src/ui/commands/keys";
import { preferences } from "../src/ui/preferences";
import { ShortcutsPanel } from "../src/ui/screens/settings/ShortcutsPanel";
import { renderIn, testApp } from "./app-fixture";

const press = (init: KeyboardEventInit) =>
  new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ...init });

describe("a key press as a chord", () => {
  it("names the key, not the character a modifier turns it into", () => {
    expect(
      chordOf(press({ key: "K", code: "KeyK", metaKey: true, shiftKey: true }), true),
    ).toEqual({ key: "k", mod: true, shift: true });
    expect(
      chordOf(press({ key: "∫", code: "KeyB", metaKey: true, altKey: true }), true),
    ).toEqual({ key: "b", code: "KeyB", mod: true, alt: true });
    expect(
      chordOf(press({ key: "Dead", code: "KeyE", metaKey: true, altKey: true }), true),
    ).toEqual({ key: "e", code: "KeyE", mod: true, alt: true });
    expect(chordOf(press({ key: "Meta", metaKey: true }), true)).toBeNull();
  });

  it("is a command's only if it types nothing and nothing else has it", () => {
    expect(isUsable({ key: "b", alt: true }, true)).toBe(false);
    expect(isUsable({ key: "b", ctrl: true }, true)).toBe(false);
    expect(isUsable({ key: "b", alt: true }, false)).toBe(true);
    expect(isUsable({ key: "b", shift: true }, false)).toBe(false);
    expect(isUsable({ key: "F6" }, true)).toBe(true);
    expect(isKept({ key: "c", mod: true }, true)).toBe(true);
    expect(isKept({ key: "Enter", mod: true }, false)).toBe(true);
    expect(isKept({ key: "j", mod: true }, true)).toBe(false);
  });

  it("is read back from storage without what isn't one", () => {
    expect(
      restoreKeys({
        a: [{ key: "j", mod: true, junk: 1 }, { mod: true }, 3],
        b: [],
        c: { key: "j" },
        d: null,
      }),
    ).toEqual({ a: [{ key: "j", mod: true }], b: [] });
    expect(restoreKeys("x")).toEqual({});
  });
});

describe("changing keys in Settings", () => {
  const first = vi.fn();
  const second = vi.fn();
  let off: (() => void)[] = [];
  beforeEach(() => {
    off = [
      registerCommand({
        id: "test.first",
        title: "First probe",
        group: "Help",
        keys: { key: "p", mod: true },
        run: first,
      }),
      registerCommand({
        id: "test.second",
        title: "Second probe",
        group: "Help",
        keys: [{ key: "j", mod: true }, { key: "F6" }],
        run: second,
      }),
      registerCommand({
        id: "test.keyless",
        title: "Keyless probe",
        group: "Help",
        when: () => false,
        run: vi.fn(),
      }),
    ];
  });
  afterEach(() => {
    off.forEach((f) => f());
    act(() => preferences.setKeys({}));
    vi.clearAllMocks();
  });

  function Tip() {
    return <output data-testid="tip">{useKeysHint("test.first") ?? "none"}</output>;
  }
  const show = () =>
    renderIn(
      testApp(),
      <>
        <Tip />
        <CommandKeys />
        <ShortcutsPanel />
      </>,
    );
  const pencil = (title: string) =>
    screen.getByRole("button", { name: `Change the keys for ${title}` });
  const edit = async (title: string) => {
    fireEvent.click(pencil(title));
    return screen.findByRole("dialog");
  };
  const type = (init: KeyboardEventInit) =>
    fireEvent.keyDown(document.activeElement!, init);
  const tip = () => screen.getByTestId("tip").textContent;
  const rows = () =>
    screen
      .queryAllByRole("button", { name: /^Change the keys for / })
      .map((b) => b.getAttribute("aria-label")!.slice("Change the keys for ".length));

  it("takes the next key at once, which works and is named everywhere, and resets", async () => {
    show();
    const editor = await edit("First probe");
    type({ key: "c", code: "KeyC", ctrlKey: true });
    expect(within(editor).getByRole("status")).toHaveTextContent("Ctrl+C already does");
    type({ key: "b" });
    expect(within(editor).getByRole("status")).toHaveTextContent("Hold Ctrl or Alt");
    type({ key: "y", code: "KeyY", ctrlKey: true, altKey: true });
    expect(tip()).toBe("Ctrl+Alt+Y");
    expect(first).not.toHaveBeenCalled();
    dispatchKey(press({ key: "p", ctrlKey: true }));
    expect(first).not.toHaveBeenCalled();
    dispatchKey(press({ key: "y", code: "KeyY", ctrlKey: true, altKey: true }));
    expect(first).toHaveBeenCalledOnce();
    fireEvent.click(within(editor).getByRole("button", { name: "Reset" }));
    expect(tip()).toBe("Ctrl+P");
    expect(within(editor).queryByRole("button", { name: "Reset" })).toBeNull();
  });

  it("keeps the recording row steady on mousedown so Add another and Reset clicks land", async () => {
    const user = userEvent.setup();
    show();
    const editor = await edit("First probe");
    const recorder = () =>
      within(editor).getByRole("button", { name: "Press the keys for First probe" });
    const addAnother = within(editor).getByRole("button", { name: "Add another" });
    const addDown = new MouseEvent("mousedown", { bubbles: true, cancelable: true });
    act(() => addAnother.dispatchEvent(addDown));
    expect(addDown.defaultPrevented).toBe(true);
    expect(recorder()).toHaveFocus();
    expect(within(editor).getByRole("status")).toBeInTheDocument();

    await user.click(addAnother);
    type({ key: "F7" });
    expect(tip()).toBe("Ctrl+P / F7");

    await user.click(within(editor).getByRole("button", { name: "Add another" }));
    const reset = within(editor).getByRole("button", { name: "Reset" });
    const resetDown = new MouseEvent("mousedown", { bubbles: true, cancelable: true });
    act(() => reset.dispatchEvent(resetDown));
    expect(resetDown.defaultPrevented).toBe(true);
    expect(recorder()).toHaveFocus();
    expect(within(editor).getByRole("status")).toBeInTheDocument();

    await user.click(reset);
    expect(tip()).toBe("Ctrl+P");
    expect(within(editor).queryByRole("status")).toBeNull();
    expect(within(editor).queryByRole("button", { name: "Reset" })).toBeNull();
  });

  it("adds a second key and removes one; Esc stops only the recording", async () => {
    show();
    const editor = await edit("First probe");
    type({ key: "Escape" });
    expect(within(editor).queryByRole("status")).toBeNull();
    expect(editor).toBeInTheDocument();
    fireEvent.click(within(editor).getByRole("button", { name: "Add another" }));
    type({ key: "F7" });
    expect(tip()).toBe("Ctrl+P / F7");
    fireEvent.click(within(editor).getByRole("button", { name: "Remove Ctrl+P" }));
    expect(tip()).toBe("F7");
    fireEvent.click(within(editor).getByRole("button", { name: "Remove F7" }));
    expect(tip()).toBe("none");
    /* its own key pressed again is no change */
    fireEvent.click(within(editor).getByRole("button", { name: "Add keys" }));
    type({ key: "p", code: "KeyP", ctrlKey: true });
    expect(tip()).toBe("Ctrl+P");
    expect(within(editor).queryByRole("button", { name: "Reset" })).toBeNull();
  });

  it("asks before taking another command's key, which loses only that one", async () => {
    show();
    const editor = await edit("First probe");
    type({ key: "j", code: "KeyJ", ctrlKey: true });
    expect(within(editor).getByRole("status")).toHaveTextContent(
      "Ctrl+J is used by “Second probe”.",
    );
    expect(tip()).toBe("Ctrl+P");
    fireEvent.click(within(editor).getByRole("button", { name: "Use it here" }));
    expect(tip()).toBe("Ctrl+J");
    dispatchKey(press({ key: "j", ctrlKey: true }));
    expect(first).toHaveBeenCalledOnce();
    expect(second).not.toHaveBeenCalled();
    dispatchKey(press({ key: "F6" }));
    expect(second).toHaveBeenCalledOnce();
    /* having its own back takes it from the one it was given to */
    act(() => preferences.setKeys(resetting("test.second")));
    expect(tip()).toBe("Ctrl+P");
    dispatchKey(press({ key: "j", ctrlKey: true }));
    expect(second).toHaveBeenCalledTimes(2);
  });

  it("gives a taken key back once it's let go, but not one removed by hand", () => {
    const j = { key: "j", mod: true };
    const f6 = { key: "F6" };
    const y = { key: "y", mod: true };
    preferences.setKeys(choosing("test.first", [j, f6]));
    expect(chosenKeys()["test.second"]).toEqual([]);
    expect(resetting("test.first")).toEqual({});
    /* part of it, by changing to another key */
    expect(choosing("test.first", [f6])).toEqual({
      "test.first": [f6],
      "test.second": [j],
    });
    /* changed by hand since */
    preferences.setKeys({ "test.first": [j], "test.second": [y] });
    expect(resetting("test.first")).toEqual({ "test.second": [y] });
    preferences.setKeys({ "test.first": [y], "test.second": [] });
    expect(resetting("test.first")).toEqual({ "test.second": [] });
  });

  it("counts a command's own keys as no change, also with a key for the Mac only", () => {
    const b = { key: "b", mod: true };
    off.push(
      registerCommand({
        id: "test.mac",
        title: "Mac probe",
        group: "Help",
        keys: [b, { mac: { key: "s", mod: true, ctrl: true } }],
        run: vi.fn(),
      }),
    );
    preferences.setKeys({ "test.mac": [{ key: "y", mod: true }] });
    expect(choosing("test.mac", [b], undefined, false)).toEqual({});
  });

  it("leaves a desktop-only key to the browser until one is chosen", () => {
    off.push(
      registerCommand({
        id: "test.desktop",
        title: "Desktop probe",
        group: "Help",
        keys: { key: "u", mod: true },
        desktopOnly: true,
        run: vi.fn(),
      }),
    );
    show();
    const row = () => pencil("Desktop probe").parentElement!;
    expect(row()).not.toHaveTextContent("U");
    expect(otherWith("test.first", { key: "u", mod: true })).toBeNull();
    act(() => preferences.setKeys(choosing("test.desktop", [{ key: "u", mod: true }])));
    expect(row()).toHaveTextContent("U");
  });

  it("keeps a chosen key from a command that arrives with it, and says so", () => {
    preferences.setKeys({ "test.first": [{ key: "u", mod: true }] });
    const late = vi.fn();
    off.push(
      registerCommand({
        id: "a.late",
        title: "Late probe",
        group: "Help",
        keys: { key: "u", mod: true },
        run: late,
      }),
    );
    show();
    dispatchKey(press({ key: "u", ctrlKey: true }));
    expect(first).toHaveBeenCalledOnce();
    expect(late).not.toHaveBeenCalled();
    expect(screen.getByText("Ctrl+U is also used by “First probe”.")).toBeVisible();
  });

  it("finds by name, by a key's name and by pressing it, and lists what changed", () => {
    show();
    /* one with no key, and that can't run now, is listed to be given one */
    expect(rows()).toEqual(
      expect.arrayContaining(["First probe", "Second probe", "Keyless probe"]),
    );
    const search = screen.getByRole("textbox", { name: "Search shortcuts" });
    fireEvent.change(search, { target: { value: "first" } });
    expect(rows()).toEqual(["First probe"]);
    fireEvent.change(search, { target: { value: "ctrl+j" } });
    expect(rows()).toContain("Second probe");
    expect(rows()).not.toContain("Keyless probe");
    fireEvent.click(screen.getByRole("button", { name: "Find by pressing the keys" }));
    type({ key: "p", code: "KeyP", ctrlKey: true });
    expect(rows()).toEqual(["First probe"]);
    expect(first).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "Stop finding Ctrl+P" }));

    fireEvent.click(screen.getByRole("button", { name: "Changed" }));
    expect(screen.getByText("You haven’t changed any shortcuts")).toBeVisible();
    act(() => preferences.setKeys({ "test.first": [{ key: "F8" }] }));
    expect(rows()).toEqual(["First probe"]);
    fireEvent.click(screen.getByRole("button", { name: "Reset all" }));
    expect(tip()).toBe("Ctrl+P");
  });
});
