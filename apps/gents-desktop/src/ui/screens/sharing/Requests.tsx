import { useState } from "react";
import type { EnrollmentLevel } from "@source-inc/gents-desktop-client";
import { ChevronDown, UserPlus } from "lucide-react";
import { Button } from "@gents/ui/components/button";
import { FieldRows } from "@gents/ui/components/field";
import { cn } from "@gents/ui/lib/utils";
import { DEFAULT_LEASE_SECONDS, type JoinRequest } from "@/hooks/sharing";
import { sayApproved, sayDenied } from "./decided";
import { useSharingActions } from "@/ui/hooks/useSharing";
import { fullTime, shortTime } from "@/ui/screens/TranscriptMarker";
import {
  errorMessage,
  ItemRow,
  LeaseSelect,
  LevelSelect,
  Party,
  partyName,
} from "./parts";
import { useTimeFormat } from "@/ui/lib/times";

/** The requests waiting for a decision, as one strip at the top of the
    section: its count, opening to each request with its lease, Approve and
    Deny. Nothing shows while nobody is waiting. */
export function RequestsStrip({
  nodeDid,
  nodeName,
  requests,
}: {
  nodeDid: string;
  nodeName: string;
  requests: JoinRequest[];
}) {
  const [open, setOpen] = useState(true);
  if (requests.length === 0) return null;
  const count =
    requests.length === 1 ? "1 request to join" : `${requests.length} requests to join`;
  return (
    <section aria-label="Requests to join" className="mb-6">
      <FieldRows>
        <button
          type="button"
          aria-expanded={open}
          onClick={() => setOpen((was) => !was)}
          className="flex w-full items-center gap-2.5 px-5 py-3 text-left text-sm font-medium outline-none hover:bg-accent/50 focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset"
        >
          <UserPlus aria-hidden className="size-4 shrink-0 text-muted-foreground" />
          <span className="flex-1">{count}</span>
          <ChevronDown
            aria-hidden
            className={cn(
              "size-4 shrink-0 text-muted-foreground transition-transform",
              !open && "-rotate-90",
            )}
          />
        </button>
        {open && (
          <div role="list" aria-label="Requests" className="divide-y divide-border/60">
            {requests.map((request) => (
              <RequestRow
                key={request.requestId}
                nodeDid={nodeDid}
                nodeName={nodeName}
                request={request}
              />
            ))}
          </div>
        )}
      </FieldRows>
    </section>
  );
}

function RequestRow({
  nodeDid,
  nodeName,
  request,
}: {
  nodeDid: string;
  nodeName: string;
  request: JoinRequest;
}) {
  useTimeFormat();
  const sharing = useSharingActions();
  const [level, setLevel] = useState<EnrollmentLevel | null>(null);
  const [lease, setLease] = useState(String(DEFAULT_LEASE_SECONDS));
  const [busy, setBusy] = useState<"approve" | "deny" | null>(null);
  const [error, setError] = useState<string | null>(null);
  const { from, profile } = request;
  const who = partyName(from);
  const run = async (kind: "approve" | "deny") => {
    setBusy(kind);
    setError(null);
    try {
      if (kind === "approve") {
        if (!level) return;
        await sharing.approve(nodeDid, request.requestId, Number(lease), level);
        sayApproved(nodeName, Number(lease), () =>
          sharing.revoke(nodeDid, request.requestId),
        );
      } else {
        await sharing.deny(nodeDid, request.requestId);
        sayDenied();
      }
    } catch (cause) {
      setError(errorMessage(cause));
    } finally {
      setBusy(null);
    }
  };
  const asked = request.requestedAt ? shortTime(request.requestedAt) : null;
  const expires = shortTime(request.expiresAt);
  return (
    <ItemRow
      label={`Request from ${who}`}
      title={<Party party={from} />}
      description={
        <>
          {profile.name && <span>{profile.name}</span>}
          {asked && request.requestedAt && (
            <span title={fullTime(request.requestedAt)}>Asked {asked}</span>
          )}
          {expires && (
            <span title={fullTime(request.expiresAt)}>Expires {expires}</span>
          )}
        </>
      }
      actions={
        <>
          <LevelSelect value={level} onChange={setLevel} disabled={busy !== null} />
          <LeaseSelect
            value={lease}
            onChange={setLease}
            label={`Access for ${who} lasts`}
            disabled={busy !== null}
          />
          <Button
            size="sm"
            disabled={busy !== null || !level}
            onClick={() => void run("approve")}
          >
            {busy === "approve" ? "Approving…" : "Approve"}
          </Button>
          <Button
            size="sm"
            variant="outline"
            disabled={busy !== null}
            onClick={() => void run("deny")}
          >
            {busy === "deny" ? "Denying…" : "Deny"}
          </Button>
        </>
      }
      error={error}
    />
  );
}
