import { useThisAppDid } from "@/ui/hooks/useClient";
import { useT } from "@/ui/lib/i18n";
import { Row } from "@/ui/screens/agent/rows";
import { CopyButton, shortDid } from "@/ui/screens/sharing/parts";

/** The DID nodes know this app by, shown once it is known. */
export function AppIdentityRow() {
  const t = useT();
  const did = useThisAppDid();
  if (!did) return null;
  return (
    <Row
      label={t("settings.general.identity")}
      description={t("settings.general.identity.description")}
    >
      <span className="inline-flex min-w-0 shrink-0 items-center gap-0.5">
        <span className="truncate font-mono text-sm" title={did}>
          {shortDid(did)}
        </span>
        <CopyButton
          text={did}
          label={t("settings.general.identity.copy")}
          title={t("settings.general.identity.copyDid")}
        />
      </span>
    </Row>
  );
}
