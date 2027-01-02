import { useState } from "react";
import type { EnrollmentLevel } from "@source-inc/gents-desktop-client";
import { useStore } from "zustand";
import { createStore } from "zustand/vanilla";
import { Button } from "@gents/ui/components/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@gents/ui/components/dialog";
import { DEFAULT_LEASE_SECONDS, type JoinRequest } from "@/hooks/sharing";
import { useSharingActions } from "@/ui/hooks/useSharing";
import { SHARING_SECTION } from "@/ui/lib/sharingSection";
import { navigate } from "@/ui/lib/router";
import { fullTime, shortTime } from "@/ui/screens/TranscriptMarker";
import {
  CopyButton,
  errorMessage,
  LeaseSelect,
  LevelSelect,
  partyName,
  shortDid,
} from "./parts";
import { MonitorSmartphone, TriangleAlert } from "lucide-react";
import { cn } from "@gents/ui/lib/utils";
import { useMinute } from "@/ui/screens/time";
import { sayApproved, sayDenied } from "./decided";
import { useTimeFormat } from "@/ui/lib/times";

const reviewing = createStore<{
  nodeDid: string;
  nodeName: string;
  request: JoinRequest;
} | null>(() => null);

/* which requests the node still has waiting, as last read: a request can
   expire or be decided elsewhere while its dialog is open */
const waitingNow = createStore<{ nodeDid: string; ids: ReadonlySet<string> } | null>(
  () => null,
);
export const noteWaiting = (nodeDid: string, requests: readonly JoinRequest[]) =>
  waitingNow.setState(
    { nodeDid, ids: new Set(requests.map((r) => r.requestId)) },
    true,
  );

/** Opens the quick decision on one request to join, over whatever the
    person is doing. */
export const reviewJoinRequest = (
  nodeDid: string,
  nodeName: string,
  request: JoinRequest,
) => reviewing.setState({ nodeDid, nodeName, request }, true);

const closeReview = () => reviewing.setState(null, true);

/** test seam */
export const resetJoinRequestReview = () => {
  closeReview();
  waitingNow.setState(null, true);
};

/** One request to join, decided where the person is: who asks, what they'd
    get and for how long, with Approve and Deny. The Sharing section has the
    whole picture. */
export function JoinRequestDialog() {
  useTimeFormat();
  const open = useStore(reviewing);
  return open ? (
    <Review key={open.request.requestId} open={open} />
  ) : (
    <Dialog open={false} />
  );
}

function Review({
  open,
}: {
  open: NonNullable<ReturnType<typeof reviewing.getState>>;
}) {
  const waiting = useStore(waitingNow);
  const sharing = useSharingActions();
  const [level, setLevel] = useState<EnrollmentLevel | null>(null);
  const [lease, setLease] = useState(String(DEFAULT_LEASE_SECONDS));
  const [busy, setBusy] = useState<"approve" | "deny" | null>(null);
  const [error, setError] = useState<string | null>(null);
  const minute = useMinute();
  const { nodeDid, nodeName, request } = open;
  /* named honestly until a request carries its device's own name */
  const who = request.from.name ?? "A device";
  const gone =
    waiting !== null &&
    waiting.nodeDid === nodeDid &&
    !waiting.ids.has(request.requestId);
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
      closeReview();
    } catch (cause) {
      setError(errorMessage(cause));
    } finally {
      setBusy(null);
    }
  };
  const left = Date.parse(request.expiresAt) - minute;
  const expires = gone
    ? null
    : left < 60_000
      ? "Expires in under a minute"
      : `Expires in ${Math.round(left / 60_000)} min`;
  const asked = request.requestedAt && shortTime(request.requestedAt);
  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next && busy === null) closeReview();
      }}
    >
      <DialogContent className="sm:max-w-lg" data-testid="join-request-dialog">
        <DialogHeader>
          <div className="flex items-center gap-3">
            <span
              aria-hidden
              className="grid size-10 shrink-0 place-items-center rounded-full bg-muted text-muted-foreground"
            >
              <MonitorSmartphone className="size-5" />
            </span>
            <div className="grid min-w-0 gap-0.5">
              <DialogTitle>
                {who} asks to join {nodeName}
              </DialogTitle>
              <DialogDescription className="flex flex-wrap items-center gap-x-1 text-xs">
                {asked && request.requestedAt && (
                  <>
                    <time
                      dateTime={request.requestedAt}
                      title={fullTime(request.requestedAt)}
                    >
                      Asked {asked}
                    </time>
                    <span aria-hidden>·</span>
                  </>
                )}
                <span
                  className={cn(left < 60_000 && !gone && "text-warning")}
                  title={fullTime(request.expiresAt)}
                >
                  {gone ? "No longer waiting" : expires}
                </span>
                <span aria-hidden>·</span>
                <span className="flex min-w-0 items-center gap-0.5">
                  from <span className="font-mono">{shortDid(request.from.did)}</span>
                  <CopyButton
                    text={request.from.did}
                    label={`Copy ${request.from.did}`}
                    title="Copy DID"
                  />
                </span>
              </DialogDescription>
            </div>
          </div>
        </DialogHeader>

        {/* a strong label over a softer line, so each answer reads apart */}
        <div className="grid gap-3 rounded-lg border border-border bg-muted/40 px-3.5 py-3 text-sm">
          {request.profile.name && (
            <p className="grid gap-0.5">
              <b className="font-semibold text-foreground">Requested profile</b>
              <span className="text-foreground/75">{request.profile.name}</span>
            </p>
          )}
          <LevelSelect
            value={level}
            onChange={setLevel}
            disabled={busy !== null || gone}
          />
          {level?.level === "participant" && (
            <p>
              They can start and read their own sessions with the selected agent. Leave
              the field empty to share every eligible agent.
            </p>
          )}
          {level?.level === "peer" && (
            <p>They can join the network and sync with this node.</p>
          )}
          <span className="flex flex-wrap items-center gap-2 border-t border-border/60 pt-3 text-xs text-muted-foreground">
            For
            <LeaseSelect
              value={lease}
              onChange={setLease}
              label={`Access for ${partyName(request.from)} lasts`}
              disabled={busy !== null || gone}
            />
          </span>
        </div>

        {level?.level === "operator" && !gone && (
          <p className="flex gap-2 text-sm text-warning">
            <TriangleAlert aria-hidden className="mt-0.5 size-4 shrink-0" />
            <span>
              This gives full access to {nodeName}. Approve it only if it's your own
              device.
            </span>
          </p>
        )}
        {gone && (
          <p role="status" className="text-sm text-muted-foreground">
            This request isn't waiting any more: it expired, or was decided elsewhere.
          </p>
        )}
        {error && !gone && (
          <p role="alert" className="text-sm break-words text-destructive">
            {error}
          </p>
        )}
        <p className="text-xs text-muted-foreground">
          Nothing is shared until you approve.{" "}
          <button
            type="button"
            className="cursor-pointer text-foreground underline decoration-border underline-offset-2 hover:decoration-foreground"
            onClick={() => {
              closeReview();
              navigate({ name: "agent", nodeDid, section: SHARING_SECTION });
            }}
          >
            Open Sharing
          </button>
        </p>

        <DialogFooter className="flex-row items-center justify-between sm:justify-between">
          {gone ? (
            <>
              <span />
              <Button onClick={closeReview}>Close</Button>
            </>
          ) : (
            <>
              <Button
                variant="outline"
                disabled={busy !== null}
                onClick={() => void run("deny")}
              >
                {busy === "deny" ? "Denying…" : "Deny"}
              </Button>
              <Button
                disabled={busy !== null || !level}
                onClick={() => void run("approve")}
              >
                {busy === "approve" ? "Approving…" : "Approve"}
              </Button>
            </>
          )}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
