import { useEffect, useState } from "react";
import type { SharedHomeView } from "@source-inc/gents-desktop-client";
import { Button } from "@gents/ui/components/button";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@gents/ui/components/alert-dialog";
import { FieldLegend, FieldSet } from "@gents/ui/components/field";
import { useApp } from "@/app/AppContext";
import { errorMessage, shortDid } from "./parts";

type Action = { kind: "recover" } | { kind: "remove"; deviceDid: string };

export function SharedHomeDevices({ nodeDid }: { nodeDid: string }) {
  const { api } = useApp();
  const { readSharedHome, recoverSharedHome, removeSharedHomeDevice } = api;
  const [home, setHome] = useState<SharedHomeView | null>(null);
  const [confirmation, setConfirmation] = useState<Action | null>(null);
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState<string | null>(null);
  const [readFailure, setReadFailure] = useState<string | null>(null);
  const [refresh, setRefresh] = useState(0);

  useEffect(() => {
    if (!readSharedHome) return;
    let latest = 0;
    const load = () => {
      const request = ++latest;
      void readSharedHome(nodeDid).then(
        (next) => {
          if (request === latest) {
            setHome(next);
            setReadFailure(null);
          }
        },
        (cause: unknown) => {
          if (request === latest) setReadFailure(errorMessage(cause));
        },
      );
    };
    load();
    const timer = window.setInterval(load, 15_000);
    return () => {
      latest++;
      window.clearInterval(timer);
    };
  }, [nodeDid, readSharedHome, refresh]);

  if (!home && !readFailure) return null;

  async function confirm(action: Action) {
    if (busy) return;
    setConfirmation(null);
    setFailure(null);
    setBusy(true);
    try {
      if (action.kind === "recover" && recoverSharedHome) {
        await recoverSharedHome(nodeDid, true);
      } else if (action.kind === "remove" && removeSharedHomeDevice) {
        await removeSharedHomeDevice(nodeDid, action.deviceDid);
      }
    } catch (cause) {
      setFailure(errorMessage(cause));
    } finally {
      setBusy(false);
      setRefresh((value) => value + 1);
    }
  }

  return (
    <FieldSet aria-label="Shared home devices" className="mb-6">
      <FieldLegend variant="eyebrow">Shared home devices</FieldLegend>
      {home && (
        <>
          <p className="text-sm text-muted-foreground">
            {home.active ? "This device is active." : "This device is a backup."}
          </p>
          {home.active && removeSharedHomeDevice && home.otherDeviceDids.length > 0 && (
            <ul className="space-y-2">
              {home.otherDeviceDids.map((deviceDid) => (
                <li key={deviceDid} className="flex items-center justify-between gap-2">
                  <span title={deviceDid}>{shortDid(deviceDid)}</span>
                  <Button
                    variant="quiet"
                    size="sm"
                    disabled={busy}
                    aria-label={`Remove device ${shortDid(deviceDid)}`}
                    onClick={() => setConfirmation({ kind: "remove", deviceDid })}
                  >
                    Remove
                  </Button>
                </li>
              ))}
            </ul>
          )}
          {!home.active && recoverSharedHome && (
            <Button
              variant="quiet"
              size="sm"
              disabled={busy}
              onClick={() => setConfirmation({ kind: "recover" })}
            >
              Recover on this device
            </Button>
          )}
        </>
      )}
      {busy && (
        <p role="status" className="text-sm text-muted-foreground">
          Applying change…
        </p>
      )}
      {(failure ?? readFailure) && (
        <p role="alert" className="text-sm text-destructive">
          {failure ?? readFailure}
        </p>
      )}
      <AlertDialog
        open={confirmation !== null}
        onOpenChange={(open) => !open && setConfirmation(null)}
      >
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>
              {confirmation?.kind === "recover"
                ? "Recover this home?"
                : "Remove this device?"}
            </AlertDialogTitle>
            <AlertDialogDescription>
              {confirmation?.kind === "recover"
                ? "Continue only if the active device is lost. Changes this backup never received may be lost."
                : "This device will lose access to the shared home."}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>Cancel</AlertDialogCancel>
            <AlertDialogAction
              disabled={busy}
              onClick={() => confirmation && void confirm(confirmation)}
            >
              {confirmation?.kind === "recover" ? "Recover home" : "Remove device"}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </FieldSet>
  );
}
