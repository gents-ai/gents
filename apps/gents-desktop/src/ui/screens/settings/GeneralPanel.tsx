import { useEffect, useRef, useState } from "react";
import {
  productTelemetryStatus,
  setProductTelemetry,
  type ProductTelemetryStatus,
} from "@/lib/nativeShell";
import type { FollowUp, SentTurnPlacement } from "@/ui/preferences";
import {
  preferences,
  useFollowUp,
  useSendKey,
  usePreferences,
  useSentTurnPlacement,
} from "@/ui/preferences";
import type { SendKey } from "@/ui/lib/sendKey";
import { MOD, otherWayKeys } from "@/ui/screens/shortcutKeys";
import { ChoiceRow, SwitchRow } from "@/ui/screens/agent/editors";
import { Group, Row } from "@/ui/screens/agent/rows";
import { NodesGroup } from "./NodesGroup";
import { SystemGroup } from "./SystemGroup";

export function GeneralPanel() {
  const sentTurn = useSentTurnPlacement();
  const followUp = useFollowUp();
  const sendKey = useSendKey();
  const spelling = usePreferences((p) => p.spelling);
  const keyTips = usePreferences((p) => p.keyTips);
  const [usageTelemetry, setUsageTelemetry] = useState<ProductTelemetryStatus | null>(
    null,
  );
  const [telemetryUnread, setTelemetryUnread] = useState(false);
  const [telemetryUnsaved, setTelemetryUnsaved] = useState(false);
  const [telemetrySaving, setTelemetrySaving] = useState(false);
  const telemetryPending = useRef(false);
  useEffect(() => {
    void productTelemetryStatus()
      .then(setUsageTelemetry)
      .catch(() => setTelemetryUnread(true));
  }, []);
  return (
    <div>
      <NodesGroup />
      <Group title="Sessions">
        <ChoiceRow
          id="settings-sent-turn"
          label="After sending"
          description="Where the transcript goes while a reply fills in."
          value={sentTurn}
          onChange={(v) => preferences.setSentTurn(v as SentTurnPlacement)}
          items={[
            { value: "follow", label: "Follow the reply" },
            { value: "anchor", label: "Keep my message at the top" },
          ]}
        />
        <ChoiceRow
          id="settings-follow-up"
          label="Follow-up behavior"
          description={
            <>
              What a message sent while the agent works does.
              <br />
              {otherWayKeys(sendKey)} sends one message the other way.
            </>
          }
          value={followUp}
          onChange={(v) => preferences.setFollowUp(v as FollowUp)}
          items={[
            { value: "steer", label: "Steer the running turn" },
            { value: "queue", label: "Queue for after it" },
          ]}
        />
        <ChoiceRow
          id="settings-send-key"
          label="Send messages with"
          description={`${sendKey === "mod" ? "Enter" : "Shift+Enter"} starts a new line.`}
          value={sendKey}
          onChange={(v) => preferences.setSendKey(v as SendKey)}
          items={[
            { value: "enter", label: "Enter" },
            { value: "mod", label: `${MOD}Enter` },
          ]}
        />
        <SwitchRow
          id="settings-spelling"
          label="Check spelling"
          description="Underline misspelled words while you write a message."
          checked={spelling}
          onChange={preferences.setSpelling}
        />
        <SwitchRow
          id="settings-key-tips"
          label="Key tips"
          description="A key worth knowing, under a new session's composer, until you have used it."
          checked={keyTips}
          onChange={preferences.setKeyTips}
        />
      </Group>
      <SystemGroup />
      <Group title="Privacy">
        {usageTelemetry?.configured || usageTelemetry?.enabled ? (
          <ChoiceRow
            id="settings-usage-telemetry"
            label="Usage telemetry"
            description={
              usageTelemetry.configured
                ? "Share app opens with the configured analytics service on the next launch. Your network address is visible to that service."
                : "Usage telemetry is not configured. You can still turn off the saved preference."
            }
            value={usageTelemetry.enabled ? "on" : "off"}
            disabled={telemetrySaving}
            error={
              telemetryUnsaved
                ? "Couldn't save the change. It may not last after a restart."
                : undefined
            }
            onChange={(value) => {
              if (
                telemetryPending.current ||
                (value === "on" && !usageTelemetry.configured)
              )
                return;
              telemetryPending.current = true;
              setTelemetrySaving(true);
              setTelemetryUnsaved(false);
              void setProductTelemetry(value === "on")
                .then(setUsageTelemetry)
                .catch(async () => {
                  setTelemetryUnsaved(true);
                  try {
                    setUsageTelemetry(await productTelemetryStatus());
                  } catch {}
                })
                .finally(() => {
                  telemetryPending.current = false;
                  setTelemetrySaving(false);
                });
            }}
            items={[
              { value: "off", label: "Off" },
              { value: "on", label: "On" },
            ]}
          />
        ) : (
          <Row
            label="Usage telemetry"
            description={
              usageTelemetry
                ? "Not set up in this build, so nothing is sent."
                : telemetryUnread
                  ? "Couldn't read this setting."
                  : "Checking…"
            }
          />
        )}
      </Group>
    </div>
  );
}
