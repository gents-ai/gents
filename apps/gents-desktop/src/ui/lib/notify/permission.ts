import type { NotifyPermission, NotifyPlatform } from "./platform";

/** What a notification that fell due in the background becomes: told
    through the system, offered in the app once the person is back, or
    dropped (`ClientShell.NotifyPermission.notifyDue`). Only the window
    that speaks for it tells or offers, and only while no window of the app
    is in front. */
export type Due = "tell" | "offer" | "drop";

export function notifyDue(
  supported: boolean,
  permission: NotifyPermission,
  offered: boolean,
  speaks: boolean,
  appInFront: boolean,
): Due {
  if (!speaks || appInFront) return "drop";
  if (!supported) return "drop";
  if (permission === "granted") return "tell";
  if (permission === "denied") return "drop";
  return offered ? "drop" : "offer";
}

/** Whether the app asks the system for permission now; only the person's
    Turn on does (`ClientShell.NotifyPermission.asksSystem`). */
export function asksSystem(
  supported: boolean,
  permission: NotifyPermission,
  turnOn: boolean,
): boolean {
  return supported && permission === "default" && turnOn;
}

/** The notice that says the app's notifications reach this device: Settings'
    test, and the answer to Turn on once the system allows them. */
export const showNotificationsOn = (platform: Pick<NotifyPlatform, "show">) =>
  platform.show({
    title: "Notifications are on",
    body: "The app tells you here when a session finishes or needs you.",
  });

/** The person pressed Turn on: asks the system where it hasn't answered yet,
    and settles with its answer. */
export async function turnOn(
  platform: Pick<NotifyPlatform, "supported" | "permission" | "request">,
): Promise<NotifyPermission> {
  const now = await platform.permission();
  return asksSystem(platform.supported, now, true) ? platform.request() : now;
}
