/* Notifications from a pack's page: the kinds its module declares, the
   owner that decides whether one is told, the switches in Settings, and
   where a click leads. */
import { act, fireEvent, render, screen } from "@testing-library/react";
import { MemoryNavProvider, useNav, type Nav } from "@gents/shell";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { notifierKey } from "@/ui/contrib/activate";
import { loadRuntimeUxPlugin, retireRuntimeUxPlugin } from "@/ui/contrib/loader";
import { parseNotificationKinds } from "@/ui/contrib/notification-kinds";
import { installUxHost, type UxHost, type UxNotifyCaller } from "@/ui/contrib/plugin";
import {
  publishUxPlugin,
  resetUxPluginStore,
  uxPluginRecords,
} from "@/ui/contrib/plugins-store";
import { PLUGIN_PAGE_AREA } from "@/ui/contrib/types";
import { parseLink } from "@/ui/lib/links";
import {
  createPluginNotifier,
  NOTIFY_HELD_MAX,
  NOTIFY_RATE_COUNT,
  NOTIFY_RATE_WINDOW,
  packPlace,
  type PluginNotifyDeps,
  speaksHere,
  turnOnOffer,
} from "@/ui/lib/notify/plugins";
import { pluginWindowLabel } from "@/lib/nativeShell";
import {
  CALL_HOLDS_ID,
  clickRouter,
  macNotices,
  notifyPlatform,
  systemBlocked,
  Unanswered,
  type Notice,
  type NotifyPermission,
  type NotifyPlatform,
} from "@/ui/lib/notify/platform";
import { createTeller, PACE } from "@/ui/lib/notify/pace";
import {
  bindNav,
  navigate,
  openLink,
  parseRoute,
  pathFor,
  type Route,
} from "@/ui/lib/router";
import { preferences, resetPreferences } from "@/ui/preferences";
import { withFlags } from "./app-fixture";
import {
  installInProcessSandbox,
  settle,
  uninstallInProcessSandbox,
} from "./sandbox-fixture";

const BOARD: UxNotifyCaller = {
  id: "board",
  name: "Board",
  key: "acme/kit/board",
  kinds: [{ kind: "task-assigned", label: "Task assigned" }],
  pack: "acme/kit",
};

describe("the kinds a plugin's module declares", () => {
  it("takes plain kinds with a label, and none when absent", () => {
    expect(parseNotificationKinds(undefined)).toEqual({ kinds: [] });
    expect(
      parseNotificationKinds([
        {
          kind: "task-assigned",
          label: "  Task\nassigned ",
          description: "A task is yours.",
        },
      ]),
    ).toEqual({
      kinds: [
        {
          kind: "task-assigned",
          label: "Task assigned",
          description: "A task is yours.",
        },
      ],
    });
  });

  it("refuses a kind that isn't plain, twice declared, unlabelled or too many", () => {
    for (const bad of [
      "task",
      [{ kind: "Task", label: "x" }],
      [{ kind: "a:b", label: "x" }],
      [
        { kind: "a", label: "x" },
        { kind: "a", label: "y" },
      ],
      [{ kind: "a" }],
      [{ kind: "a", label: "x".repeat(61) }],
      [{ kind: "a", label: "x", description: "" }],
      Array.from({ length: 9 }, (_, i) => ({ kind: `k${i}`, label: "x" })),
    ])
      expect(parseNotificationKinds(bad), JSON.stringify(bad)).toHaveProperty("error");
  });
});

describe("the window that speaks for a plugin", () => {
  const open = (labels: string[]) => async (label: string) => labels.includes(label);

  it("names a plugin's own window as the shell does", () => {
    expect(pluginWindowLabel("a/b")).toBe("gents-plugin-612f62");
    expect(pluginWindowLabel("é")).toBe("gents-plugin-c3a9");
  });

  it("is the plugin's own window while it's open, and the main window otherwise", async () => {
    const own = pluginWindowLabel("board");
    expect(await speaksHere("board", "main", open([]))).toBe(true);
    expect(await speaksHere("board", "main", open([own]))).toBe(false);
    expect(await speaksHere("board", own, open([own]))).toBe(true);
    expect(await speaksHere("board", pluginWindowLabel("other"), open([own]))).toBe(
      false,
    );
    expect(await speaksHere("board", "gents-view-1", open([]))).toBe(false);
    expect(await speaksHere("other", "main", open([own]))).toBe(true);
  });
});

describe("what a plugin's notification switches are kept under", () => {
  it("is a pack plugin's listing, and a home plugin's door and id", () => {
    expect(notifierKey({ id: "board", door: "pack", pack: "acme/kit" })).toBe(
      "acme/kit/board",
    );
    expect(notifierKey({ id: "board", door: "dev" })).toBe("dev:board");
  });

  it("is a page document's node and id, so two nodes' pages of one id keep their own switches", () => {
    const on = (node: string) =>
      notifierKey({ id: "board", door: "document", scope: `${node}/board` });
    expect(on("did:key:a")).toBe("document:did:key:a/board");
    expect(on("did:key:b")).not.toBe(on("did:key:a"));
  });
});

describe("the owner of plugins' notifications", () => {
  let enabled: boolean;
  let speaks: boolean;
  let focused: boolean;
  let otherInFront: boolean;
  let permission: NotifyPermission;
  let offeredOnce: boolean;
  let switched: Set<string>;
  let now: number;
  let told: Notice[];
  let shownInApp: { notice: Notice; open: () => void }[];
  let opened: Route[];
  let offered: string[] = [];
  let offeredBlocked: boolean[] = [];
  let asked: string[] = [];
  let back: () => void;
  let deliveryError: Error | null = null;
  /* while holding, each permission read waits until the test answers it */
  let holding = false;
  let reads: (() => void)[] = [];

  /* what a told notice says, and where its click leads */
  const said = () =>
    told.map((n) => {
      const before = opened.length;
      n.onClick?.();
      const to = opened.splice(before)[0];
      return { title: n.title, ...(n.body ? { body: n.body } : {}), to };
    });

  const notifier = () =>
    createPluginNotifier({
      platform: {
        supported: true,
        permission: async () => {
          if (holding) await new Promise<void>((answer) => reads.push(answer));
          return permission;
        },
        request: async () => permission,
        show: async (notice) => {
          if (deliveryError) throw deliveryError;
          told.push(notice);
        },
        reportsClicks: true,
      },
      now: () => now,
      focused: () => focused,
      appInFront: async () => focused || otherInFront,
      open: (to) => void opened.push(to),
      offer: () => {},
      onFocus: (then) => {
        back = then;
        return () => {};
      },
      offered: () => offeredOnce,
      markOffered: () => void (offeredOnce = true),
      askOffer: (missed) => void asked.push(missed),
      failed: () => {},
      enabled: () => enabled,
      speaks: () => speaks,
      switchedOn: (key, kind) => switched.has(`${key} ${kind}`),
      blocked: async () => permission === "denied",
      show: (notice, open) => void shownInApp.push({ notice, open }),
      offerKind: (_caller, { kind }, isBlocked) => {
        offered.push(kind);
        offeredBlocked.push(isBlocked);
      },
    } satisfies PluginNotifyDeps);

  beforeEach(() => {
    vi.useFakeTimers();
    deliveryError = null;
    holding = false;
    reads = [];
    enabled = true;
    speaks = true;
    focused = false;
    otherInFront = false;
    permission = "granted";
    offeredOnce = false;
    switched = new Set(["acme/kit/board task-assigned"]);
    now = 0;
    told = [];
    shownInApp = [];
    opened = [];
    offered = [];
    offeredBlocked = [];
    asked = [];
    back = () => {};
  });
  afterEach(() => {
    vi.restoreAllMocks();
    vi.useRealTimers();
  });

  it("tells a switched-on kind, from its pack, with a click that opens the plugin's page", async () => {
    await notifier()(BOARD, {
      kind: "task-assigned",
      title: "Review\nthe notes",
      body: "Due Friday",
      target: "tasks/42",
    });
    await vi.advanceTimersByTimeAsync(0);
    expect(said()).toEqual([
      {
        title: "acme/kit: Review the notes",
        body: "Due Friday",
        to: { name: "plugin", pluginId: "board", path: "tasks/42" },
      },
    ]);
  });

  it("paces a pack's notices: the first at once, then the rest of the window as one summary in its place", async () => {
    const notify = notifier();
    for (const title of ["Ship the release", "Fix the build", "Write the notes"]) {
      await notify(BOARD, { kind: "task-assigned", title });
      await vi.advanceTimersByTimeAsync(0);
      now += 10_000;
    }
    expect(told.map((n) => n.title)).toEqual(["acme/kit: Ship the release"]);
    now = PACE;
    await vi.advanceTimersByTimeAsync(PACE);
    await vi.advanceTimersByTimeAsync(0);
    expect(said()).toEqual([
      {
        title: "acme/kit: Ship the release",
        to: { name: "plugin", pluginId: "board" },
      },
      {
        title: "acme/kit: 2 notifications",
        body: "Fix the build, Write the notes",
        to: { name: "plugin", pluginId: "board" },
      },
    ]);
    expect(told.map((n) => n.replaces)).toEqual([
      packPlace(BOARD.key),
      packPlace(BOARD.key),
    ]);
  });

  it.each([
    ["games/1", { name: "plugin", pluginId: "board", path: "games/1" }],
    ["games/2", { name: "plugin", pluginId: "board" }],
  ] as const)("routes a turn summary ending at %s", async (last, expected) => {
    const notify = notifier();
    for (const target of ["games/0", "games/1", last]) {
      await notify(BOARD, { kind: "task-assigned", title: "Your turn", target });
      await vi.advanceTimersByTimeAsync(0);
      now += 1000;
    }
    now = PACE;
    await vi.advanceTimersByTimeAsync(PACE);
    expect(said()).toHaveLength(2);
    expect(said()[1]!.to).toEqual(expected);
  });

  it("puts a plugin's notices in one place in the system's list, the same in every window and after a reload", async () => {
    const other = { ...BOARD, id: "other", key: "acme/kit/other" };
    switched.add("acme/kit/other task-assigned");
    await notifier()(BOARD, { kind: "task-assigned", title: "x" });
    const here = notifier();
    await here(other, { kind: "task-assigned", title: "y" });
    now += PACE;
    await here(BOARD, { kind: "task-assigned", title: "z" });
    await vi.advanceTimersByTimeAsync(0);
    const [first, otherPlace, again] = told.map((n) => n.replaces);
    expect(again).toBe(first);
    expect(otherPlace).not.toBe(first);
    const long = packPlace(`document:did:key:${"z".repeat(200)}/board`);
    for (const place of [first!, long]) expect(place).toMatch(/^[A-Za-z0-9_-]{1,64}$/);
    expect(packPlace("a")).toBe("pack-af63dc4c8601ec8c");
  });

  it("keeps a plugin's newest held notices, and counts the rest in the summary", async () => {
    const notify = notifier();
    for (let i = 0; i <= NOTIFY_HELD_MAX + 10; i += 1) {
      await notify(BOARD, { kind: "task-assigned", title: `t${i}`, target: "games/1" });
      now += 1000;
    }
    now = PACE;
    await vi.advanceTimersByTimeAsync(PACE);
    expect(said()[1]!.to).toEqual({ name: "plugin", pluginId: "board" });
    expect(told.map((n) => [n.title, n.body])).toEqual([
      ["acme/kit: t0", undefined],
      [
        `acme/kit: ${NOTIFY_HELD_MAX + 10} notifications`,
        `t11, t12, t13, and ${NOTIFY_HELD_MAX + 7} more`,
      ],
    ]);
  });

  it("shows it in the app when the person came back while the permission was read", async () => {
    holding = true;
    const asking = notifier()(BOARD, { kind: "task-assigned", title: "x" });
    await vi.advanceTimersByTimeAsync(0);
    focused = true;
    reads.forEach((answer) => answer());
    expect(await asking).toEqual({ status: "sent", via: "app" });
    expect(told).toEqual([]);
    expect(shownInApp.map((s) => s.notice)).toEqual([{ title: "acme/kit: x" }]);
  });

  it("says in the app what it held once the person is back", async () => {
    const notify = notifier();
    for (const title of ["Ship the release", "Fix the build", "Write the notes"]) {
      expect(await notify(BOARD, { kind: "task-assigned", title })).toEqual({
        status: "sent",
        via: "system",
      });
      now += 10_000;
    }
    focused = true;
    back();
    expect(shownInApp.map((s) => s.notice)).toEqual([
      { title: "acme/kit: 2 notifications", body: "Fix the build, Write the notes" },
    ]);
    shownInApp[0]!.open();
    expect(opened).toEqual([{ name: "plugin", pluginId: "board" }]);
    await vi.advanceTimersByTimeAsync(PACE);
    expect(told.map((n) => n.title)).toEqual(["acme/kit: Ship the release"]);
  });

  it("names a plugin outside a pack by its own name", async () => {
    const home: UxNotifyCaller = {
      id: "board",
      name: "Board",
      key: "home:board",
      kinds: BOARD.kinds,
    };
    switched.add("home:board task-assigned");
    await notifier()(home, { kind: "task-assigned", title: "x" });
    await vi.advanceTimersByTimeAsync(0);
    expect(told.map((n) => n.title)).toEqual(["Board: x"]);
  });

  it("refuses an undeclared kind", async () => {
    await expect(notifier()(BOARD, { kind: "deploy", title: "x" })).rejects.toThrow(
      'board: ctx.notify: kind "deploy" is not declared (declared: task-assigned)',
    );
    expect(told).toEqual([]);
  });

  it("refuses while the experimental feature is off", async () => {
    enabled = false;
    await expect(
      notifier()(BOARD, { kind: "task-assigned", title: "x" }),
    ).rejects.toThrow(/notifications from packs are off/);
    expect(told).toEqual([]);
  });

  it("tells and offers nothing from a window that doesn't speak for the plugin, or while another window is in front", async () => {
    speaks = false;
    const notify = notifier();
    const ask = () => notify(BOARD, { kind: "task-assigned", title: "x" });
    expect(await ask()).toEqual({ status: "blocked" });
    permission = "default";
    expect(await ask()).toEqual({ status: "blocked" });
    speaks = true;
    otherInFront = true;
    expect(await ask()).toEqual({ status: "blocked" });
    back();
    await vi.advanceTimersByTimeAsync(0);
    expect({ told, asked }).toEqual({ told: [], asked: [] });
  });

  it("before the system was asked, offers to turn notifications on once the person is back", async () => {
    permission = "default";
    const notify = notifier();
    expect(await notify(BOARD, { kind: "task-assigned", title: "x" })).toEqual({
      status: "blocked",
    });
    expect(asked).toEqual([]);
    back();
    await vi.advanceTimersByTimeAsync(0);
    expect(asked).toEqual(["acme/kit: x"]);
    expect(told).toEqual([]);
  });

  it("refuses a kind the person hasn't turned on, for this pack's plugin only, and offers it once from the window that speaks", async () => {
    switched = new Set();
    speaks = false;
    const notify = notifier();
    await expect(notify(BOARD, { kind: "task-assigned", title: "x" })).rejects.toThrow(
      /"Task assigned" notifications are off/,
    );
    expect(offered).toEqual([]);
    speaks = true;
    await expect(notify(BOARD, { kind: "task-assigned", title: "x" })).rejects.toThrow(
      /"Task assigned" notifications are off/,
    );
    await expect(notify(BOARD, { kind: "task-assigned", title: "y" })).rejects.toThrow(
      /are off/,
    );
    expect(offered).toEqual(["task-assigned"]);
    switched = new Set(["other/pack/board task-assigned"]);
    await expect(
      notifier()(BOARD, { kind: "task-assigned", title: "x" }),
    ).rejects.toThrow(/are off/);
    expect(told).toEqual([]);
  });

  it("refuses a target outside the plugin's own page", async () => {
    const notify = notifier();
    for (const target of [
      "../other",
      "/plugins/other",
      "gents://plugin/other",
      "https://example.com",
      "a/./b",
      "a//b",
      "a?b=1",
      "a#b",
      7,
      "x".repeat(201),
    ])
      await expect(
        notify(BOARD, { kind: "task-assigned", title: "x", target }),
        String(target),
      ).rejects.toThrow(/target must be a place within the plugin's own page/);
    expect(told).toEqual([]);
  });

  it("refuses a malformed request and text past the limits", async () => {
    const notify = notifier();
    for (const request of [
      null,
      "hello",
      [],
      { kind: "task-assigned" },
      { kind: "task-assigned", title: " \n " },
      { kind: "task-assigned", title: "x".repeat(81) },
      { kind: "task-assigned", title: "x", body: 3 },
      { kind: "task-assigned", title: "x", body: "y".repeat(161) },
    ])
      await expect(notify(BOARD, request), JSON.stringify(request)).rejects.toThrow(
        /ctx\.notify/,
      );
    expect(told).toEqual([]);
  });

  it("holds each plugin to its rate in the app, and lets it speak again once a minute has passed", async () => {
    focused = true;
    const notify = notifier();
    const ask = () => notify(BOARD, { kind: "task-assigned", title: "x" });
    for (let i = 0; i < NOTIFY_RATE_COUNT; i += 1) await ask();
    await expect(ask()).rejects.toThrow(/at most 5 notifications a minute/);
    expect(shownInApp).toHaveLength(NOTIFY_RATE_COUNT);
    const other = { ...BOARD, key: "acme/kit/other" };
    switched.add("acme/kit/other task-assigned");
    await notify(other, { kind: "task-assigned", title: "y" });
    expect(shownInApp).toHaveLength(NOTIFY_RATE_COUNT + 1);
    now += NOTIFY_RATE_WINDOW;
    await ask();
    expect(shownInApp).toHaveLength(NOTIFY_RATE_COUNT + 2);
  });

  it("shows it in the app while the window is in front, whichever window speaks, with Open going to the page", async () => {
    focused = true;
    speaks = false;
    await notifier()(BOARD, { kind: "task-assigned", title: "x", target: "tasks/4" });
    expect(told).toEqual([]);
    expect(shownInApp.map((s) => s.notice)).toEqual([{ title: "acme/kit: x" }]);
    shownInApp[0]!.open();
    expect(opened).toEqual([{ name: "plugin", pluginId: "board", path: "tasks/4" }]);
  });

  it("resolves with where it went, and with the system's block instead of telling it", async () => {
    vi.spyOn(console, "warn").mockImplementation(() => {});
    const notify = notifier();
    const ask = () => notify(BOARD, { kind: "task-assigned", title: "x" });
    expect(await ask()).toEqual({ status: "sent", via: "system" });
    await vi.advanceTimersByTimeAsync(0);
    permission = "denied";
    expect(await ask()).toEqual({ status: "blocked" });
    expect(told).toHaveLength(1);
    /* in front, the app shows it itself, whatever the system says */
    focused = true;
    expect(await ask()).toEqual({ status: "sent", via: "app" });
    expect(shownInApp).toHaveLength(1);
  });

  it("says in its offer to turn a kind on when the system blocks notifications too", async () => {
    switched = new Set();
    permission = "denied";
    await expect(
      notifier()(BOARD, { kind: "task-assigned", title: "x" }),
    ).rejects.toThrow(/are off/);
    expect(offeredBlocked).toEqual([true]);
    const kind = BOARD.kinds[0]!;
    expect(turnOnOffer(BOARD, kind, false)).toEqual({
      title: "acme/kit wants to notify you about “Task assigned”",
      description: "These are off until you turn them on.",
    });
    expect(turnOnOffer(BOARD, kind, true).description).toBe(
      `These are off until you turn them on. ${systemBlocked()}`,
    );
  });
});

describe("a click on a notification", () => {
  const notice = {
    title: "Board: x",
    to: { name: "plugin", pluginId: "board" } as Route,
  };

  const teller = (platform: NotifyPlatform) => {
    const opened: Route[] = [];
    const openedIn: (string | undefined)[] = [];
    const offered: { title: string; open: () => void }[] = [];
    let back = () => {};
    const { tell } = createTeller({
      platform,
      now: () => 0,
      open: (to, window) => {
        opened.push(to);
        openedIn.push(window);
      },
      offer: (o, open) => void offered.push({ title: o.title, open }),
      onFocus: (then) => {
        back = then;
        return () => {};
      },
    });
    return { tell, opened, openedIn, offered, back: () => back() };
  };

  it("opens what it is about where the platform reports clicks, offering nothing", async () => {
    let shown: Notice | null = null;
    const t = teller({
      supported: true,
      permission: async () => "granted",
      request: async () => "granted",
      show: async (n) => void (shown = n),
      reportsClicks: true,
    });
    t.tell(notice);
    await settle();
    t.back();
    expect(t.offered).toEqual([]);
    (shown as Notice | null)?.onClick?.();
    expect(t.opened).toEqual([{ name: "plugin", pluginId: "board" }]);
  });

  it("falls back to offering it in the app when this one notice's click won't be heard", async () => {
    const t = teller({
      supported: true,
      permission: async () => "granted",
      request: async () => "granted",
      show: async () => ({ reportsClick: false }),
      reportsClicks: true,
    });
    t.tell(notice);
    await settle();
    t.back();
    expect(t.offered.map((o) => o.title)).toEqual(["Board: x"]);
    t.offered[0]!.open();
    expect(t.opened).toEqual([{ name: "plugin", pluginId: "board" }]);
  });

  it("opens what it is about in the view the shell brought forward", async () => {
    let heard: (click: { id: string; window?: string }) => void = () => {};
    const router = clickRouter(async (h) => {
      heard = h;
    });
    const t = teller({
      supported: true,
      permission: async () => "granted",
      request: async () => "granted",
      show: async (n) => {
        await router.expect(n.onClick, "finished");
      },
      reportsClicks: true,
    });
    t.tell(notice);
    await settle();
    heard({ id: "finished", window: "gents-view-2" });
    expect(t.opened).toEqual([{ name: "plugin", pluginId: "board" }]);
    expect(t.openedIn).toEqual(["gents-view-2"]);
  });

  it("routes only the latest click of notices posted in one another's place", async () => {
    let heard: (click: { id: string; window?: string }) => void = () => {};
    const router = clickRouter(async (h) => {
      heard = h;
    });
    const first = vi.fn();
    const second = vi.fn();
    const a = await router.expect(first, "finished");
    const b = await router.expect(second, "finished");
    expect(b.id).toBe(a.id);
    heard({ id: b.id });
    expect(second).toHaveBeenCalledTimes(1);
    expect(first).not.toHaveBeenCalled();
  });

  it("reaches the callback it was posted with once, by the id the shell reports", async () => {
    let heard: (click: { id: string; window?: string }) => void = () => {};
    const router = clickRouter(async (h) => {
      heard = h;
    });
    const first = vi.fn();
    const second = vi.fn();
    const { id: a } = await router.expect(first);
    const { id: b } = await router.expect(second);
    expect(a).not.toBe(b);
    heard({ id: b });
    heard({ id: b });
    heard({ id: "unknown" });
    expect(second).toHaveBeenCalledTimes(1);
    expect(first).not.toHaveBeenCalled();
    router.forget(a);
    heard({ id: a });
    expect(first).not.toHaveBeenCalled();
  });

  /* the macOS shell, its calls recorded; a withdrawal settles when the test
     says */
  const macShell = () => {
    const calls: string[] = [];
    const settling: (() => void)[] = [];
    const shell = {
      post: async ({ title, id }: { title: string; id: string }) => {
        calls.push(`post ${title} as ${id}`);
        return { reportsClick: true };
      },
      withdraw: (ids: string[]) => {
        calls.push(`withdraw ${ids.join(", ")}`);
        return new Promise<void>((settle) => settling.push(settle));
      },
    };
    return { shell, calls, release: () => settling.forEach((settle) => settle()) };
  };

  it("posts in a notice's place only once its withdrawal reached the shell", async () => {
    const { shell, calls, release } = macShell();
    const show = macNotices(
      shell,
      clickRouter(async () => {}),
    );
    const first = await show({ title: "first", replaces: "finished" });
    const withdrawing = first!.withdraw!();
    const second = show({ title: "second", replaces: "finished" });
    await settle();
    expect(calls).toEqual(["post first as finished", "withdraw finished"]);
    release();
    await withdrawing;
    await second;
    expect(calls).toEqual([
      "post first as finished",
      "withdraw finished",
      "post second as finished",
    ]);
  });

  /* the macOS shell, whose calls named in `stuck` wait until the test
     releases them */
  const stallingShell = (stuck: (call: string) => boolean) => {
    const calls: string[] = [];
    const held: (() => void)[] = [];
    const call = <T,>(name: string, value: T) => {
      calls.push(name);
      return stuck(name)
        ? new Promise<T>((answer) => held.push(() => answer(value)))
        : Promise.resolve(value);
    };
    return {
      calls,
      release: () => held.splice(0).forEach((answer) => answer()),
      shell: {
        post: ({ title, id }: { title: string; id: string }) =>
          call(`post ${title} as ${id}`, { reportsClick: true }),
        withdraw: (ids: string[]) => call(`withdraw ${ids.join(", ")}`, undefined),
      },
    };
  };

  it("never lets a call under an id go before the shell answered the one before, and moves the place on once one goes unanswered", async () => {
    vi.useFakeTimers();
    try {
      const { shell, calls, release } = stallingShell((c) =>
        c.startsWith("post stuck"),
      );
      const show = macNotices(
        shell,
        clickRouter(async () => {}),
      );
      const stuck = show({ title: "stuck", replaces: "finished" });
      const queued = show({ title: "queued", replaces: "finished" });
      const failed = Promise.all([
        expect(stuck).rejects.toBeInstanceOf(Unanswered),
        expect(queued).rejects.toBeInstanceOf(Unanswered),
      ]);
      await vi.advanceTimersByTimeAsync(CALL_HOLDS_ID);
      await failed;
      expect(calls).toEqual(["post stuck as finished"]);
      await show({ title: "next", replaces: "finished" });
      expect(calls).toEqual(["post stuck as finished", "post next as finished-1"]);
      /* the stuck post is answered at last; what waited behind it goes, under
         the id it was made under */
      release();
      await vi.advanceTimersByTimeAsync(0);
      expect(calls).toEqual([
        "post stuck as finished",
        "post next as finished-1",
        "post queued as finished",
      ]);
    } finally {
      vi.useRealTimers();
    }
  });

  it("never posts in a place behind a withdrawal the shell left unanswered", async () => {
    vi.useFakeTimers();
    try {
      const { shell, calls, release } = stallingShell((c) => c.startsWith("withdraw"));
      const show = macNotices(
        shell,
        clickRouter(async () => {}),
      );
      const first = await show({ title: "first", replaces: "finished" });
      const withdrawing = expect(first!.withdraw!()).rejects.toBeInstanceOf(Unanswered);
      await vi.advanceTimersByTimeAsync(CALL_HOLDS_ID);
      await withdrawing;
      await show({ title: "second", replaces: "finished" });
      release();
      await vi.advanceTimersByTimeAsync(0);
      expect(calls).toEqual([
        "post first as finished",
        "withdraw finished",
        "post second as finished-1",
      ]);
    } finally {
      vi.useRealTimers();
    }
  });

  it("keeps the click of the notice a refused post was to take the place of", async () => {
    let heard: (click: { id: string; window?: string }) => void = () => {};
    const kept = vi.fn();
    const lost = vi.fn();
    let refusing = false;
    const show = macNotices(
      {
        post: async () => {
          if (refusing) throw new Error("refused");
          return { reportsClick: true };
        },
        withdraw: async () => {},
      },
      clickRouter(async (h) => {
        heard = h;
      }),
    );
    await show({ title: "shown", onClick: kept, replaces: "finished" });
    refusing = true;
    await expect(
      show({ title: "refused", onClick: lost, replaces: "finished" }),
    ).rejects.toThrow("refused");
    heard({ id: "finished" });
    expect(kept).toHaveBeenCalledTimes(1);
    expect(lost).not.toHaveBeenCalled();
  });

  it("keeps the click of a later post in the place when an earlier one is refused", async () => {
    let heard: (click: { id: string; window?: string }) => void = () => {};
    const [first, refused, latest] = [vi.fn(), vi.fn(), vi.fn()];
    const show = macNotices(
      {
        post: async ({ title }) => {
          if (title === "refused") throw new Error("refused");
          return { reportsClick: true };
        },
        withdraw: async () => {},
      },
      clickRouter(async (h) => {
        heard = h;
      }),
    );
    await show({ title: "first", onClick: first, replaces: "finished" });
    const both = [
      show({ title: "refused", onClick: refused, replaces: "finished" }),
      show({ title: "latest", onClick: latest, replaces: "finished" }),
    ];
    await expect(both[0]).rejects.toThrow("refused");
    await both[1];
    heard({ id: "finished" });
    expect({ first: first.mock.calls, refused: refused.mock.calls }).toEqual({
      first: [],
      refused: [],
    });
    expect(latest).toHaveBeenCalledTimes(1);
  });

  it("gives the click back to the notice still shown when two posts in its place are refused", async () => {
    let heard: (click: { id: string; window?: string }) => void = () => {};
    const [shownClick, second, third] = [vi.fn(), vi.fn(), vi.fn()];
    const show = macNotices(
      {
        post: async ({ title }) => {
          if (title !== "shown") throw new Error("refused");
          return { reportsClick: true };
        },
        withdraw: async () => {},
      },
      clickRouter(async (h) => {
        heard = h;
      }),
    );
    await show({ title: "shown", onClick: shownClick, replaces: "finished" });
    const both = [
      show({ title: "second", onClick: second, replaces: "finished" }),
      show({ title: "third", onClick: third, replaces: "finished" }),
    ];
    await expect(both[0]).rejects.toThrow("refused");
    await expect(both[1]).rejects.toThrow("refused");
    heard({ id: "finished" });
    expect({ second: second.mock.calls, third: third.mock.calls }).toEqual({
      second: [],
      third: [],
    });
    expect(shownClick).toHaveBeenCalledTimes(1);
  });

  it("keeps a later post's click when an earlier post in the place reports none", async () => {
    let heard: (click: { id: string; window?: string }) => void = () => {};
    const [silent, latest] = [vi.fn(), vi.fn()];
    let answer: (posted: { reportsClick: boolean }) => void = () => {};
    const show = macNotices(
      {
        post: ({ title }) =>
          title === "silent"
            ? new Promise((resolve) => (answer = resolve))
            : Promise.resolve({ reportsClick: true }),
        withdraw: async () => {},
      },
      clickRouter(async (h) => {
        heard = h;
      }),
    );
    const first = show({ title: "silent", onClick: silent, replaces: "finished" });
    const second = show({ title: "latest", onClick: latest, replaces: "finished" });
    await settle();
    answer({ reportsClick: false });
    await first;
    await second;
    heard({ id: "finished" });
    expect(silent).not.toHaveBeenCalled();
    expect(latest).toHaveBeenCalledTimes(1);
  });

  it("forgets the click of a notice it withdrew", async () => {
    let heard: (click: { id: string; window?: string }) => void = () => {};
    const { shell, release } = macShell();
    const clicked = vi.fn();
    const show = macNotices(
      shell,
      clickRouter(async (h) => {
        heard = h;
      }),
    );
    const shown = await show({
      title: "Board: x",
      onClick: clicked,
      replaces: "board",
    });
    const withdrawing = shown!.withdraw!();
    await settle();
    release();
    await withdrawing;
    heard({ id: "board" });
    expect(clicked).not.toHaveBeenCalled();
  });
});

describe("a plugin's page as a place to go", () => {
  function mountNav() {
    let nav: Nav | null = null;
    function Bind() {
      nav = useNav();
      bindNav(nav);
      return null;
    }
    render(
      <MemoryNavProvider>
        <Bind />
      </MemoryNavProvider>,
    );
    return () => nav!;
  }
  afterEach(() => bindNav(null));

  it("is a link, optionally to a place within the page", () => {
    expect(parseLink("gents://plugin/board")).toEqual({
      kind: "plugin",
      pluginId: "board",
    });
    expect(parseLink("gents:plugin/board/tasks/42")).toEqual({
      kind: "plugin",
      pluginId: "board",
      path: "tasks/42",
    });
    for (const href of [
      "gents://plugin/",
      "gents://plugin/Board",
      "gents://plugin/board/../x",
      "gents://plugin/board/%2E%2E/x",
      "gents://plugin/board/a%2Fb",
    ])
      expect(parseLink(href), href).toBeNull();
  });

  it("keeps the place through the route's path", () => {
    const route: Route = { name: "plugin", pluginId: "board", path: "tasks/42" };
    expect(pathFor(route)).toBe("/plugins/board/tasks/42");
    expect(parseRoute(pathFor(route))).toEqual(route);
    expect(parseRoute("/plugins/board")).toEqual({ name: "plugin", pluginId: "board" });
  });

  it("is where a link goes, as a notification's click does", () => {
    const nav = mountNav();
    act(() => void openLink("gents://plugin/board/tasks/42"));
    expect(nav().route).toEqual({
      name: "plugin",
      pluginId: "board",
      path: "tasks/42",
    });
    act(() => navigate({ name: "plugin", pluginId: "board" }));
    expect(nav().route).toEqual({ name: "plugin", pluginId: "board" });
  });
});

describe("a plugin that notifies, in its frame", () => {
  const asked: { caller: UxNotifyCaller; request: unknown }[] = [];
  const host: UxHost = {
    shell: {
      route: () => ({ name: "sessions" }),
      navigate: () => {},
      deployments: () => [],
      selectedDeployment: () => null,
      selectedSessionId: () => null,
      send: async () => {},
    },
    os: {
      openExternal: async () => false,
      revealPath: async () => false,
      pickDirectory: async () => null,
    },
    notify: async (caller, request) => {
      asked.push({ caller, request });
      if ((request as { kind?: string }).kind !== "task-assigned")
        throw new Error("board: ctx.notify: not declared");
      return { status: "blocked" };
    },
  };

  const module = (notifications: string) => `
import { PLUGIN_PAGE_AREA } from '@gents/ux-sdk'
export default {
  id: 'board',
  name: 'Board',
  notifications: ${notifications},
  register(ctx) {
    ctx.register({ id: 'page', area: PLUGIN_PAGE_AREA, render: () => null })
    ctx.notify({ kind: 'task-assigned', title: 'New task', target: 'tasks/4' })
      .then((outcome) => ctx.storage.set('outcome', outcome))
      .then(() => ctx.notify({ kind: 'deploy', title: 'x' }))
      .then(() => ctx.storage.set('told', 'all'), (e) => ctx.storage.set('told', e.message))
  },
}`;

  const load = (source: string) =>
    loadRuntimeUxPlugin(
      { source },
      {
        origin: "acme/kit/board",
        expectId: "board",
        door: "pack",
        pack: "acme/kit",
        file: "/packs/acme/kit/ux/board/plugin.js",
        listing: "acme/kit/board",
        declared: { areas: [PLUGIN_PAGE_AREA], directives: [] },
      },
    );

  beforeEach(() => {
    asked.length = 0;
    installUxHost(host);
    resetUxPluginStore();
    installInProcessSandbox();
    vi.spyOn(console, "error").mockImplementation(() => {});
    vi.spyOn(console, "warn").mockImplementation(() => {});
  });
  afterEach(() => {
    for (const id of Object.keys(uxPluginRecords())) retireRuntimeUxPlugin(id);
    uninstallInProcessSandbox();
    vi.restoreAllMocks();
  });

  it("asks under its pack's listing with its declared kinds, and hears each outcome and refusal", async () => {
    expect(
      await load(module(`[{ kind: 'task-assigned', label: 'Task assigned' }]`)),
    ).toBe("board");
    await settle(12);
    expect(uxPluginRecords().board?.notifications).toEqual([
      { kind: "task-assigned", label: "Task assigned" },
    ]);
    expect(asked).toEqual([
      {
        caller: {
          id: "board",
          name: "Board",
          key: "acme/kit/board",
          kinds: [{ kind: "task-assigned", label: "Task assigned" }],
          pack: "acme/kit",
        },
        request: { kind: "task-assigned", title: "New task", target: "tasks/4" },
      },
      expect.objectContaining({ request: { kind: "deploy", title: "x" } }),
    ]);
    expect(window.localStorage.getItem("gents.ux.board.told")).toBe(
      '"board: ctx.notify: not declared"',
    );
    expect(window.localStorage.getItem("gents.ux.board.outcome")).toBe(
      '{"status":"blocked"}',
    );
  });

  it("fails to load with a malformed declaration, on its row", async () => {
    expect(await load(module(`[{ kind: 'Task', label: 'x' }]`))).toBeNull();
    expect(uxPluginRecords()["acme/kit/board"]).toMatchObject({
      status: "error",
      error: expect.stringContaining("notification kind"),
    });
    expect(asked).toEqual([]);
  });
});

describe("the switches for plugins' notifications", () => {
  const supported = notifyPlatform.supported;
  beforeEach(() => {
    resetUxPluginStore();
    publishUxPlugin({
      id: "board",
      name: "Board",
      door: "pack",
      pack: "acme/kit",
      status: "loaded",
      notifications: [
        {
          kind: "task-assigned",
          label: "Task assigned",
          description: "A task is yours.",
        },
      ],
    });
    publishUxPlugin({ id: "quiet", name: "Quiet", door: "pack", status: "loaded" });
    /* jsdom has no Notification API; these are a desktop's settings */
    notifyPlatform.supported = true;
  });
  afterEach(() => {
    notifyPlatform.supported = supported;
    resetUxPluginStore();
    act(() => resetPreferences());
  });

  it("list each declared kind, off until the person turns it on", async () => {
    withFlags({ "pack-notifications": true });
    const { NotificationsGroup } =
      await import("@/ui/screens/settings/NotificationsGroup");
    render(<NotificationsGroup />);
    const toggle = screen.getByRole("switch", { name: "Task assigned" });
    expect(toggle).not.toBeChecked();
    expect(screen.getByText("A task is yours.")).toBeInTheDocument();
    /* grouped under the plugin, with its pack beside the name */
    expect(screen.getByText("Board")).toBeInTheDocument();
    expect(screen.getByText("acme/kit")).toBeInTheDocument();
    expect(screen.queryByRole("switch", { name: /^Quiet/ })).toBeNull();
    fireEvent.click(toggle);
    expect(screen.getByRole("switch", { name: "Task assigned" })).toBeChecked();
    const { pluginNotifyOn } = await import("@/ui/preferences");
    expect(pluginNotifyOn("acme/kit/board", "task-assigned")).toBe(true);
    expect(pluginNotifyOn("other/kit/board", "task-assigned")).toBe(false);
    act(() => preferences.setPluginNotify("acme/kit/board", "task-assigned", false));
    expect(screen.getByRole("switch", { name: "Task assigned" })).not.toBeChecked();
  });

  it("say beside them when the system blocks the app's notifications", async () => {
    withFlags({ "pack-notifications": true });
    const { NotificationsGroup } =
      await import("@/ui/screens/settings/NotificationsGroup");
    const permission = vi
      .spyOn(notifyPlatform, "permission")
      .mockResolvedValue("denied");
    const view = render(<NotificationsGroup />);
    expect(await screen.findByText("Blocked by the system")).toBeInTheDocument();
    /* on the app's own row, and again beside the packs' kinds */
    expect(screen.getAllByText(systemBlocked())).toHaveLength(2);
    permission.mockResolvedValue("granted");
    fireEvent(window, new Event("focus"));
    await vi.waitFor(() =>
      expect(
        screen.getByRole("button", { name: "Send a test notification" }),
      ).toBeEnabled(),
    );
    expect(screen.queryByText("Blocked by the system")).toBeNull();
    view.unmount();
    vi.restoreAllMocks();
  });

  it("stay hidden until notifications from packs are on", async () => {
    const { NotificationsGroup } =
      await import("@/ui/screens/settings/NotificationsGroup");
    render(<NotificationsGroup />);
    expect(screen.getByRole("switch", { name: "Finished" })).toBeInTheDocument();
    expect(screen.queryByRole("switch", { name: "Task assigned" })).toBeNull();
  });
});
