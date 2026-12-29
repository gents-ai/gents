import { dateAndTime, useTimeFormat } from "@/ui/lib/times";
import { Button } from "@gents/ui/components/button";
import type { RuntimeInvitePreview } from "@/lib/runtimeInvite";
import { shortDid } from "@/ui/screens/sharing/parts";

export function RuntimeInviteReview({
  invite,
  onBack,
}: {
  invite: RuntimeInvitePreview;
  onBack: () => void;
}) {
  useTimeFormat();
  return (
    <div className="grid min-w-0 gap-3 text-sm">
      <p className="break-words font-medium">{invite.label} invited this device.</p>
      <dl className="grid gap-2 break-all text-muted-foreground">
        <div>
          <dt>Node</dt>
          <dd>{shortDid(invite.nodeDid)}</dd>
        </div>
        <div>
          <dt>Invited by</dt>
          <dd>{shortDid(invite.adminDid)}</dd>
        </div>
        <div>
          <dt>Access</dt>
          <dd>Full node access after the administrator approves this device</dd>
        </div>
        <div>
          <dt>Server</dt>
          <dd>{invite.graphql}</dd>
        </div>
        <div>
          <dt>Expires</dt>
          <dd>{dateAndTime(invite.expiresAt)}</dd>
        </div>
      </dl>
      {invite.expired && (
        <p role="alert" className="text-destructive">
          This invitation has expired.
        </p>
      )}
      <p className="text-xs text-muted-foreground">
        Accepting sends an access request. It does not grant access by itself.
      </p>
      <Button type="button" variant="outline" onClick={onBack}>
        Use another address
      </Button>
    </div>
  );
}
