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
  withdrawNotifications,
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

/** What the system did with one notice. */
export type Shown = { reportsClick?: boolean; withdraw?: () => Promise<void> };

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
      `onClick` although the platform's usually do. `withdraw`, where the
      platform can, removes this notice from the system's list if it is
      still there, and forgets its click. */
  show(notice: Notice): Promise<void | Shown>;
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
  /* by id, the click of the notice the system last took there, which is
     the one it shows while later posts settle */
  const shown = new Map<string, (window?: string) => void>();
  let listening: Promise<unknown> | null = null;
  const keep = (
    map: Map<string, (window?: string) => void>,
    id: string,
    onClick: ((window?: string) => void) | undefined,
  ) => {
    map.delete(id);
    if (!onClick) return;
    map.set(id, onClick);
    for (const old of map.keys()) {
      if (map.size <= CLICKS_KEPT) break;
      map.delete(old);
    }
  };
  const put = (id: string, onClick: ((window?: string) => void) | undefined) =>
    keep(clicks, id, onClick);
  return {
    /** waits on `onClick` under a new id, or under `replaces` in place of
        the click last waited on there, once the view is listening */
    async expect(
      onClick: ((window?: string) => void) | undefined,
      replaces?: string,
    ): Promise<{ id: string }> {
      listening ??= listen(({ id, window }) => {
        const clicked = clicks.get(id);
        clicks.delete(id);
        shown.delete(id);
        clicked?.(window);
      });
      await listening;
      const id = replaces ?? crypto.randomUUID();
      put(id, onClick);
      return { id };
    },
    /** the system took the post under `id` that waits on `own`: it is what
        shows there now, and where it reports no click, nothing waits on one
        unless a later post put its own there */
    took(
      id: string,
      own: ((window?: string) => void) | undefined,
      reportsClick: boolean,
    ) {
      keep(shown, id, reportsClick ? own : undefined);
      if (!reportsClick && clicks.get(id) === own) clicks.delete(id);
    },
    /** a post under `id` that waits on `own` failed: `id` waits again on the
        click of the notice the system still shows there, while no later post
        put its own there */
    restore(id: string, own: ((window?: string) => void) | undefined) {
      if (clicks.get(id) === own) put(id, shown.get(id));
    },
    forget(id: string) {
      clicks.delete(id);
      shown.delete(id);
    },
  };
}

/* how long the caller of a call to the shell waits for its answer */
export const CALL_HOLDS_ID = 30_000;

/** A call the shell did not answer within `CALL_HOLDS_ID`. It may still be
    made, so what its id shows is no longer known. */
export class Unanswered extends Error {
  constructor() {
    super("The system didn't answer in time");
  }
}

/* the caller hears the answer, or `Unanswered` once it waited this long,
   counted from when it asked */
const answered = <T>(call: Promise<T>) =>
  new Promise<T>((resolve, reject) => {
    const late = setTimeout(() => reject(new Unanswered()), CALL_HOLDS_ID);
    call.then(
      (value) => {
        clearTimeout(late);
        resolve(value);
      },
      (error: unknown) => {
        clearTimeout(late);
        reject(error);
      },
    );
  });

/** The macOS shell's notices, whose clicks this view hears and which it can
    withdraw. A post and a withdrawal under one id reach the shell one after
    another, in the order they were made, each once the shell answered the
    one before: a withdrawal of a notice another post then took the place of
    never removes that post (`tla/NoticeWithdrawal.tla`). No wait lets a call
    go early. A caller the shell does not answer within `CALL_HOLDS_ID`
    hears `Unanswered`, and the place moves to an id of its own, so a call
    left waiting holds only the id it was made under. */
export function macNotices(
  shell: {
    post: (notice: {
      title: string;
      body?: string;
      id: string;
    }) => Promise<{ reportsClick: boolean }>;
    withdraw: (ids: string[]) => Promise<void>;
  },
  clicks: Pick<
    ReturnType<typeof clickRouter>,
    "expect" | "took" | "restore" | "forget"
  >,
): NotifyPlatform["show"] {
  const queues = new Map<string, Promise<unknown>>();
  /* the id each place posts under, once a call under its own went
     unanswered */
  const moved = new Map<string, string>();
  let fresh = 0;
  const idOf = (place: string) => moved.get(place) ?? place;
  const inOrder = <T>(id: string, call: () => Promise<T>): Promise<T> => {
    const made = (queues.get(id) ?? Promise.resolve()).then(call);
    const settled = made.catch(() => {});
    queues.set(id, settled);
    void settled.then(() => {
      if (queues.get(id) === settled) queues.delete(id);
    });
    return answered(made);
  };
  /* a call left waiting holds its id; the place goes on under another */
  const moveOn = (place: string | undefined, id: string, error: unknown) => {
    if (error instanceof Unanswered && place !== undefined && idOf(place) === id)
      moved.set(place, `${place}-${(fresh += 1)}`);
  };
  return async ({ title, body, onClick, replaces }) => {
    const { id } = await clicks.expect(
      onClick,
      replaces === undefined ? undefined : idOf(replaces),
    );
    try {
      const posted = await inOrder(id, () => shell.post({ title, body, id }));
      clicks.took(id, onClick, posted.reportsClick);
      return {
        ...posted,
        withdraw: () => {
          clicks.forget(id);
          return inOrder(id, () => shell.withdraw([id])).catch((error: unknown) => {
            moveOn(replaces, id, error);
            throw error;
          });
        },
      };
    } catch (error) {
      moveOn(replaces, id, error);
      /* the notice it was to take the place of is still shown */
      clicks.restore(id, onClick);
      throw error;
    }
  };
}

const macShow = macNotices(
  /* the shell's calls are looked up when made, not as this module loads */
  {
    post: (notice) => postClickableNotification(notice),
    withdraw: (ids) => withdrawNotifications(ids),
  },
  clickRouter((heard) =>
    listenToWindow<NotificationClick>(NOTIFICATION_CLICKED_EVENT, heard),
  ),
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
  show: (notice) =>
    IS_MAC
      ? macShow(notice)
      : postNotification({ title: notice.title, body: notice.body }),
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
