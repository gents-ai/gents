import { Profiler } from "react";
import { act, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BrowserSurface } from "../src/ui/screens/browser/BrowserSurface";
import { activeTab, newTab, open, selectTab } from "../src/ui/screens/browser/tabs";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(async () => undefined) }));
/* what the native side reports of its pages */
const shell = vi.hoisted(() => {
  const listeners = new Map<string, (event: { payload: unknown }) => void>();
  return {
    tell: (event: string, payload: unknown) => listeners.get(event)?.({ payload }),
    window: {
      label: "main",
      listen: async (event: string, heard: (event: { payload: unknown }) => void) => {
        listeners.set(event, heard);
        return () => listeners.delete(event);
      },
    },
  };
});
vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: () => shell.window }));
/* the page's hole is measured, which jsdom can't */
vi.mock("../src/ui/screens/browser/seeThrough", () => ({ seeThrough: () => () => {} }));

const NOTES = "https://notes.example/";
const DOCS = "https://docs.example/";
const address = () =>
  screen.getByRole<HTMLInputElement>("textbox", { name: "Address" });
const finish = (tab: string, url: string, title: string) =>
  act(() =>
    shell.tell("browser-state", {
      tab,
      url,
      title,
      loading: false,
      canGoBack: false,
      canGoForward: false,
    }),
  );

/* what `look` sees in each frame drawn while `change` happens */
function framesOf<T>(look: () => T) {
  const frames: T[] = [];
  render(
    <Profiler id="browser" onRender={() => frames.push(look())}>
      <BrowserSurface />
    </Profiler>,
  );
  return (change: () => void) => {
    frames.length = 0;
    act(change);
    return [...new Set(frames)];
  };
}

beforeEach(() => {
  (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
});
afterEach(() => {
  delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
});

describe("the browser panel", () => {
  it("shows a tab's address in the frame the tab is chosen, but not over one being typed", () => {
    const during = framesOf(() => address().value);
    const notes = activeTab().id;
    act(() => open(NOTES));
    act(() => newTab(DOCS));
    const docs = activeTab().id;
    expect(address()).toHaveValue(DOCS);
    expect(during(() => selectTab(notes))).toEqual([NOTES]);

    fireEvent.focus(address());
    fireEvent.change(address(), { target: { value: "half an addr" } });
    act(() => selectTab(docs));
    expect(address()).toHaveValue("half an addr");
    /* left without opening it, the field goes back to the page's own */
    expect(during(() => fireEvent.blur(address()))).toEqual([DOCS]);
  });

  it("lists a page that finished in another tab in the first frame of a new tab", () => {
    const listed = () => screen.queryByRole("button", { name: /^Finished behind/ });
    const during = framesOf(() => listed() !== null);
    act(() => newTab(NOTES));
    const behind = activeTab().id;
    act(() => newTab(DOCS));
    finish(behind, NOTES, "Finished behind");
    expect(during(() => newTab())).toEqual([true]);
  });
});
