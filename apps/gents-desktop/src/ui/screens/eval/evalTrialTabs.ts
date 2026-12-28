/* Native Desktop Dock tab management for Eval Trial Live Watch.
   Each opened trial becomes a real ephemeral Desktop Dock tab backed by
   `EvalTrialSurface` (Eval Strip + Desktop's existing Session View transcript).
   A single shared run watch per `(nodeDid, runId)` keeps all fanned-out tab
   badges live even while inactive, and tears down once the last tab closes. */
import { createElement } from "react";
import { FlaskConical } from "lucide-react";
import type { EvalRunDetailResponse } from "@source-inc/gents-desktop-client";

import type { DesktopApp } from "@/hooks/desktopApp";
import { registerSurface, type SurfaceBadge } from "@/ui/app/surfaces";
import { dockScope, workspace } from "@/ui/app/workspace";
import { currentRoute } from "@/ui/lib/router";
import type { UxEvalOpenTrialTabRequest } from "@/ui/sandbox/contract";
import {
  classifyVerdictOutcome,
  extractRunMetaForTrial,
} from "./evalTranscriptAdapter";
import {
  EvalTrialSurface,
  type EvalTrialTabDescriptor,
  type SharedEvalRunSnapshot,
  type TrialTabStatus,
} from "./EvalTrialSurface";

export type { EvalTrialTabDescriptor, SharedEvalRunSnapshot, TrialTabStatus };

export const MAX_EVAL_TRIAL_FANOUT = 8;

interface TabEntry {
  descriptor: EvalTrialTabDescriptor;
  runKey: string;
  status: TrialTabStatus;
  registerWithStatus: (status: TrialTabStatus) => () => void;
  unregister: () => void;
}

interface SharedRunWatch {
  key: string;
  nodeDid: string;
  runId: string;
  app: DesktopApp;
  tabIds: Set<string>;
  listeners: Set<() => void>;
  snapshot: SharedEvalRunSnapshot;
  stopStream?: () => void;
  unsubSelection?: () => void;
  snapshotSeen: boolean;
  generation: number;
  disposed: boolean;
}

const openTabs = new Map<string, TabEntry>();
const sharedRuns = new Map<string, SharedRunWatch>();

const EMPTY_RUN_SNAPSHOT: SharedEvalRunSnapshot = {
  detail: null,
  streamStatus: "unavailable",
  streamError: null,
  runError: null,
  suspended: false,
  retry: () => {},
};

function runWatchKey(nodeDid: string, runId: string): string {
  return `${nodeDid}\0${runId}`;
}

export function evalTrialTabId(
  nodeDid: string,
  runId: string,
  trialId: string,
): string {
  return `eval-trial:${encodeURIComponent(nodeDid)}:${encodeURIComponent(runId)}:${encodeURIComponent(trialId)}`;
}

function sanitizeLabelPart(
  value: string | undefined,
  maxLength: number,
): string | null {
  if (!value) return null;
  const cleaned = value.replace(/[\p{Cc}\p{Cf}]+/gu, " ").trim();
  if (!cleaned) return null;
  return cleaned.length > maxLength ? `${cleaned.slice(0, maxLength - 1)}…` : cleaned;
}

function resolveTabTitle(trial: UxEvalOpenTrialTabRequest): {
  title: string;
  tab: string;
} {
  const safeCase = sanitizeLabelPart(trial.caseId, 48);
  const safeCell = sanitizeLabelPart(trial.cellId, 20);
  const safeTrial = sanitizeLabelPart(trial.trialId, 18) ?? "trial";
  const shortTrial = safeTrial.slice(0, 8);
  const full = safeCase
    ? safeCell
      ? `${safeCase} · ${safeCell} (${shortTrial})`
      : `${safeCase} (${shortTrial})`
    : safeTrial;
  const short = safeCase ? sanitizeLabelPart(safeCase, 24)! : safeTrial;
  return { title: full, tab: short };
}

function statusBadge(status: TrialTabStatus): SurfaceBadge | null {
  if (status === "running") {
    return { count: 1, label: "Running trial", mark: "active" };
  }
  if (status === "failed") {
    return { count: 1, label: "Failed trial", mark: "alert" };
  }
  return null;
}

export function updateEvalTrialTabStatus(id: string, next: TrialTabStatus): void {
  const record = openTabs.get(id);
  if (!record || record.status === next) return;
  record.status = next;
  record.unregister = record.registerWithStatus(next);
}

function deriveTabStatusFromRun(
  detail: EvalRunDetailResponse,
  descriptor: EvalTrialTabDescriptor,
): TrialTabStatus {
  const meta = extractRunMetaForTrial(detail, {
    trialId: descriptor.trialId,
    caseId: descriptor.caseId,
    cellId: descriptor.cellId,
  });
  if (detail.active && meta.liveSlot !== null) return "running";
  if (meta.slotClass) {
    const cls = classifyVerdictOutcome(meta.slotClass);
    if (cls === "pass") return "passed";
    if (cls === "fail") return "failed";
  }
  return "idle";
}

function notifyRunWatch(watch: SharedRunWatch): void {
  if (watch.snapshot.detail) {
    for (const tabId of watch.tabIds) {
      const entry = openTabs.get(tabId);
      if (!entry) continue;
      updateEvalTrialTabStatus(
        tabId,
        deriveTabStatusFromRun(watch.snapshot.detail, entry.descriptor),
      );
    }
  }
  for (const listener of watch.listeners) listener();
}

function setWatchSnapshot(
  watch: SharedRunWatch,
  patch: Partial<SharedEvalRunSnapshot>,
): void {
  watch.snapshot = { ...watch.snapshot, ...patch };
  notifyRunWatch(watch);
}

function stopWatchStream(watch: SharedRunWatch): void {
  const stop = watch.stopStream;
  watch.stopStream = undefined;
  stop?.();
}

function startRunWatchAttempt(watch: SharedRunWatch): void {
  if (watch.disposed) return;
  stopWatchStream(watch);
  const mine = ++watch.generation;
  watch.snapshotSeen = false;
  const selected = watch.app.stores.selection.getState().nodeDid;
  if (selected !== null && selected !== watch.nodeDid) {
    setWatchSnapshot(watch, {
      suspended: true,
      streamStatus: "unavailable",
      streamError: "Switch back to this node to resume live updates.",
    });
    return;
  }

  setWatchSnapshot(watch, {
    suspended: false,
    streamStatus: "connecting",
    streamError: null,
    runError: null,
  });

  const startStream = () => {
    if (watch.disposed || watch.generation !== mine) return;
    void watch.app.actions
      .watchEvalRun({ nodeDid: watch.nodeDid, runId: watch.runId }, (event) => {
        if (watch.disposed || watch.generation !== mine) return;
        if (event.kind === "snapshot") {
          watch.snapshotSeen = true;
          const finished = !event.detail.active;
          if (finished) stopWatchStream(watch);
          setWatchSnapshot(watch, {
            detail: event.detail,
            streamStatus: finished ? "complete" : "live",
            streamError: null,
            runError: null,
          });
        } else if (event.kind === "complete") {
          stopWatchStream(watch);
          setWatchSnapshot(watch, { streamStatus: "complete", streamError: null });
        } else if (event.kind === "reconnecting") {
          setWatchSnapshot(watch, { streamStatus: "reconnecting" });
        } else {
          stopWatchStream(watch);
          setWatchSnapshot(watch, {
            streamStatus: "unavailable",
            streamError: event.message,
          });
        }
      })
      .then((unlisten) => {
        if (watch.disposed || watch.generation !== mine) {
          unlisten();
          return;
        }
        watch.stopStream = unlisten;
        if (watch.snapshot.streamStatus === "connecting") {
          setWatchSnapshot(watch, { streamStatus: "live" });
        }
      })
      .catch((error: unknown) => {
        if (watch.disposed || watch.generation !== mine) return;
        setWatchSnapshot(watch, {
          streamStatus: "unavailable",
          streamError: error instanceof Error ? error.message : String(error),
        });
      });
  };

  void watch.app.actions
    .evalRunDetail({ nodeDid: watch.nodeDid, runId: watch.runId })
    .then((detail) => {
      if (watch.disposed || watch.generation !== mine) return;
      if (!watch.snapshotSeen) {
        setWatchSnapshot(watch, {
          detail,
          runError: null,
          streamStatus: detail.active ? watch.snapshot.streamStatus : "complete",
        });
      }
      if (detail.active) {
        startStream();
      }
    })
    .catch((error: unknown) => {
      if (watch.disposed || watch.generation !== mine) return;
      setWatchSnapshot(watch, {
        runError: error instanceof Error ? error.message : String(error),
      });
      startStream();
    });
}

function attachSharedRunWatch(
  nodeDid: string,
  runId: string,
  tabId: string,
  app?: DesktopApp,
): string {
  const key = runWatchKey(nodeDid, runId);
  let watch = sharedRuns.get(key);
  if (watch) {
    watch.tabIds.add(tabId);
    return key;
  }
  if (!app) return key;

  watch = {
    key,
    nodeDid,
    runId,
    app,
    tabIds: new Set([tabId]),
    listeners: new Set(),
    snapshot: {
      ...EMPTY_RUN_SNAPSHOT,
      streamStatus: "connecting",
      retry: () => startRunWatchAttempt(watch!),
    },
    snapshotSeen: false,
    generation: 0,
    disposed: false,
  };
  const activeWatch = watch;
  activeWatch.unsubSelection = app.stores.selection.subscribe((state) => {
    if (activeWatch.disposed) return;
    if (state.nodeDid !== null && state.nodeDid !== activeWatch.nodeDid) {
      if (!activeWatch.snapshot.suspended) {
        stopWatchStream(activeWatch);
        activeWatch.generation += 1;
        setWatchSnapshot(activeWatch, {
          suspended: true,
          streamStatus: "unavailable",
          streamError: "Switched to another node. Switch back to resume live updates.",
        });
      }
    } else if (
      state.nodeDid === activeWatch.nodeDid &&
      activeWatch.snapshot.suspended
    ) {
      startRunWatchAttempt(activeWatch);
    }
  });
  sharedRuns.set(key, activeWatch);
  startRunWatchAttempt(activeWatch);
  return key;
}

function detachSharedRunWatch(key: string, tabId: string): void {
  const watch = sharedRuns.get(key);
  if (!watch) return;
  watch.tabIds.delete(tabId);
  if (watch.tabIds.size > 0) return;
  watch.disposed = true;
  stopWatchStream(watch);
  watch.unsubSelection?.();
  sharedRuns.delete(key);
}

function makeRunSubscriber(key: string) {
  return (onStoreChange: () => void) => {
    const watch = sharedRuns.get(key);
    if (!watch) return () => {};
    watch.listeners.add(onStoreChange);
    return () => {
      watch.listeners.delete(onStoreChange);
    };
  };
}

function makeRunGetter(key: string) {
  return () => sharedRuns.get(key)?.snapshot ?? EMPTY_RUN_SNAPSHOT;
}

function activeDockScope(): string {
  const route = currentRoute();
  return route ? dockScope(route) : "app";
}

function ensureRegistered(
  nodeDid: string,
  trial: UxEvalOpenTrialTabRequest,
  app?: DesktopApp,
): string {
  const id = evalTrialTabId(nodeDid, trial.runId, trial.trialId);
  const existing = openTabs.get(id);
  if (existing) return id;

  const { title, tab } = resolveTabTitle(trial);
  const descriptor: EvalTrialTabDescriptor = {
    id,
    nodeDid,
    runId: trial.runId,
    trialId: trial.trialId,
    caseId: trial.caseId,
    definitionId: trial.definitionId,
    cellId: trial.cellId,
    title,
  };

  const runKey = attachSharedRunWatch(nodeDid, trial.runId, id, app);
  const subscribeRun = makeRunSubscriber(runKey);
  const getRunSnapshot = makeRunGetter(runKey);
  const renderSurface = () =>
    createElement(EvalTrialSurface, {
      descriptor,
      subscribeRun,
      getRunSnapshot,
      onStatusChange: updateEvalTrialTabStatus,
    });

  const handleClose = () => {
    if (workspace.hasTabInAnyScope(id)) return;
    const current = openTabs.get(id);
    if (current) {
      openTabs.delete(id);
      detachSharedRunWatch(current.runKey, id);
      current.unregister();
    }
  };

  const registerWithStatus = (status: TrialTabStatus) =>
    registerSurface({
      id,
      title,
      tab,
      icon: FlaskConical,
      placements: ["dock", "sheet"],
      ephemeral: true,
      badge: () => statusBadge(status),
      onClose: handleClose,
      render: renderSurface,
    });

  const initialDetail = sharedRuns.get(runKey)?.snapshot.detail;
  const initialStatus = initialDetail
    ? deriveTabStatusFromRun(initialDetail, descriptor)
    : "idle";
  const unregister = registerWithStatus(initialStatus);
  openTabs.set(id, {
    descriptor,
    runKey,
    status: initialStatus,
    registerWithStatus,
    unregister,
  });
  return id;
}

/** Opens one eval trial in a native Desktop Dock tab and activates it. */
export function openEvalTrialTab(
  nodeDid: string,
  trial: UxEvalOpenTrialTabRequest,
  app?: DesktopApp,
  scope: string = activeDockScope(),
): string {
  if (!trial?.runId?.trim() || !trial?.trialId?.trim()) {
    throw new Error("openTrialTab requires non-empty runId and trialId");
  }
  const id = evalTrialTabId(nodeDid, trial.runId, trial.trialId);
  if (!openTabs.has(id) && openTabs.size >= MAX_EVAL_TRIAL_FANOUT) {
    throw new Error(
      `Cannot open more than ${MAX_EVAL_TRIAL_FANOUT} eval trial tabs at once; close an existing trial tab first`,
    );
  }
  ensureRegistered(nodeDid, trial, app);
  workspace.openSurface(scope, id);
  return id;
}

/** Fans out a batch of eval trials (bounded by `MAX_EVAL_TRIAL_FANOUT` total open
    tabs) into native Desktop Dock tabs and focuses the first tab. */
export function openEvalTrialTabs(
  nodeDid: string,
  trials: readonly UxEvalOpenTrialTabRequest[],
  app?: DesktopApp,
  scope: string = activeDockScope(),
): string[] {
  const seen = new Set<string>();
  const valid: UxEvalOpenTrialTabRequest[] = [];
  for (const trial of trials) {
    if (!trial?.runId?.trim() || !trial?.trialId?.trim()) continue;
    const id = evalTrialTabId(nodeDid, trial.runId, trial.trialId);
    if (seen.has(id)) continue;
    seen.add(id);
    valid.push(trial);
  }
  if (valid.length === 0) return [];

  const ids: string[] = [];
  for (const trial of valid) {
    const id = evalTrialTabId(nodeDid, trial.runId, trial.trialId);
    const alreadyOpen = openTabs.has(id);
    if (!alreadyOpen && openTabs.size >= MAX_EVAL_TRIAL_FANOUT) {
      continue;
    }
    ensureRegistered(nodeDid, trial, app);
    workspace.openSurface(scope, id);
    ids.push(id);
  }
  if (ids.length === 0) {
    throw new Error(
      `Cannot open more than ${MAX_EVAL_TRIAL_FANOUT} eval trial tabs at once; close an existing trial tab first`,
    );
  }
  workspace.activate(scope, ids[0]!);
  return ids;
}

/** Test seam: unregisters all open ephemeral eval trial tabs and stops shared watches. */
export function resetEvalTrialTabs(): void {
  for (const [, entry] of openTabs) {
    entry.unregister();
  }
  openTabs.clear();
  for (const [, watch] of sharedRuns) {
    watch.disposed = true;
    stopWatchStream(watch);
    watch.unsubSelection?.();
  }
  sharedRuns.clear();
}
