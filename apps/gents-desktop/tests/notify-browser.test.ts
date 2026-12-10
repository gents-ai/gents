import { expect, it, vi } from "vitest";

it("alerts again when a browser notice takes a tag's place", async () => {
  const made: NotificationOptions[] = [];
  vi.stubGlobal(
    "Notification",
    class {
      static permission = "granted";
      onclick: (() => void) | null = null;
      constructor(_title: string, options: NotificationOptions) {
        made.push(options);
      }
      close() {}
    },
  );
  const { notifyPlatform } = await import("../src/ui/lib/notify/platform");
  await notifyPlatform.show({
    title: "Session finished",
    body: "Session a",
    replaces: "finished",
  });
  await notifyPlatform.show({ title: "Session failed", body: "Session b" });
  expect(made).toEqual([
    { body: "Session a", tag: "finished", renotify: true },
    { body: "Session b", renotify: false },
  ]);
  vi.unstubAllGlobals();
});
