import { useThisAppDid } from "@/ui/hooks/useClient";
import { Row } from "@/ui/screens/agent/rows";
import { CopyButton, shortDid } from "@/ui/screens/sharing/parts";

/** The DID nodes know this app by, shown once it is known. */
export function AppIdentityRow() {
  const did = useThisAppDid();
  if (!did) return null;
  return (
    <Row label="This app's identity" description="How nodes recognize this app.">
      <span className="inline-flex min-w-0 shrink-0 items-center gap-0.5">
        <span className="truncate font-mono text-sm" title={did}>
          {shortDid(did)}
        </span>
        <CopyButton text={did} label="Copy this app's identity" title="Copy DID" />
      </span>
    </Row>
  );
}
