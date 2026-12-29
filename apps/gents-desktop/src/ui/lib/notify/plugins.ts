import { toast } from "sonner";
import type { UxNotifyCaller, UxNotifyOutcome } from "@/ui/contrib/plugin";
import { flag, pluginNotifyOn, preferences } from "@/ui/preferences";
import {
  inNativeShell,
  pluginWindowLabel,
  windowLabel,
  windowOpen,
} from "@/lib/nativeShell";
import { isPluginSubpath, linkRoute } from "@/ui/lib/links";
import type { Route } from "@/ui/lib/router";
import {
  createPacer,
  listed,
  paceDefaults,
  type PaceDeps,
  type Source,
  type Told,
} from "./pace";
import { notifyPlatform, systemBlocked, systemBlocks, type Notice } from "./platform";

export const NOTIFY_TITLE_MAX = 80;
export const NOTIFY_BODY_MAX = 160;
/** how many notifications one plugin may show in the app within
    `NOTIFY_RATE_WINDOW`; the system's are paced instead */
export const NOTIFY_RATE_COUNT = 5;
export const NOTIFY_RATE_WINDOW = 60_000;

export type PluginNotifyDeps = PaceDeps & {
  /** the experimental feature Notifications from packs */
  enabled: () => boolean;
  /** this window is the one that tells for the plugin: every window runs its
      own copy of each plugin, so exactly one speaks for it, its own window
      while that's open and the main window otherwise */
  speaks: (caller: UxNotifyCaller) => boolean | Promise<boolean>;
  switchedOn: (key: string, kind: string) => boolean;
  blocked: () => Promise<boolean>;
  /** in the app, while its window is in front */
  show: (notice: Notice, open: () => void) => void;
  /** offers in the app to turn a kind that's off on */
  offerKind: (
    caller: UxNotifyCaller,
    kind: { kind: string; label: string },
    blocked: boolean,
  ) => void;
};

/** The app's own, with `node` the view's node. */
export const pluginNotifyDefaults = (node: () => string | null): PluginNotifyDeps => ({
  ...paceDefaults(node),
  enabled: () => flag("pack-notifications"),
  speaks: ({ id }) => !inNativeShell() || speaksHere(id, windowLabel(), windowOpen),
  switchedOn: pluginNotifyOn,
  blocked: () => systemBlocks(notifyPlatform).catch(() => false),
  show: (notice, open) =>
    void toast(notice.title, {
      description: notice.body,
      action: { label: "Open", onClick: open },
    }),
  offerKind: (caller, declared, blocked) => {
    const { title, description } = turnOnOffer(caller, declared, blocked);
    void toast(title, {
      id: `notify-offer:${caller.key}:${declared.kind}`,
      description,
      action: {
        label: "Turn on",
        onClick: () => preferences.setPluginNotify(caller.key, declared.kind, true),
      },
    });
  },
});

export function turnOnOffer(
  caller: UxNotifyCaller,
  { label }: { label: string },
  blocked: boolean,
): { title: string; description: string } {
  const off = "These are off until you turn them on.";
  return {
    title: `${sender(caller)} wants to notify you about “${label}”`,
    description: blocked ? `${off} ${systemBlocked()}` : off,
  };
}

/** Whether the window labelled `here` speaks for plugin `pluginId`: its own
    window does while that's open, and the main window otherwise, so one
    event every window's copy reacts to is told once. */
export async function speaksHere(
  pluginId: string,
  here: string,
  isOpen: (label: string) => Promise<boolean>,
): Promise<boolean> {
  const own = pluginWindowLabel(pluginId);
  return here === own || (here === "main" && !(await isOpen(own)));
}

/* one line of plain text: what a notification shows, nothing it could
   format or hide */
const oneLine = (value: string) =>
  value
    .replace(/[\p{Cc}\p{Zl}\p{Zp}]/gu, " ")
    .replace(/\s+/g, " ")
    .trim();

const sender = (caller: UxNotifyCaller) => oneLine(caller.pack ?? caller.name);

/** how many of one plugin's notices a summary keeps while held; the
    earlier ones are only counted */
export const NOTIFY_HELD_MAX = 20;

/** A plugin's notice, as its pacer holds it. */
type PackNotice = {
  /** this notice alone among the plugin's */
  n: number;
  /** the plugin's switches' key, its notices' place in the system's list */
  key: string;
  pluginId: string;
  sender: string;
  line: string;
  detail: string;
  to: Route;
  /** earlier notices of the plugin that were held and let go, counted here */
  earlier: number;
};

/** Where a plugin's notices take one another's place in the system's list,
    the same in every window and after a reload: the key's 64-bit FNV-1a,
    since a notice id is letters, digits, dashes and underscores, up to 64. */
export function packPlace(key: string) {
  let hash = 0xcbf29ce484222325n;
  for (const byte of new TextEncoder().encode(key))
    hash = ((hash ^ BigInt(byte)) * 0x100000001b3n) & 0xffffffffffffffffn;
  return `pack-${hash.toString(16).padStart(16, "0")}`;
}

const byKey = (notices: readonly PackNotice[]) => {
  const groups = new Map<string, PackNotice[]>();
  for (const n of notices) groups.set(n.key, [...(groups.get(n.key) ?? []), n]);
  return [...groups.values()];
};

const counted = (group: readonly PackNotice[]) =>
  group.reduce((sum, n) => sum + 1 + n.earlier, 0);

/** A plugin's notices go at their own pace in the window, as the app's own
    do: the first at once, then what the plugin raised within the pace as
    one summary that takes the place of its last. */
function packSource(deps: Pick<PluginNotifyDeps, "show" | "open">): Source<PackNotice> {
  const noticesFor = (notices: readonly PackNotice[]) =>
    byKey(notices).map((group): Told => {
      const { key, sender, pluginId, line, detail, to } = group[0]!;
      const total = counted(group);
      if (total === 1) {
        const title = `${sender}: ${line}`;
        return {
          title,
          ...(detail ? { body: detail } : {}),
          said: title,
          to,
          many: false,
          replaces: packPlace(key),
        };
      }
      const title = `${sender}: ${total} notifications`;
      return {
        title,
        body: listed(
          group.map((n) => n.line),
          total,
        ),
        said: title,
        to:
          total === group.length &&
          to.name === "plugin" &&
          group.every(
            (n) =>
              n.to.name === "plugin" &&
              n.to.pluginId === pluginId &&
              n.to.path === to.path,
          )
            ? to
            : { name: "plugin", pluginId },
        many: true,
        replaces: packPlace(key),
      };
    });
  return {
    noticesFor,
    urgent: () => false,
    once: (n) => String(n.n),
    stillDue: () => true,
    /* the window in front shows a plugin's notice itself, a plugin's own
       window too */
    pages: true,
    hold: (held) =>
      byKey(held).flatMap((group) => {
        if (group.length <= NOTIFY_HELD_MAX) return group;
        const kept = group.slice(-NOTIFY_HELD_MAX);
        const earlier = counted(group.slice(0, -NOTIFY_HELD_MAX));
        return [{ ...kept[0]!, earlier: kept[0]!.earlier + earlier }, ...kept.slice(1)];
      }),
    /* the plugin heard its notice was sent: what was still held is said in
       the app once the person is back */
    back: (held) => {
      for (const notice of noticesFor(held))
        deps.show(
          { title: notice.title, ...(notice.body ? { body: notice.body } : {}) },
          () => deps.open(notice.to),
        );
    },
  };
}

const refuser =
  (caller: UxNotifyCaller) =>
  (why: string): never => {
    throw new Error(`${caller.id}: ctx.notify: ${why}`);
  };

export function createPluginNotifier(deps: PluginNotifyDeps) {
  const shown = new Map<string, number[]>();
  /* a kind that's off is offered once while the app runs, not on every try */
  const offered = new Set<string>();
  const source = packSource(deps);
  const pacer = createPacer(deps, source);
  let raised = 0;
  const showHere = (caller: UxNotifyCaller, notice: PackNotice) => {
    const refuse = refuser(caller);
    const now = deps.now();
    const recent = (shown.get(caller.key) ?? []).filter(
      (at) => now - at < NOTIFY_RATE_WINDOW,
    );
    if (recent.length >= NOTIFY_RATE_COUNT)
      refuse(`at most ${NOTIFY_RATE_COUNT} notifications a minute`);
    shown.set(caller.key, [...recent, now]);
    deps.show(
      {
        title: `${notice.sender}: ${notice.line}`,
        ...(notice.detail ? { body: notice.detail } : {}),
      },
      () => deps.open(notice.to),
    );
    return { status: "sent", via: "app" } as const;
  };
  return async (caller: UxNotifyCaller, request: unknown): Promise<UxNotifyOutcome> => {
    const refuse = refuser(caller);
    if (!deps.enabled())
      refuse(
        "notifications from packs are off; the person turns them on under Experimental features",
      );
    if (typeof request !== "object" || request === null || Array.isArray(request))
      refuse("pass { kind, title, body?, target? }");
    const { kind, title, body, target } = request as Record<string, unknown>;
    const declared = caller.kinds.find((k) => k.kind === kind);
    if (!declared)
      refuse(
        `kind ${JSON.stringify(kind)} is not declared (declared: ${caller.kinds.map((k) => k.kind).join(", ") || "none"})`,
      );
    const speaks = await deps.speaks(caller);
    if (!deps.switchedOn(caller.key, declared!.kind)) {
      const once = `${caller.key} ${declared!.kind}`;
      if (speaks && !offered.has(once)) {
        offered.add(once);
        deps.offerKind(caller, declared!, await deps.blocked());
      }
      refuse(
        `"${declared!.label}" notifications are off; the app has offered to turn them on`,
      );
    }
    const line = typeof title === "string" ? oneLine(title) : "";
    if (!line || line.length > NOTIFY_TITLE_MAX)
      refuse(`title must be text of 1 to ${NOTIFY_TITLE_MAX} characters`);
    if (body !== undefined && typeof body !== "string")
      refuse("body must be text when given");
    const detail = typeof body === "string" ? oneLine(body) : "";
    if (detail.length > NOTIFY_BODY_MAX)
      refuse(`body must be at most ${NOTIFY_BODY_MAX} characters`);
    if (
      target !== undefined &&
      (typeof target !== "string" || !isPluginSubpath(target))
    )
      refuse(
        "target must be a place within the plugin's own page, as path segments (`items/42`)",
      );
    const notice: PackNotice = {
      n: (raised += 1),
      key: caller.key,
      pluginId: caller.id,
      sender: sender(caller),
      line,
      detail,
      to: linkRoute({
        kind: "plugin",
        pluginId: caller.id,
        ...(typeof target === "string" ? { path: target } : {}),
      }),
      earlier: 0,
    };
    /* in front, the window the person is looking at shows it, whichever
       speaks for the plugin */
    if (deps.focused()) return showHere(caller, notice);
    const due = await pacer.due(speaks);
    /* the person may have come back while the permission was read */
    if (deps.focused()) return showHere(caller, notice);
    if (due === "tell") {
      pacer.tell([notice]);
      return { status: "sent", via: "system" };
    }
    if (due === "offer") pacer.missed([notice]);
    return { status: "blocked" };
  };
}
