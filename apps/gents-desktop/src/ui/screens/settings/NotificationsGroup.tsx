import { Fragment, useCallback, useEffect, useRef, useState } from "react";
import { Button } from "@gents/ui/components/button";
import {
  notifyPlatform,
  systemBlocked,
  type NotifyPermission,
} from "@/ui/lib/notify/platform";
import type { NotifyKind } from "@/ui/lib/notify/events";
import type { NotifyMinimum } from "@/ui/lib/notify/length";
import { showNotificationsOn, turnOn } from "@/ui/lib/notify/permission";
import { openNotificationSettings } from "@/lib/nativeShell";
import { isMacTauriShell } from "@/lib/shellPlatform";
import { errorText } from "@/lib/errorText";
import { notifierKey } from "@/ui/contrib/activate";
import { useUxPluginRecords, type UxPluginRecord } from "@/ui/contrib/plugins-store";
import {
  pluginNotifySwitch,
  preferences,
  useFlag,
  useNotifyKinds,
  useNotifyMinSeconds,
  usePluginNotify,
} from "@/ui/preferences";
import { ChoiceRow, SwitchRow } from "@/ui/screens/agent/editors";
import { Group, Row } from "@/ui/screens/agent/rows";

const KINDS: { kind: NotifyKind; label: string; description: string }[] = [
  { kind: "finished", label: "Finished", description: "A session finished its work." },
  {
    kind: "failed",
    label: "Failed",
    description: "A session, or a worker one of them started, failed.",
  },
  {
    kind: "question",
    label: "Needs your answer",
    description: "An agent asked you a question.",
  },
  {
    kind: "mailbox",
    label: "Mailbox items",
    description: "Something new arrived in the mailbox.",
  },
];

const MINIMUMS: { value: `${NotifyMinimum}`; label: string }[] = [
  { value: "0", label: "Off" },
  { value: "30", label: "30 s" },
  { value: "60", label: "1 min" },
  { value: "300", label: "5 min" },
];

const testSent = () =>
  isMacTauriShell()
    ? "Sent. If nothing appeared, check that Gents is allowed in System Settings, Notifications, and that Focus is off."
    : "Sent. If nothing appeared, check that notifications are on for Gents in your system's settings.";

/** How the app's notifications reach this device. Showing it never asks
    the system for permission; only the person's Turn on does. */
export function NotificationsGroup() {
  const fromPacks = useFlag("pack-notifications");
  const { permission, onTurnOn } = useNotifyPermission();
  if (!notifyPlatform.supported)
    return (
      <Group title="Notifications">
        <Row label="Notifications aren't available on this device" />
      </Group>
    );
  return (
    <>
      <AppNotifications permission={permission} onTurnOn={onTurnOn} />
      {fromPacks && <PluginNotifications blocked={permission === "denied"} />}
    </>
  );
}

/* null until the first read settles; "unread" when the system wouldn't say.
   The latest read or answer wins over one that settles after it. */
type ShownPermission = NotifyPermission | "unread" | null;

function useNotifyPermission() {
  const [permission, setPermission] = useState<ShownPermission>(null);
  const reading = useRef(0);
  const settle = useCallback((answer: Promise<NotifyPermission>) => {
    const request = ++reading.current;
    void answer.then(
      (now) => request === reading.current && setPermission(now),
      () => request === reading.current && setPermission("unread"),
    );
  }, []);
  useEffect(() => {
    const refresh = () => settle(notifyPlatform.permission());
    refresh();
    window.addEventListener("focus", refresh);
    return () => window.removeEventListener("focus", refresh);
  }, [settle]);
  return {
    permission,
    /* pressing Turn on here was the offer, so a system prompt left
       unanswered is not offered again once a notification falls due */
    onTurnOn: () => {
      preferences.markNotifyOffered();
      settle(turnOn(notifyPlatform));
    },
  };
}

const switchId = (key: string, kind: string) =>
  `settings-notify-plugin-${`${key}-${kind}`.replace(/[^A-Za-z0-9_-]/g, "-")}`;

const origin = (record: UxPluginRecord) =>
  record.pack ??
  (record.door === "bundled" ? "Built into the app" : "From your home folder");

/** Each kind of notification a plugin declares, off until the person turns
    it on, grouped under the plugin that declares it: a kind is listed once
    its plugin has loaded, since the module is what declares it. */
function PluginNotifications({ blocked }: { blocked: boolean }) {
  const records = useUxPluginRecords();
  const on = usePluginNotify();
  const notifying = Object.values(records)
    .filter((r) => (r.notifications?.length ?? 0) > 0)
    .sort((a, b) => a.name.localeCompare(b.name));
  if (notifying.length === 0)
    return (
      <Group title="From packs">
        <Row
          label="No pack asks to notify you"
          description="A pack's page that can tell you something lists its kinds here once it has loaded, each off until you turn it on."
        />
      </Group>
    );
  return (
    <>
      {blocked && (
        <Group title="From packs">
          <Row label="Blocked by the system" description={systemBlocked()} />
        </Group>
      )}
      {notifying.map((record) => {
        const key = notifierKey(record);
        return (
          <Group
            key={key}
            title={record.name}
            action={
              <span className="text-xs text-muted-foreground">{origin(record)}</span>
            }
          >
            {record.notifications!.map(({ kind, label, description }) => (
              <SwitchRow
                key={kind}
                id={switchId(key, kind)}
                label={label}
                description={description}
                checked={on.includes(pluginNotifySwitch(key, kind))}
                onChange={(next) => preferences.setPluginNotify(key, kind, next)}
              />
            ))}
          </Group>
        );
      })}
    </>
  );
}

function AppNotifications({
  permission,
  onTurnOn,
}: {
  permission: ShownPermission;
  onTurnOn: () => void;
}) {
  const kinds = useNotifyKinds();
  const minSeconds = useNotifyMinSeconds();
  const [settingsError, setSettingsError] = useState<string | null>(null);
  /* what the last test said: the system takes a notice without saying
     whether it showed it, so a sent test only rules out a refusal */
  const [test, setTest] = useState<{ sent: true } | { failed: string } | null>(null);
  const sendTest = () => {
    setTest(null);
    showNotificationsOn(notifyPlatform).then(
      () => setTest({ sent: true }),
      (error: unknown) => setTest({ failed: errorText(error) }),
    );
  };
  return (
    <Group title="Notifications">
      <Row
        label="When the window is in the background"
        description={
          permission === "denied"
            ? (settingsError ?? systemBlocked())
            : permission === "default"
              ? "Turn on to get the system's notifications when a session finishes or needs you."
              : permission === "granted"
                ? "The app tells you about your sessions through the system's notifications, and stays quiet about the session on screen."
                : permission === "unread"
                  ? "The app couldn't read the system's notification settings, so it can't tell you anything yet."
                  : "Checking the system's notification settings…"
        }
      >
        {permission === "default" && (
          <Button variant="outline" size="sm" onClick={onTurnOn}>
            Turn on
          </Button>
        )}
        {permission === "denied" && isMacTauriShell() && (
          <Button
            variant="outline"
            size="sm"
            onClick={() => {
              setSettingsError(null);
              void openNotificationSettings().catch((error: unknown) =>
                setSettingsError(`Could not open System Settings: ${errorText(error)}`),
              );
            }}
          >
            Open System Settings
          </Button>
        )}
      </Row>
      {KINDS.map(({ kind, label, description }) => (
        <Fragment key={kind}>
          <SwitchRow
            id={`settings-notify-${kind}`}
            label={label}
            description={description}
            checked={kinds[kind]}
            onChange={(on) => preferences.setNotify(kind, on)}
          />
          {kind === "finished" && (
            <ChoiceRow
              id="settings-notify-min-seconds"
              label="Only after working longer than"
              description="Stays quiet about a session that finished within that time. Failures and questions are always told."
              value={String(minSeconds)}
              onChange={(v) =>
                preferences.setNotifyMinSeconds(Number(v) as NotifyMinimum)
              }
              items={MINIMUMS}
              disabled={!kinds.finished}
            />
          )}
        </Fragment>
      ))}
      <Row
        label="Test"
        description={
          test && "failed" in test
            ? `Couldn't show a notification: ${test.failed}`
            : test
              ? testSent()
              : "Shows a notification now, even with the window in front."
        }
      >
        <Button
          variant="outline"
          size="sm"
          disabled={permission !== "granted"}
          onClick={sendTest}
        >
          Send a test notification
        </Button>
      </Row>
    </Group>
  );
}
