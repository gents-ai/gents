import { useCallback, useEffect, useRef, useState } from "react";
import type { ClientAccessRequestView } from "@source-inc/gents-desktop-client";
import { Button } from "@gents/ui/components/button";
import { FieldRow, FieldRows } from "@gents/ui/components/field";
import { Skeleton } from "@gents/ui/components/skeleton";
import type { NodeView } from "@/hooks/fleetStore";
import {
  approvalOf,
  denialOf,
  devicesOf,
  pastStateOf,
  revocationOf,
  type DeviceAccess,
  type DeviceDecision,
} from "@/hooks/deviceAccess";
import { useApp } from "@/ui/app/AppContext";
import { useThisAppDid } from "@/ui/hooks/useClient";
import { showsOperatorAccess } from "@/ui/lib/nodeConnection";
import { useFlag } from "@/ui/preferences";
import { JoinRequests } from "@/ui/screens/sharing/JoinRequests";
import { HomeRecovery } from "./HomeRecovery";
import {
  CopyButton,
  errorMessage,
  ItemRow,
  ListGroup,
  shortDid,
} from "@/ui/screens/sharing/parts";

export function SharingPanel({ deployment }: { deployment: NodeView }) {
  const name = deployment.node.displayName ?? deployment.label;
  const joinRequests = useFlag("sharing");
  return (
    <div data-testid="sharing-panel">
      <header className="mb-6">
        <h2 className="font-heading text-lg text-heading">Sharing</h2>
        <p className="mt-1 text-sm text-muted-foreground">
          Who can use {name}, and how they got in.
        </p>
      </header>
      {showsOperatorAccess(deployment) ? (
        <>
          <Devices key={deployment.nodeDid} nodeDid={deployment.nodeDid} name={name} />
          {deployment.local && (
            <HomeRecovery
              key={`recovery-${deployment.nodeDid}`}
              nodeDid={deployment.nodeDid}
              name={name}
            />
          )}
        </>
      ) : (
        <p className="mb-8 text-xs text-muted-foreground">
          {`Only an app that administers ${name} can see which devices have access.`}
        </p>
      )}
      {joinRequests && <JoinRequests deployment={deployment} />}
    </div>
  );
}

type Decide = (clientDid: string, decisions: DeviceDecision[]) => Promise<void>;

export const DEVICE_ACCESS_REFRESH_MS = 15_000;

function Devices({ nodeDid, name }: { nodeDid: string; name: string }) {
  const { actions } = useApp();
  const [rows, setRows] = useState<ClientAccessRequestView[] | null>(null);
  const [readError, setReadError] = useState<string | null>(null);
  const [actionError, setActionError] = useState<{
    clientDid: string;
    message: string;
  } | null>(null);
  const live = useRef(true);
  const generation = useRef(0);
  useEffect(() => {
    live.current = true;
    return () => {
      live.current = false;
    };
  }, []);
  const load = useCallback(async () => {
    const request = ++generation.current;
    try {
      const next = await actions.listRuntimeAccess(nodeDid);
      if (!live.current || generation.current !== request) return;
      setRows(next);
      setReadError(null);
    } catch (cause) {
      if (live.current && generation.current === request) {
        setReadError(errorMessage(cause));
      }
    }
  }, [actions, nodeDid]);
  /* the node announces no new requests, so an open page reads them again
     this often, as requests to join do */
  useEffect(() => {
    void load();
    const timer = window.setInterval(() => void load(), DEVICE_ACCESS_REFRESH_MS);
    return () => window.clearInterval(timer);
  }, [load]);

  /* read again even when a decision fails part way, and only then settle, so
     the rows show what the node now holds before anything can be decided again */
  const decide: Decide = async (clientDid, decisions) => {
    setActionError(null);
    try {
      for (const { requestId, decision } of decisions)
        await actions.decideRuntimeAccess({ nodeDid, requestId, decision });
    } catch (cause) {
      if (live.current) {
        setActionError({ clientDid, message: errorMessage(cause) });
      }
      throw cause;
    } finally {
      await load();
    }
  };
  const clearActionError = (clientDid: string) =>
    setActionError((current) => (current?.clientDid === clientDid ? null : current));

  const refresh = (
    <Button
      variant="quiet"
      size="sm"
      onClick={() => {
        setActionError(null);
        void load();
      }}
    >
      Refresh
    </Button>
  );
  const failed = readError && (
    <p role="alert" className="mb-4 text-sm break-words text-destructive">
      {`Couldn't read which devices may use ${name}: ${readError}`}
    </p>
  );
  if (rows === null)
    return readError ? (
      <div className="mb-8 flex flex-wrap items-center gap-2">
        {failed}
        {refresh}
      </div>
    ) : (
      <DevicesLoading />
    );
  const { waiting, admitted, past } = devicesOf(rows);
  const errorFor = (clientDid: string) =>
    actionError?.clientDid === clientDid ? actionError.message : null;
  const errorShownInRow =
    actionError !== null &&
    [waiting, admitted, past].some((group) =>
      group.some((device) => device.clientDid === actionError.clientDid),
    );
  const decisionFailed = actionError && !errorShownInRow && (
    <p role="alert" className="mb-4 text-sm break-words text-destructive">
      {actionError.message}
    </p>
  );
  return (
    <>
      {failed}
      {decisionFailed}
      {waiting.length > 0 && (
        <ListGroup title="Devices waiting" action={refresh}>
          {waiting.map((device) => (
            <WaitingRow
              key={device.clientDid}
              device={device}
              decide={decide}
              error={errorFor(device.clientDid)}
            />
          ))}
        </ListGroup>
      )}
      <ListGroup
        title="Devices with access"
        action={waiting.length > 0 ? undefined : refresh}
        note={
          admitted.length === 0 ? `No device has access to ${name} yet.` : undefined
        }
      >
        {admitted.map((device) => (
          <AdmittedRow
            key={device.clientDid}
            device={device}
            decide={decide}
            error={errorFor(device.clientDid)}
            onClearError={() => clearActionError(device.clientDid)}
          />
        ))}
      </ListGroup>
      {past.length > 0 && (
        <ListGroup title="Past devices" label="Devices denied or revoked">
          {past.map((device) => (
            <ItemRow
              key={device.clientDid}
              label={`${device.clientDid}: ${pastStateOf(device)}`}
              title={<Device did={device.clientDid} />}
              description={<span>{pastStateOf(device)}</span>}
              error={errorFor(device.clientDid)}
            />
          ))}
        </ListGroup>
      )}
    </>
  );
}

function Device({ did }: { did: string }) {
  const thisApp = useThisAppDid() === did;
  return (
    <span className="flex min-w-0 items-center gap-1">
      {thisApp && <span className="text-sm font-medium">This app</span>}
      <span
        className={
          thisApp
            ? "truncate font-mono text-xs text-muted-foreground"
            : "truncate font-mono text-sm"
        }
        title={did}
      >
        {shortDid(did)}
      </span>
      <CopyButton text={did} label={`Copy ${did}`} title="Copy DID" />
    </span>
  );
}

function asked(device: DeviceAccess) {
  const n = device.requests.length;
  return n > 1 ? <span>{`asked ${n} times`}</span> : null;
}

function useDecision(clientDid: string, decide: Decide) {
  const [busy, setBusy] = useState(false);
  const run = async (decisions: DeviceDecision[]) => {
    setBusy(true);
    try {
      await decide(clientDid, decisions);
      return true;
    } catch {
      return false;
    } finally {
      setBusy(false);
    }
  };
  return { busy, run };
}

function WaitingRow({
  device,
  decide,
  error,
}: {
  device: DeviceAccess;
  decide: Decide;
  error: string | null;
}) {
  const { busy, run } = useDecision(device.clientDid, decide);
  return (
    <ItemRow
      label={`Request from ${device.clientDid}`}
      title={<Device did={device.clientDid} />}
      description={
        <>
          <span>waiting</span>
          {asked(device)}
        </>
      }
      actions={
        <>
          <Button
            size="sm"
            disabled={busy}
            onClick={() => void run(approvalOf(device))}
          >
            Approve
          </Button>
          <Button
            variant="outline"
            size="sm"
            disabled={busy}
            onClick={() => void run(denialOf(device))}
          >
            Deny
          </Button>
        </>
      }
      error={error}
    />
  );
}

function AdmittedRow({
  device,
  decide,
  error,
  onClearError,
}: {
  device: DeviceAccess;
  decide: Decide;
  error: string | null;
  onClearError: () => void;
}) {
  const thisAppDid = useThisAppDid();
  const thisApp = thisAppDid === device.clientDid;
  /* this app's own access is never offered for revoking, which would cut the
     app off; until the app knows its DID, no row is */
  const revocable = thisAppDid !== null && !thisApp;
  const [asking, setAsking] = useState(false);
  const { busy, run } = useDecision(device.clientDid, decide);
  const approvals = device.requests.filter((row) => row.state === "approved").length;
  return (
    <ItemRow
      label={`${thisApp ? "This app" : device.clientDid}: has access`}
      title={<Device did={device.clientDid} />}
      description={
        <>
          <span>has access</span>
          {asked(device)}
        </>
      }
      actions={
        revocable ? (
          <Button
            variant="outline"
            size="sm"
            disabled={busy || asking}
            onClick={() => setAsking(true)}
          >
            Revoke
          </Button>
        ) : undefined
      }
      below={
        asking && (
          <div className="flex flex-wrap items-center gap-2">
            <p className="flex-1 text-sm">
              {approvals > 1
                ? `Revoke this device's access? It was approved ${approvals} times; all of them end.`
                : "Revoke this device's access?"}
            </p>
            <Button
              variant="destructive"
              size="sm"
              disabled={busy}
              onClick={() =>
                void run(revocationOf(device)).then((done) => {
                  if (done) setAsking(false);
                })
              }
            >
              Revoke access
            </Button>
            <Button
              variant="outline"
              size="sm"
              disabled={busy}
              onClick={() => {
                setAsking(false);
                onClearError();
              }}
            >
              Keep
            </Button>
          </div>
        )
      }
      error={error}
    />
  );
}

function DevicesLoading() {
  return (
    <FieldRows
      aria-label="Loading which devices have access"
      aria-busy="true"
      className="mb-8"
    >
      {[0, 1].map((i) => (
        <FieldRow key={i} className="flex-col items-stretch gap-1.5">
          <Skeleton className="h-3.5 w-48 max-w-full" />
          <Skeleton className="h-3 w-72 max-w-full" />
        </FieldRow>
      ))}
    </FieldRows>
  );
}
