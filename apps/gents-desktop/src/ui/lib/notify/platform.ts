import {
  listenToWindow,
  NOTIFICATION_CLICKED_EVENT,
  type NotificationClick,
  macNotificationPermission,
  notificationsGranted,
  requestMacNotifications,
  postClickableNotification,
  postNotification,
  requestNotifications,
} from "../../../lib/nativeShell";
import { isMacTauriShell, isMobileTauriShell } from "../../../lib/shellPlatform";
import { IN_DESKTOP, IS_MAC } from "@/screens/shortcutKeys";

export type NotifyPermission = "granted" | "denied" | "default";

export const systemBlocked = () =>
  isMacTauriShell()
    ? "Notifications are turned off for Gents. To allow them, open System Settings, choose Notifications, then Gents, and turn on Allow notifications."
    : "Notifications are turned off for Gents. To allow them, turn them on for Gents in your system's notification settings.";

export type Notice = {
  title: string;
  body?: string;
  /** called when the notification is clicked, where the platform says so,
      with the view the click opens in where the shell chose another */
  onClick?: (window?: string) => void;
  /** where the platform can, this notice takes the place of the one this
      window showed last under the same key, and only its click is routed */
  replaces?: string;
};

/** The system's notifications: the desktop app's plugin, or the browser's
    Notification API, or nothing where neither exists or on a phone or
    tablet. */
export type NotifyPlatform = {
  /** whether this device shows the app's notifications at all */
  supported: boolean;
  permission(): Promise<NotifyPermission>;
  request(): Promise<NotifyPermission>;
  /** settles once the system took the notice, or fails with why it
      didn't; the system may still drop it after taking it (Focus, or
      notifications switched off for the app), and nothing reports that.
      `reportsClick: false` says this one notice's click won't reach
      `onClick` although the platform's usually do. */
  show(notice: Notice): Promise<void | { reportsClick: boolean }>;
  /** whether a click reaches `onClick`; where it doesn't, the click only
      brings the window forward */
  reportsClicks: boolean;
};

/* the notices whose click this view waits to hear about, by the id they
   were posted under; the oldest go first past the cap, since the system
   keeps a notice in Notification Center for as long as the person lets it */
const CLICKS_KEPT = 64;

export function clickRouter(
  listen: (heard: (click: NotificationClick) => void) => Promise<unknown>,
) {
  const clicks = new Map<string, (window?: string) => void>();
  let listening: Promise<unknown> | null = null;
  return {
    /** waits on `onClick` under a new id, or under `replaces` in place of
        the click last waited on there, once the view is listening */
    async expect(
      onClick: ((window?: string) => void) | undefined,
      replaces?: string,
    ): Promise<string> {
      listening ??= listen(({ id, window }) => {
        const clicked = clicks.get(id);
        clicks.delete(id);
        clicked?.(window);
      });
      await listening;
      const id = replaces ?? crypto.randomUUID();
      clicks.delete(id);
      if (onClick) {
        clicks.set(id, onClick);
        for (const old of clicks.keys()) {
          if (clicks.size <= CLICKS_KEPT) break;
          clicks.delete(old);
        }
      }
      return id;
    },
    forget(id: string) {
      clicks.delete(id);
    },
  };
}

const macClicks = clickRouter((heard) =>
  listenToWindow<NotificationClick>(NOTIFICATION_CLICKED_EVENT, heard),
);

const desktop: NotifyPlatform = {
  /* phones run this shell too, without a way to deliver notifications */
  get supported() {
    return !isMobileTauriShell();
  },
  async permission() {
    if (IS_MAC) return macNotificationPermission();
    return (await notificationsGranted()) ? "granted" : "default";
  },
  request: () => (IS_MAC ? requestMacNotifications() : requestNotifications()),
  show: async ({ title, body, onClick, replaces }) => {
    if (!IS_MAC) return postNotification({ title, body });
    const id = await macClicks.expect(onClick, replaces);
    try {
      const posted = await postClickableNotification({ title, body, id });
      if (!posted.reportsClick) macClicks.forget(id);
      return posted;
    } catch (error) {
      macClicks.forget(id);
      throw error;
    }
  },
  reportsClicks: IS_MAC,
};

const browser: NotifyPlatform = {
  supported: true,
  async permission() {
    return Notification.permission;
  },
  async request() {
    return Notification.requestPermission();
  },
  async show({ title, body, onClick, replaces }) {
    if (Notification.permission !== "granted")
      throw new Error("Notifications aren't allowed for this page");
    /* a browser shows a notice that takes a tag's place silently unless
       asked to alert again; the DOM typings lack the option */
    const options: NotificationOptions & { renotify?: boolean } = {
      body,
      tag: replaces,
      renotify: replaces !== undefined,
    };
    const shown = new Notification(title, options);
    shown.onclick = () => {
      window.focus();
      onClick?.();
      shown.close();
    };
  },
  reportsClicks: true,
};

const none: NotifyPlatform = {
  supported: false,
  async permission() {
    return "denied";
  },
  async request() {
    return "denied";
  },
  async show() {
    throw new Error("This build can't show notifications");
  },
  reportsClicks: false,
};

export const notifyPlatform: NotifyPlatform = IN_DESKTOP
  ? desktop
  : typeof Notification === "function"
    ? browser
    : none;

export async function systemBlocks(
  platform: Pick<NotifyPlatform, "permission"> = notifyPlatform,
): Promise<boolean> {
  return (await platform.permission()) === "denied";
}
