/* Native Desktop Dock tab management for Eval Trial Live Watch.
   Each opened trial becomes a real ephemeral Desktop Dock tab backed by
   `EvalTrialSurface` (Eval Strip + Desktop's existing Session View transcript). */
import { createElement } from "react";
import { FlaskConical } from "lucide-react";

import { registerSurface, type SurfaceBadge } from "@/app/surfaces";
import { dockScope, workspace } from "@/app/workspace";
import { currentRoute } from "@/lib/router";
import type { UxEvalOpenTrialTabRequest } from "@/sandbox/contract";
import { EvalTrialSurface } from "./EvalTrialSurface";

export const MAX_EVAL_TRIAL_FANOUT = 8;

export interface EvalTrialTabDescriptor {
  id: string;
  nodeDid: string;
  runId: string;
  trialId: string;
  caseId?: string;
  definitionId?: string;
  cellId?: string;
  title: string;
}

type TrialTabStatus = "running" | "passed" | "failed" | "idle";

const openTabs = new Map<
  string,
  {
    descriptor: EvalTrialTabDescriptor;
    status: TrialTabStatus;
    unregister: () => void;
  }
>();

export function evalTrialTabId(runId: string, trialId: string): string {
  return `eval-trial:${encodeURIComponent(runId)}:${encodeURIComponent(trialId)}`;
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
  const safeTrial = sanitizeLabelPart(trial.trialId, 18) ?? "trial";
  const shortTrial = safeTrial.slice(0, 8);
  const full = safeCase ? `${safeCase} (${shortTrial})` : safeTrial;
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

function activeDockScope(): string {
  const route = currentRoute();
  return route ? dockScope(route) : "app";
}

function ensureRegistered(nodeDid: string, trial: UxEvalOpenTrialTabRequest): string {
  const id = evalTrialTabId(trial.runId, trial.trialId);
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

  const renderSurface = () =>
    createElement(EvalTrialSurface, {
      descriptor,
      onStatusChange: (next: TrialTabStatus) => {
        const record = openTabs.get(id);
        if (!record || record.status === next) return;
        record.status = next;
        record.unregister = registerWithStatus(next);
      },
    });

  const handleClose = () => {
    if (workspace.hasTabInAnyScope(id)) return;
    const current = openTabs.get(id);
    if (current) {
      openTabs.delete(id);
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

  const unregister = registerWithStatus("idle");
  openTabs.set(id, { descriptor, status: "idle", unregister });
  return id;
}

/** Opens one eval trial in a native Desktop Dock tab and activates it. */
export function openEvalTrialTab(
  nodeDid: string,
  trial: UxEvalOpenTrialTabRequest,
  scope: string = activeDockScope(),
): string {
  if (!trial?.runId?.trim() || !trial?.trialId?.trim()) {
    throw new Error("openTrialTab requires non-empty runId and trialId");
  }
  const id = evalTrialTabId(trial.runId, trial.trialId);
  if (!openTabs.has(id) && openTabs.size >= MAX_EVAL_TRIAL_FANOUT) {
    throw new Error(
      `Cannot open more than ${MAX_EVAL_TRIAL_FANOUT} eval trial tabs at once; close an existing trial tab first`,
    );
  }
  ensureRegistered(nodeDid, trial);
  workspace.openSurface(scope, id);
  return id;
}

/** Fans out a batch of eval trials (bounded by `MAX_EVAL_TRIAL_FANOUT` total open
    tabs) into native Desktop Dock tabs and focuses the first tab. */
export function openEvalTrialTabs(
  nodeDid: string,
  trials: readonly UxEvalOpenTrialTabRequest[],
  scope: string = activeDockScope(),
): string[] {
  const seen = new Set<string>();
  const valid: UxEvalOpenTrialTabRequest[] = [];
  for (const trial of trials) {
    if (!trial?.runId?.trim() || !trial?.trialId?.trim()) continue;
    const id = evalTrialTabId(trial.runId, trial.trialId);
    if (seen.has(id)) continue;
    seen.add(id);
    valid.push(trial);
  }
  if (valid.length === 0) return [];

  const ids: string[] = [];
  for (const trial of valid) {
    const id = evalTrialTabId(trial.runId, trial.trialId);
    if (!openTabs.has(id) && openTabs.size >= MAX_EVAL_TRIAL_FANOUT) {
      break;
    }
    ensureRegistered(nodeDid, trial);
    workspace.openSurface(scope, id);
    ids.push(id);
  }
  if (ids.length > 0) {
    workspace.activate(scope, ids[0]!);
  }
  return ids;
}

/** Test seam: unregisters all open ephemeral eval trial tabs. */
export function resetEvalTrialTabs(): void {
  for (const [, entry] of openTabs) {
    entry.unregister();
  }
  openTabs.clear();
}
