import { waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

import { recentDefault, restoreListViews } from "../src/ui/app/listViews";
import { emptyFilter } from "../src/ui/lib/session-filter";
import {
  applyChosenAppearance,
  followOtherWindows,
  resetPreferences,
  restorePreferences,
  zoomLevel,
  type Preferences,
} from "../src/ui/preferences";
import { onZoomKeys, stepZoom, zoomKey } from "../src/ui/lib/zoom";

const defaults: Preferences = {
  theme: "light",
  contrast: "system",
  reduceMotion: "system",
  codeThemes: { light: "pierre-light", dark: "pierre-dark" },
  codeSize: 12,
  wrapCode: false,
  chatWidth: "standard",
  timeFormat: "system",
  nav: "hover",
  navHidden: false,
  navCollapsed: "hover",
  navWidth: 304,
  zoom: 1,
  sentTurn: "follow",
  followUp: "steer",
  sendKey: "enter",
  spelling: true,
  keepAwake: false,
  pinnedSessions: [],
  flags: {},
  navLayout: { order: [], shown: {} },
  openOn: null,
  hiddenNodes: [],
  hiddenAgents: [],
  notify: { finished: true, failed: true, question: true, mailbox: true },
  notifyMinSeconds: 0,
  notifyOffered: false,
  pluginNotify: [],
  starterPacksDismissed: [],
  thingsToTrySeen: [],
  keyTips: true,
  keyTipsSeen: {},
  keys: {},
};

describe("preferences read back from storage", () => {
  it("keeps the node to open on and what is hidden, dropping what isn't a string", () => {
    const back = restorePreferences(
      {
        openOn: "did:key:vega",
        hiddenNodes: ["did:key:juno", 3],
        hiddenAgents: ["did:key:vega ops"],
      },
      defaults,
    );
    expect(back.openOn).toBe("did:key:vega");
    expect(back.hiddenNodes).toEqual(["did:key:juno"]);
    expect(back.hiddenAgents).toEqual(["did:key:vega ops"]);
    expect(restorePreferences({ openOn: 7, hiddenNodes: "x" }, defaults)).toMatchObject(
      {
        openOn: null,
        hiddenNodes: [],
      },
    );
  });

  it("keeps how often a key tip was shown, or that its key was used, and nothing else", () => {
    const saved = { search: 2, "node.switch": "used", a: -1, b: "x", c: null };
    expect(restorePreferences({ keyTipsSeen: saved }, defaults).keyTipsSeen).toEqual({
      search: 2,
      "node.switch": "used",
    });
    expect(restorePreferences({ keyTipsSeen: 3 }, defaults).keyTipsSeen).toEqual({});
  });

  it("keeps the defaults for values that are not preferences", () => {
    expect(restorePreferences({ theme: "sepia", nav: 3 }, defaults)).toEqual(defaults);
    expect(restorePreferences(null, defaults)).toEqual(defaults);
    expect(restorePreferences({ theme: "dark", nav: "collapsed" }, defaults)).toEqual({
      theme: "dark",
      contrast: "system",
      reduceMotion: "system",
      codeThemes: { light: "pierre-light", dark: "pierre-dark" },
      codeSize: 12,
      wrapCode: false,
      chatWidth: "standard",
      timeFormat: "system",
      nav: "collapsed",
      navHidden: false,
      navCollapsed: "hover",
      navWidth: 304,
      zoom: 1,
      sentTurn: "follow",
      followUp: "steer",
      sendKey: "enter",
      spelling: true,
      keepAwake: false,
      pinnedSessions: [],
      flags: {},
      navLayout: { order: [], shown: {} },
      openOn: null,
      hiddenNodes: [],
      hiddenAgents: [],
      notify: { finished: true, failed: true, question: true, mailbox: true },
      notifyMinSeconds: 0,
      notifyOffered: false,
      pluginNotify: [],
      starterPacksDismissed: [],
      thingsToTrySeen: [],
      keyTips: true,
      keyTipsSeen: {},
      keys: {},
    });
    expect(restorePreferences({ sentTurn: "anchor" }, defaults).sentTurn).toBe(
      "anchor",
    );
    expect(restorePreferences({ sentTurn: "top" }, defaults).sentTurn).toBe("follow");
    expect(restorePreferences({ followUp: "queue" }, defaults).followUp).toBe("queue");
    expect(restorePreferences({ followUp: "later" }, defaults).followUp).toBe("steer");
    const chosen = {
      sendKey: "mod",
      spelling: false,
      keepAwake: true,
      chatWidth: "wide",
      timeFormat: "24",
      wrapCode: true,
    };
    expect(restorePreferences(chosen, defaults)).toMatchObject(chosen);
    expect(
      restorePreferences(
        {
          sendKey: "tab",
          spelling: 1,
          keepAwake: "on",
          chatWidth: 900,
          timeFormat: 24,
          wrapCode: null,
        },
        defaults,
      ),
    ).toEqual(defaults);
    expect(restorePreferences({ notifyOffered: true }, defaults).notifyOffered).toBe(
      true,
    );
    expect(restorePreferences({ notifyOffered: "yes" }, defaults).notifyOffered).toBe(
      false,
    );
  });

  it("keeps a hidden sidebar, and a width only within the sidebar's range", () => {
    expect(restorePreferences({ navHidden: true }, defaults).navHidden).toBe(true);
    expect(restorePreferences({ navHidden: "yes" }, defaults).navHidden).toBe(false);
    expect(restorePreferences({ navWidth: 360.4 }, defaults).navWidth).toBe(360);
    expect(restorePreferences({ navWidth: 120 }, defaults).navWidth).toBe(304);
    expect(restorePreferences({ navWidth: 900 }, defaults).navWidth).toBe(304);
  });

  it("keeps the pinned sessions' keys, and only those", () => {
    expect(
      restorePreferences({ pinnedSessions: ["a", 3, null, "b"] }, defaults)
        .pinnedSessions,
    ).toEqual(["a", "b"]);
    expect(
      restorePreferences({ pinnedSessions: "a" }, defaults).pinnedSessions,
    ).toEqual([]);
  });

  it("keeps reduce motion and contrast only as one of their choices, following the system otherwise", () => {
    expect(restorePreferences({ reduceMotion: "always" }, defaults).reduceMotion).toBe(
      "always",
    );
    expect(restorePreferences({ reduceMotion: "never" }, defaults).reduceMotion).toBe(
      "system",
    );
    expect(restorePreferences({}, defaults).reduceMotion).toBe("system");
    expect(restorePreferences({ contrast: "more" }, defaults).contrast).toBe("more");
    expect(restorePreferences({ contrast: "less" }, defaults).contrast).toBe("system");
  });

  it("keeps the shortest finished turn told only when it is one of the choices, Off otherwise", () => {
    const saved = JSON.parse(JSON.stringify({ ...defaults, notifyMinSeconds: 300 }));
    expect(restorePreferences(saved, defaults).notifyMinSeconds).toBe(300);
    expect(
      restorePreferences({ notifyMinSeconds: 60 }, defaults).notifyMinSeconds,
    ).toBe(60);
    expect(
      restorePreferences({ notifyMinSeconds: 45 }, defaults).notifyMinSeconds,
    ).toBe(0);
    expect(
      restorePreferences({ notifyMinSeconds: "30" }, defaults).notifyMinSeconds,
    ).toBe(0);
  });

  it("keeps a zoom only when it is one of the steps", () => {
    expect(restorePreferences({ zoom: 1.25 }, defaults).zoom).toBe(1.25);
    expect(restorePreferences({ zoom: 7 }, defaults).zoom).toBe(1);
    expect(restorePreferences({ zoom: "1.25" }, defaults).zoom).toBe(1);
  });
});

describe("zooming", () => {
  it("steps up and down through the browser's steps, and resets to actual size", () => {
    expect(stepZoom(1, "in")).toBe(1.1);
    expect(stepZoom(1, "out")).toBe(0.9);
    expect(stepZoom(2, "in")).toBe(2);
    expect(stepZoom(0.67, "out")).toBe(0.67);
    expect(stepZoom(1.5, "reset")).toBe(1);
  });

  it("takes Ctrl with =, +, − and 0 where no menu carries the keys", () => {
    const key = (key: string, mods: Partial<KeyboardEvent> = {}) =>
      zoomKey({ key, ctrlKey: true, metaKey: false, altKey: false, ...mods });
    expect([key("="), key("+"), key("-"), key("0")]).toEqual([
      "in",
      "in",
      "out",
      "reset",
    ]);
    expect(key("=", { ctrlKey: false })).toBeNull();
    expect(key("=", { altKey: true })).toBeNull();
    expect(key("1")).toBeNull();

    const steps: string[] = [];
    const stop = onZoomKeys(window, (action) => steps.push(action));
    const press = new KeyboardEvent("keydown", {
      key: "=",
      ctrlKey: true,
      cancelable: true,
    });
    document.body.dispatchEvent(press);
    document.body.dispatchEvent(
      new KeyboardEvent("keydown", { key: "a", ctrlKey: true }),
    );
    stop();
    document.body.dispatchEvent(
      new KeyboardEvent("keydown", { key: "0", ctrlKey: true }),
    );
    expect(steps).toEqual(["in"]);
    expect(press.defaultPrevented).toBe(true);
  });
});

describe("another window's preferences", () => {
  it("are read back when that window saves them, and its theme and motion are shown", async () => {
    const values = new Map<string, string>();
    vi.stubGlobal("localStorage", {
      getItem: (key: string) => values.get(key) ?? null,
      setItem: (key: string, value: string) => values.set(key, value),
      removeItem: (key: string) => values.delete(key),
    });
    const stop = followOtherWindows();
    localStorage.setItem(
      "gents-preferences",
      JSON.stringify({
        state: { theme: "dark", reduceMotion: "always", nav: "hover", zoom: 1.25 },
        version: 1,
      }),
    );
    window.dispatchEvent(new StorageEvent("storage", { key: "gents-preferences" }));
    await waitFor(() => expect(document.documentElement.dataset.theme).toBe("dark"));
    expect(document.documentElement.dataset.reduceMotion).toBe("");
    expect(zoomLevel()).toBe(1.25);
    stop();
    resetPreferences();
    applyChosenAppearance();
    vi.unstubAllGlobals();
  });
});

describe("list views read back from storage", () => {
  it("drops a session state or source this build does not offer", () => {
    const restored = restoreListViews({
      sessionFilter: {
        states: ["held", "live"],
        sources: ["robot", "task"],
        agents: [],
      },
    });
    expect(restored.sessionFilter).toEqual({
      states: ["working", "waiting"],
      sources: ["task"],
      agents: [],
    });
  });

  it("discards obsolete per-list node picks and mailbox kinds, keeping the mailbox tab", () => {
    expect(
      restoreListViews({
        sessionNodes: ["a"],
        mailboxNodes: ["b"],
        mailboxKinds: ["failed", 1],
        mailboxTab: "wrong",
        mailboxOpen: { nodeDid: null, itemId: "kept", at: 0, where: "/mailbox" },
        mailboxQuery: "kept",
      }),
    ).toEqual({
      sessionFilter: emptyFilter,
      recentFilter: recentDefault,
      mailboxTab: "wrong",
      mailboxOpen: null,
      mailboxQuery: null,
    });
  });

  it("restores an unknown mailbox tab as all of it", () => {
    expect(restoreListViews({ mailboxTab: "someday" }).mailboxTab).toBe("all");
  });
});
