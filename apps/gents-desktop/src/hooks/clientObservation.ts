import type { DesktopClientUpdatedListenerFactory } from "@source-inc/gents-desktop-client";
import { listenToDesktopClientUpdates } from "@source-inc/gents-desktop-client";

import { clientRunning } from "./clientStore";
import { readSession } from "./sessionStore";
import { isMobileTauriShell } from "../lib/shellPlatform";
import type { DesktopApp } from "./desktopApp";
import { createProjectionController } from "./projectionController";
import { logShellEvent } from "./clientLifecycle";
import { desktopUpdateRefreshScope } from "./projectionController";
import { errorText } from "../lib/errorText";

/** Re-listen backoff after a rejected registration: doubling, capped. Each
    rejection is still reported; only the wait between attempts is bounded. */
const RELISTEN_FIRST_MS = 250;
const RELISTEN_MAX_MS = 8_000;
/** How long the observer waits for its listener before it reads the selection
    without one. A registration that keeps failing, or never settles, must not
    leave the selection unread (TLA `DesktopUpdateListener` `StartupRead`). */
export const UNREGISTERED_READ_MS = 250;

/** What the window and the network tell the observer. */
export type AppEvent =
  | "shown-again"
  | "hidden"
  | "focused"
  | "online"
  | "network-changed";

/** Whether an app event asks every node to reconnect now (Lean
    `ObserverResync.asksRetryNow`): a node lost to the network waits out its
    reconnect backoff, and each of these is evidence the network may be back.
    The observer's retry now leaves a connected node alone
    (`ObserverResync.retryNowRestarts`), so asking for every node restarts
    only those still lost. */
export function asksRetryNow(event: AppEvent): boolean {
  return event === "shown-again" || event === "online" || event === "network-changed";
}

export function startClientObservation(
  { api, stores, view, actions, lifecycle, trackedRequestId }: DesktopApp,
  listenToUpdates: DesktopClientUpdatedListenerFactory,
): () => void {
  const selection = stores.selection;
  const { refreshSession, rereadSession, readSessionUpdate, refreshSnapshot } = actions;
  /* the selected session shows no snapshot: it waits on its node, or its
     read has not resolved yet */
  const selectedSessionUnresolved = () => {
    const { sessionId, nodeDid } = selection.getState();
    const open = readSession(stores.session);
    return !(
      open &&
      open.sessionId === sessionId &&
      (!nodeDid || !open.nodeDid || open.nodeDid === nodeDid)
    );
  };

  function run() {
    let stopped = false;
    let unlisten: (() => void) | undefined;
    const reportListenerError = (listenerError: unknown) => {
      if (stopped) return;
      const message = errorText(listenerError);
      logShellEvent(`desktop update listener failed: ${message}`);
      lifecycle.setError(message);
    };
    const hidden = () => document.visibilityState === "hidden";
    const controller = createProjectionController({
      currentSessionId: () => selection.getState().sessionId,
      refreshSnapshot,
      refreshSession,
      rereadSession,
      readSessionUpdate,
      selectedSessionUnresolved,
      canOverlapForeground: () => {
        const { nodeDid, sessionId } = selection.getState();
        const { load, session } = stores.session.getState();
        const { sending, storingSend } = stores.chat.getState();
        return (
          !!unlisten &&
          document.visibilityState === "visible" &&
          !sending &&
          !storingSend &&
          trackedRequestId() === null &&
          !!nodeDid &&
          load.phase === "loaded" &&
          load.found === true &&
          load.nodeDid === nodeDid &&
          load.sessionId === sessionId &&
          session?.nodeDid === nodeDid &&
          session.sessionId === sessionId
        );
      },
      defersUpdates: () => hidden(),
      onError: reportListenerError,
    });
    const unfollowReads = actions.followSessionReads(
      () => void controller.request("reread"),
    );
    /* Store and pairing-health events drive the reads. Tauri drops an event
       emitted while no handler is registered and never replays it, so the
       full read that brings the view up to date follows the registration; a
       rejected registration is retried. Until a registration succeeds, a
       rejection or the deadline reads the selection once without it. */
    let unregisteredTimer: ReturnType<typeof setTimeout> | undefined;
    let startupRead = true;
    const readUnregistered = () => {
      clearTimeout(unregisteredTimer);
      unregisteredTimer = undefined;
      if (stopped || !startupRead) return;
      startupRead = false;
      void controller.request("session");
    };
    /* the session list fingerprint of the last store update */
    let lastSessionList: string | null = null;
    let relistenTimer: ReturnType<typeof setTimeout> | undefined;
    let relistenMs = RELISTEN_FIRST_MS;
    let registrationError: string | null = null;
    const listen = () => {
      void listenToDesktopClientUpdates(
        async (event) => {
          if (stopped) return;
          /* a store update fingerprints what the session lists show, and a
             new fingerprint means a row changed. While visible, one without a
             fingerprint (an emitter that cannot tell) still reads the open
             session only so a stream's budget never depends on the emitter.
             While hidden, session deltas are deferred, so an unfingerprinted
             store update falls back to refreshing the session list so
             turn-completion notifications never stall. */
          const sessionList = event.sessionList ?? null;
          const sessionListChanged =
            sessionList !== null ? sessionList !== lastSessionList : hidden();
          if (event.reason === "store") lastSessionList = sessionList;
          const scope = desktopUpdateRefreshScope(
            event.reason,
            selection.getState().sessionId,
            trackedRequestId(),
            selectedSessionUnresolved(),
            sessionListChanged,
            isMobileTauriShell(),
          );
          await controller.request(scope);
        },
        reportListenerError,
        listenToUpdates,
      ).then(
        (cleanup) => {
          if (stopped) {
            cleanup();
            return;
          }
          unlisten = cleanup;
          clearTimeout(unregisteredTimer);
          startupRead = false;
          relistenMs = RELISTEN_FIRST_MS;
          if (
            registrationError !== null &&
            stores.client.getState().error === registrationError
          )
            lifecycle.setError(null);
          registrationError = null;
          void controller.request("full");
        },
        (listenerError: unknown) => {
          if (stopped) return;
          reportListenerError(listenerError);
          registrationError = errorText(listenerError);
          readUnregistered();
          relistenTimer = setTimeout(() => {
            relistenTimer = undefined;
            if (!stopped) listen();
          }, relistenMs);
          relistenMs = Math.min(relistenMs * 2, RELISTEN_MAX_MS);
        },
      );
    };

    let published = 0;
    const publishSelection = () => {
      const mine = ++published;
      void api.setSelectedNode(selection.getState().nodeDid).catch((err) => {
        if (!stopped && mine === published) lifecycle.setError(String(err));
      });
    };

    publishSelection();
    unregisteredTimer = setTimeout(readUnregistered, UNREGISTERED_READ_MS);
    listen();
    const unsubscribeSelection = selection.subscribe((state, prev) => {
      if (state.nodeDid !== prev.nodeDid) publishSelection();
      if (state.nodeDid !== prev.nodeDid || state.sessionId !== prev.sessionId) {
        actions.selectionMoved();
        void controller.request(
          state.sessionId && isMobileTauriShell() ? "selection" : "session",
        );
      }
    });
    const unsubscribeTracked = view.subscribe((state, prev) => {
      if (state.trackedRequestId === prev.trackedRequestId) return;
      if (hidden()) return;
      void controller.request("session");
    });

    const appEvent = (event: AppEvent) => {
      if (asksRetryNow(event)) void actions.reconnectNode(null).catch(() => {});
    };
    let wasHidden = hidden();
    const refreshForegroundState = () => {
      if (hidden()) {
        wasHidden = true;
        appEvent("hidden");
        return;
      }
      appEvent(wasHidden ? "shown-again" : "focused");
      wasHidden = false;
      void controller.request(isMobileTauriShell() ? "mobileForeground" : "full");
    };
    document.addEventListener("visibilitychange", refreshForegroundState);
    window.addEventListener("focus", refreshForegroundState);
    /* a switch between Wi-Fi and mobile data stays online: the connection's
       own change event, where the WebView has one, says so */
    const online = () => appEvent("online");
    const networkChanged = () => appEvent("network-changed");
    const connection = (navigator as Navigator & { connection?: EventTarget })
      .connection;
    window.addEventListener("online", online);
    connection?.addEventListener("change", networkChanged);

    return () => {
      stopped = true;
      clearTimeout(relistenTimer);
      clearTimeout(unregisteredTimer);
      controller.dispose();
      unfollowReads();
      actions.invalidateSessionReads();
      unsubscribeSelection();
      unsubscribeTracked();
      document.removeEventListener("visibilitychange", refreshForegroundState);
      window.removeEventListener("focus", refreshForegroundState);
      window.removeEventListener("online", online);
      connection?.removeEventListener("change", networkChanged);
      unlisten?.();
    };
  }

  let stopRun: (() => void) | null = null;
  const follow = () => {
    const running = clientRunning(stores.client.getState());
    if (running && !stopRun) stopRun = run();
    else if (!running && stopRun) {
      stopRun();
      stopRun = null;
    }
  };
  const unsubscribeClient = stores.client.subscribe(follow);
  follow();
  return () => {
    unsubscribeClient();
    stopRun?.();
    stopRun = null;
  };
}
