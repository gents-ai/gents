import { useMemo } from "react";
import { useStore } from "zustand";

import {
  BridgeInvokeError,
  type DesktopApiAdapter,
  type ManagedServerResetResult,
} from "@source-inc/gents-desktop-client";
import type { ManagedServerRepairResult } from "@source-inc/gents-desktop-client/generated/ManagedServerRepairResult";

import { ManagedServerStartupError } from "../lib/managedServerStartup";
import { inNativeShell } from "../lib/nativeShell";
import { isMacTauriShell, supportsLocalManagedServer } from "../lib/shellPlatform";
import type { ClientState, ClientStore } from "./clientStore";
import { errorText } from "../lib/errorText";

type IncompatibleHomeOptions = {
  api: DesktopApiAdapter;
  client: ClientStore;
  setError: (error: string | null) => void;
  startFresh: () => Promise<void>;
  /** Setup follows a home the repair set aside instead of asking. */
  setAside: (repair: ManagedServerRepairResult) => void;
};

export type IncompatibleHome = {
  report: ManagedServerResetResult | null;
  busy: boolean;
  fullReset: boolean;
  canReset: boolean;
  canFullReset: boolean;
  /** An explicit reset retires only this app's own state: no node runs beside it. */
  resetsClientOnly: boolean;
  previewReset: () => Promise<void>;
  startOver: () => Promise<void>;
  cancel: () => void;
  generation: number;
  adopt: (error: unknown) => Promise<boolean>;
  backUp: () => Promise<void>;
  remove: () => Promise<void>;
  keep: () => Promise<void>;
  continueFresh: () => Promise<void>;
};

export function isIncompatibleHomeError(error: unknown): boolean {
  if (error instanceof BridgeInvokeError)
    return error.code === "incompatibleLocalStore";
  if (error instanceof ManagedServerStartupError) {
    return error.status.errorCode === "incompatibleLocalStore";
  }
  return false;
}

export function createIncompatibleHomeOps({
  api,
  client,
  setError,
  startFresh,
  setAside,
}: IncompatibleHomeOptions) {
  let previewing: Promise<boolean> | null = null;
  const home = () => client.getState().home;
  const setHome = (patch: Partial<ClientState["home"]>) =>
    client.setState((state) => ({ home: { ...state.home, ...patch } }));
  const setReport = (next: ManagedServerResetResult | null) =>
    setHome({ report: next });
  const setBusy = (next: boolean) => setHome({ busy: next });

  function adopt(error: unknown): Promise<boolean> {
    if (!isIncompatibleHomeError(error) || !api.resetManagedServer) {
      return Promise.resolve(false);
    }
    if (previewing) return previewing;
    const resetManagedServer = api.resetManagedServer;
    const pending = (async () => {
      try {
        const repaired = await api.repairManagedServer?.();
        if (repaired?.outcome === "needsSetup") {
          setAside(repaired);
          return true;
        }
        setHome({ report: await resetManagedServer(), fullReset: false });
        return true;
      } catch (previewError) {
        setError(
          `${String(error)} Inspecting the home failed: ${String(previewError)}`,
        );
        return false;
      } finally {
        previewing = null;
      }
    })();
    previewing = pending;
    return pending;
  }

  /* where no node runs beside this app, an explicit reset retires only the
     app's own state, in place, and the app starts over without quitting */
  const resetClient =
    api.resetClient && inNativeShell() && !supportsLocalManagedServer()
      ? api.resetClient
      : null;
  const explicitReset = api.resetManagedServer
    ? (confirmation?: string, disposition?: "archive" | "delete") =>
        resetClient
          ? resetClient(confirmation, disposition)
          : api.resetManagedServer!(confirmation, disposition, true)
    : null;

  async function previewReset() {
    if (!explicitReset || home().busy) return;
    setBusy(true);
    setError(null);
    try {
      const report = await explicitReset();
      setHome({ report, fullReset: true });
    } catch (error) {
      setError(errorText(error));
    } finally {
      setBusy(false);
    }
  }

  async function startOver() {
    if (!api.resetManagedServer || home().busy) return;
    setBusy(true);
    setError(null);
    try {
      setHome({ report: await api.resetManagedServer(), fullReset: false });
    } catch (error) {
      setError(errorText(error));
    } finally {
      setBusy(false);
    }
  }

  function cancel() {
    if (home().busy || home().report?.completed) return;
    setHome({ report: null, fullReset: false });
    setError(null);
  }

  async function retire(disposition: "archive" | "delete") {
    const report = home().report;
    if (!report || report.completed || home().busy || !api.resetManagedServer) return;
    const reset = home().fullReset ? explicitReset : null;
    const confirmation =
      disposition === "archive" ? report.confirmation : report.deleteConfirmation;
    if (!confirmation) return;
    setBusy(true);
    setError(null);
    let handedOff = false;
    try {
      const result = reset
        ? await reset(confirmation, disposition)
        : await api.resetManagedServer(confirmation, disposition);
      if (home().fullReset && !result.completed) {
        handedOff = true;
        return;
      }
      if (!result.completed) throw new Error("the home was not reset");
      if (disposition === "archive" && !result.backupPath) {
        throw new Error("the home was not backed up");
      }
      setReport(result);
    } catch (error) {
      setError(errorText(error));
      if (error instanceof BridgeInvokeError && error.code === "invalidArgument") {
        try {
          setReport(reset ? await reset() : await api.resetManagedServer());
        } catch {}
      }
    } finally {
      if (!handedOff) setBusy(false);
    }
  }

  async function keep() {
    setBusy(true);
    try {
      if (api.quitDesktop) await api.quitDesktop();
      else window.close();
    } finally {
      setBusy(false);
    }
  }

  async function continueFresh() {
    if (home().report?.reason === "clientReset") {
      /* the app's storage is gone, so it starts again from a fresh page */
      window.location.reload();
      return;
    }
    setReport(null);
    setError(null);
    setHome({ generation: home().generation + 1 });
    await startFresh();
  }

  return {
    adopt,
    canReset: Boolean(api.resetManagedServer),
    canFullReset:
      Boolean(explicitReset) &&
      (!inNativeShell() || isMacTauriShell() || Boolean(resetClient)),
    resetsClientOnly: Boolean(resetClient),
    previewReset,
    startOver,
    cancel,
    backUp: () => retire("archive"),
    remove: () => retire("delete"),
    keep,
    continueFresh,
  };
}

export function useIncompatibleHome(
  client: ClientStore,
  ops: ReturnType<typeof createIncompatibleHomeOps>,
): IncompatibleHome {
  const state = useStore(client, (s) => s.home);
  return useMemo(() => ({ ...state, ...ops }), [state, ops]);
}
