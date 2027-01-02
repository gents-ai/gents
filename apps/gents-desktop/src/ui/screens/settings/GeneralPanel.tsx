import { useEffect, useRef, useState } from "react";
import {
  productTelemetryStatus,
  setProductTelemetry,
  type ProductTelemetryStatus,
} from "@/lib/nativeShell";
import type { FollowUp, SentTurnPlacement } from "@/ui/preferences";
import {
  preferences,
  useFlag,
  useFollowUp,
  useLanguage,
  useSendKey,
  usePreferences,
  useSentTurnPlacement,
} from "@/ui/preferences";
import { useT, type Translate } from "@/ui/lib/i18n";
import { isListed, LANGUAGES, LISTED, type Language } from "@/ui/lib/i18n/languages";
import type { SendKey } from "@/ui/lib/sendKey";
import { MOD, otherWayKeys } from "@/ui/screens/shortcutKeys";
import { ChoiceRow, SwitchRow } from "@/ui/screens/agent/editors";
import { Group, Row } from "@/ui/screens/agent/rows";
import { NodesGroup } from "./NodesGroup";
import { SystemGroup } from "./SystemGroup";

/* a language goes by its own name, so whoever reads it finds it */
function languageName(t: Translate, lang: Language) {
  if (!isListed(lang))
    return t(
      lang === "ar-XB"
        ? "settings.general.language.rightToLeft"
        : "settings.general.language.accented",
    );
  const { name, sample } = LISTED[lang];
  return sample ? t("settings.general.language.sample", { name }) : name;
}

export function GeneralPanel() {
  const t = useT();
  const languages = useFlag("languages");
  const language = useLanguage();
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
      <Group title={t("settings.general.sessions")}>
        <ChoiceRow
          id="settings-sent-turn"
          label={t("settings.general.sentTurn")}
          description={t("settings.general.sentTurn.description")}
          value={sentTurn}
          onChange={(v) => preferences.setSentTurn(v as SentTurnPlacement)}
          items={[
            { value: "follow", label: t("settings.general.sentTurn.follow") },
            { value: "anchor", label: t("settings.general.sentTurn.anchor") },
          ]}
        />
        <ChoiceRow
          id="settings-follow-up"
          label={t("settings.general.followUp")}
          description={
            <>
              {t("settings.general.followUp.description")}
              <br />
              {t("settings.general.followUp.otherWay", { keys: otherWayKeys(sendKey) })}
            </>
          }
          value={followUp}
          onChange={(v) => preferences.setFollowUp(v as FollowUp)}
          items={[
            { value: "steer", label: t("settings.general.followUp.steer") },
            { value: "queue", label: t("settings.general.followUp.queue") },
          ]}
        />
        <ChoiceRow
          id="settings-send-key"
          label={t("settings.general.sendKey")}
          description={t("settings.general.sendKey.description", { sendKey })}
          value={sendKey}
          onChange={(v) => preferences.setSendKey(v as SendKey)}
          items={[
            { value: "enter", label: t("settings.general.sendKey.enter") },
            { value: "mod", label: t("settings.general.sendKey.mod", { mod: MOD }) },
          ]}
        />
        <SwitchRow
          id="settings-spelling"
          label={t("settings.general.spelling")}
          description={t("settings.general.spelling.description")}
          checked={spelling}
          onChange={preferences.setSpelling}
        />
        <SwitchRow
          id="settings-key-tips"
          label={t("settings.general.keyTips")}
          description={t("settings.general.keyTips.description")}
          checked={keyTips}
          onChange={preferences.setKeyTips}
        />
      </Group>
      <SystemGroup />
      {languages && (
        <Group>
          <ChoiceRow
            id="settings-language"
            label={t("settings.general.language")}
            description={t("settings.general.language.description")}
            value={language}
            onChange={(v) => preferences.setLanguage(v as Language)}
            items={LANGUAGES.map((lang) => ({
              value: lang,
              label: languageName(t, lang),
            }))}
          />
        </Group>
      )}
      <Group title={t("settings.general.privacy")}>
        {usageTelemetry?.configured || usageTelemetry?.enabled ? (
          <ChoiceRow
            id="settings-usage-telemetry"
            label={t("settings.general.telemetry")}
            description={t(
              usageTelemetry.configured
                ? "settings.general.telemetry.description"
                : "settings.general.telemetry.notConfiguredSaved",
            )}
            value={usageTelemetry.enabled ? "on" : "off"}
            disabled={telemetrySaving}
            error={
              telemetryUnsaved ? t("settings.general.telemetry.unsaved") : undefined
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
              { value: "off", label: t("settings.general.telemetry.off") },
              { value: "on", label: t("settings.general.telemetry.on") },
            ]}
          />
        ) : (
          <Row
            label={t("settings.general.telemetry")}
            description={t(
              usageTelemetry
                ? "settings.general.telemetry.notConfigured"
                : telemetryUnread
                  ? "settings.unread"
                  : "settings.general.telemetry.checking",
            )}
          />
        )}
      </Group>
    </div>
  );
}
