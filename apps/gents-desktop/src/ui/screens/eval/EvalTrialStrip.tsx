/* Compact Eval Strip header rendered directly above Desktop's existing Session
   View transcript inside native eval trial tabs. */
import { useState } from "react";
import {
  AlertTriangle,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Clock,
  Copy,
  FolderOpen,
  Loader2,
  RefreshCw,
  Square,
  XCircle,
} from "lucide-react";
import type {
  EvalCaseDetailResponse,
  EvalTrialDetailResponse,
  EvalTrialVerdictWire,
} from "@source-inc/gents-desktop-client";
import { Badge } from "@gents/ui/components/badge";
import { Button } from "@gents/ui/components/button";
import { cn } from "@gents/ui/lib/utils";
import { toast } from "sonner";

import { copyText } from "@/ui/lib/clipboard";
import { revealInFolder } from "@/lib/nativeShell";
import {
  classifyVerdictOutcome,
  type EvalStageStep,
  type LiveTrialSlot,
} from "./evalTranscriptAdapter";
import { toastFailure } from "@/ui/lib/failure";

export type SharedRunStreamStatus =
  | "connecting"
  | "live"
  | "reconnecting"
  | "complete"
  | "unavailable";

function formatScoreBp(bp: number | null | undefined): string | null {
  if (typeof bp !== "number") return null;
  return `${(bp / 100).toFixed(1)}%`;
}

function statusPillTone(
  outcome: string | null,
  running: boolean,
  queued: boolean,
): { label: string; className: string } {
  if (running) {
    return { label: "Running", className: "border-brand/40 bg-brand/10 text-brand" };
  }
  if (queued) {
    return {
      label: "Queued",
      className: "border-border bg-muted/50 text-muted-foreground",
    };
  }
  if (outcome === "cancelled" || outcome === "abandoned") {
    return {
      label: outcome === "cancelled" ? "Cancelled" : "Abandoned",
      className:
        "border-amber-500/40 bg-amber-500/10 text-amber-600 dark:text-amber-400",
    };
  }
  if (!outcome || outcome === "planned") {
    return {
      label: "Pending",
      className: "border-border bg-muted/50 text-muted-foreground",
    };
  }
  const cls = classifyVerdictOutcome(outcome);
  if (cls === "pass") {
    return {
      label: "Passed",
      className:
        "border-emerald-500/40 bg-emerald-500/10 text-emerald-600 dark:text-emerald-400",
    };
  }
  if (cls === "fail") {
    return {
      label: outcome === "fail" ? "Failed" : outcome.replace(/_/g, " "),
      className: "border-destructive/40 bg-destructive/10 text-destructive",
    };
  }
  if (cls === "not_evidence") {
    return {
      label: "Not Evidence",
      className:
        "border-amber-500/40 bg-amber-500/10 text-amber-600 dark:text-amber-400",
    };
  }
  return {
    label: outcome.replace(/_/g, " "),
    className: "border-border bg-muted/50 text-muted-foreground",
  };
}

export interface EvalTrialStripProps {
  trialId: string;
  caseId: string;
  cellLabel: string | null;
  definitionChanged: boolean;
  outcome: string | null;
  scoreBp: number | null;
  isRunning: boolean;
  isQueued: boolean;
  runActive: boolean;
  cancelling: boolean;
  canRevealLocal: boolean;
  liveStats: LiveTrialSlot["live"] | null | undefined;
  stageSteps: readonly EvalStageStep[];
  verdicts: readonly EvalTrialVerdictWire[];
  caseDetail: EvalCaseDetailResponse | null;
  trialDetail: EvalTrialDetailResponse | null;
  streamStatus: SharedRunStreamStatus;
  streamError: string | null;
  runError: string | null;
  trialError: string | null;
  onRetryStream: () => void;
  onRetryTrial: () => void;
  onCancelRun: () => void;
}

export function EvalTrialStrip({
  trialId,
  caseId,
  cellLabel,
  definitionChanged,
  outcome,
  scoreBp,
  isRunning,
  isQueued,
  runActive,
  cancelling,
  canRevealLocal,
  liveStats,
  stageSteps,
  verdicts,
  caseDetail,
  trialDetail,
  streamStatus,
  streamError,
  runError,
  trialError,
  onRetryStream,
  onRetryTrial,
  onCancelRun,
}: EvalTrialStripProps) {
  const [criteriaOpen, setCriteriaOpen] = useState(false);
  const [expandedVerdict, setExpandedVerdict] = useState<string | null>(null);
  const pill = statusPillTone(outcome, isRunning, isQueued);
  const scoreText = formatScoreBp(scoreBp);
  const selectedVerdict = expandedVerdict
    ? verdicts.find((v) => `${v.stage_id}:${v.verdict_id}` === expandedVerdict)
    : null;

  return (
    <div
      className="shrink-0 border-b border-border/60 bg-muted/20 px-3 py-2.5"
      data-testid="eval-trial-strip"
    >
      <div className="flex flex-wrap items-center gap-2">
        <span className="min-w-0 truncate font-heading text-sm font-medium text-heading">
          {caseId}
        </span>
        {cellLabel && (
          <Badge variant="secondary" className="text-[11px] font-normal">
            {cellLabel}
          </Badge>
        )}
        <Badge
          variant="outline"
          className={cn("gap-1 text-[11px] font-medium", pill.className)}
        >
          {isRunning && <Loader2 className="size-3 animate-spin" />}
          {pill.label}
          {scoreText ? ` · ${scoreText}` : ""}
        </Badge>
        {liveStats && (
          <span className="text-xs text-muted-foreground tabular-nums">
            {liveStats.model_turns ?? 0}t · {liveStats.tool_calls ?? 0} tools
            {typeof liveStats.elapsed_secs === "number"
              ? ` · ${liveStats.elapsed_secs}s`
              : ""}
          </span>
        )}
        <div className="ms-auto flex items-center gap-1">
          {caseDetail && (
            <Button
              variant="ghost"
              size="xs"
              onClick={() => setCriteriaOpen((open) => !open)}
              aria-expanded={criteriaOpen}
              data-testid="eval-trial-criteria-toggle"
            >
              {criteriaOpen ? (
                <ChevronDown className="size-3.5" />
              ) : (
                <ChevronRight className="size-3.5" />
              )}
              Prompt &amp; Criteria
            </Button>
          )}
          <Button
            variant="ghost"
            size="xs"
            onClick={() => {
              void copyText(trialId);
              toast.success("Copied trial ID");
            }}
            title={`Copy ${trialId}`}
          >
            <Copy className="size-3.5" />
            ID
          </Button>
          {trialDetail?.trial_home &&
            (canRevealLocal ? (
              <Button
                variant="ghost"
                size="xs"
                onClick={() =>
                  void revealInFolder(trialDetail.trial_home!).catch((error: unknown) =>
                    toastFailure("show the folder", error),
                  )
                }
                title="Reveal retained trial home"
              >
                <FolderOpen className="size-3.5" />
              </Button>
            ) : (
              <Button
                variant="ghost"
                size="xs"
                onClick={() => {
                  void copyText(trialDetail.trial_home!);
                  toast.success("Copied remote trial path");
                }}
                title={`Copy remote trial path: ${trialDetail.trial_home}`}
              >
                <FolderOpen className="size-3.5" />
                Path
              </Button>
            ))}
          {runActive && (
            <Button
              variant="outline"
              size="xs"
              disabled={cancelling}
              onClick={onCancelRun}
              data-testid="eval-trial-cancel"
            >
              <Square className="size-3 fill-current" />
              {cancelling ? "Stopping…" : "Cancel run"}
            </Button>
          )}
        </div>
      </div>

      {stageSteps.length > 0 && (
        <div
          className="mt-2 flex flex-wrap items-center gap-1.5"
          aria-label="Eval stages"
          data-testid="eval-stage-stepper"
        >
          {stageSteps.map((step, index) => (
            <span
              key={step.stageId}
              className={cn(
                "inline-flex items-center gap-1 rounded-md border px-2 py-0.5 text-[11px]",
                step.status === "running" &&
                  "border-brand/50 bg-brand/10 text-brand font-medium",
                step.status === "passed" &&
                  "border-emerald-500/40 bg-emerald-500/10 text-emerald-700 dark:text-emerald-300",
                step.status === "failed" &&
                  "border-destructive/40 bg-destructive/10 text-destructive",
                step.status === "ungraded" &&
                  "border-amber-500/40 bg-amber-500/10 text-amber-700 dark:text-amber-300",
                step.status === "pending" &&
                  "border-border/60 bg-background text-muted-foreground",
              )}
            >
              {step.status === "running" && <Loader2 className="size-3 animate-spin" />}
              {step.status === "passed" && <CheckCircle2 className="size-3" />}
              {step.status === "failed" && <XCircle className="size-3" />}
              {step.status === "ungraded" && <AlertTriangle className="size-3" />}
              {step.status === "pending" && <Clock className="size-3" />}
              <span>
                {index + 1}. {step.stageId}
              </span>
              {step.totalChecks > 0 && (
                <span className="opacity-75 tabular-nums">
                  ({step.passedChecks}/{step.totalChecks})
                </span>
              )}
            </span>
          ))}
        </div>
      )}

      {verdicts.length > 0 && (
        <div
          className="mt-2 flex flex-wrap items-center gap-1"
          aria-label="Check verdicts"
          data-testid="eval-check-verdicts"
        >
          {verdicts.map((verdict) => {
            const cls = classifyVerdictOutcome(verdict.kind, verdict.provider_reason);
            const key = `${verdict.stage_id}:${verdict.verdict_id}`;
            const hasDetail = Boolean(verdict.detail || verdict.provider_reason);
            const open = expandedVerdict === key;
            return (
              <button
                key={key}
                type="button"
                onClick={() => hasDetail && setExpandedVerdict(open ? null : key)}
                className={cn(
                  "inline-flex items-center gap-1 rounded-md border px-1.5 py-0.5 text-[11px] transition-colors",
                  hasDetail ? "cursor-pointer" : "cursor-default",
                  cls === "pass" &&
                    "border-emerald-500/30 bg-emerald-500/5 text-emerald-700 dark:text-emerald-300",
                  cls === "fail" &&
                    "border-destructive/40 bg-destructive/10 text-destructive",
                  cls !== "pass" &&
                    cls !== "fail" &&
                    "border-amber-500/40 bg-amber-500/10 text-amber-700 dark:text-amber-300",
                )}
                title={verdict.detail ?? verdict.provider_reason ?? verdict.kind}
              >
                {cls === "pass" ? (
                  <CheckCircle2 className="size-3 shrink-0" />
                ) : cls === "fail" ? (
                  <XCircle className="size-3 shrink-0" />
                ) : (
                  <AlertTriangle className="size-3 shrink-0" />
                )}
                <span className="max-w-44 truncate">
                  {verdict.stage_id}:{verdict.check}
                </span>
              </button>
            );
          })}
        </div>
      )}

      {selectedVerdict && (
        <div className="mt-2 rounded-lg border border-border/60 bg-background p-2 text-xs">
          <div className="font-medium text-foreground">
            {selectedVerdict.stage_id} · {selectedVerdict.check} ({selectedVerdict.tier}
            , {selectedVerdict.kind})
          </div>
          {selectedVerdict.detail && (
            <p className="mt-1 whitespace-pre-wrap text-muted-foreground">
              {selectedVerdict.detail}
            </p>
          )}
          {selectedVerdict.provider_reason && (
            <p className="mt-1 text-amber-600 dark:text-amber-400">
              Provider reason: {selectedVerdict.provider_reason}
            </p>
          )}
        </div>
      )}

      {criteriaOpen && caseDetail && (
        <div
          className="mt-2 max-h-56 space-y-2 overflow-y-auto rounded-lg border border-border/60 bg-background p-2.5 text-xs"
          data-testid="eval-trial-criteria"
        >
          {definitionChanged && (
            <p className="text-amber-600 dark:text-amber-400">
              Note: the installed eval definition changed after this run was frozen.
            </p>
          )}
          {caseDetail.stages.map((stage) => (
            <div key={stage.stage_id} className="space-y-1">
              <div className="font-medium text-foreground">Stage: {stage.stage_id}</div>
              {stage.prompt && (
                <p className="whitespace-pre-wrap rounded bg-muted/40 p-1.5 text-muted-foreground">
                  {stage.prompt}
                </p>
              )}
              {stage.checks.length > 0 && (
                <ul className="list-disc space-y-0.5 pl-3 text-muted-foreground">
                  {stage.checks.map((check, idx) => (
                    <li key={`${stage.stage_id}-${check.check}-${idx}`}>
                      <span className="font-medium text-foreground">{check.check}</span>{" "}
                      ({check.tier}, weight {check.weight})
                    </li>
                  ))}
                </ul>
              )}
            </div>
          ))}
        </div>
      )}

      {streamStatus === "reconnecting" && (
        <p className="mt-2 flex items-center gap-1.5 text-xs text-amber-600 dark:text-amber-400">
          <Loader2 className="size-3 animate-spin" />
          Reconnecting to live eval stream…
        </p>
      )}
      {streamStatus === "unavailable" && (
        <div className="mt-2 flex items-center gap-2 text-xs text-destructive">
          <span className="truncate">
            Live updates unavailable{streamError ? `: ${streamError}` : "."}
          </span>
          <Button variant="ghost" size="xs" onClick={onRetryStream}>
            <RefreshCw className="size-3" />
            Retry
          </Button>
        </div>
      )}
      {runError && (
        <p className="mt-2 text-xs text-destructive">Run load error: {runError}</p>
      )}
      {trialError && !isRunning && !isQueued && (
        <div className="mt-2 flex items-center gap-2 text-xs text-destructive">
          <span className="truncate">Trial detail error: {trialError}</span>
          <Button variant="ghost" size="xs" onClick={onRetryTrial}>
            <RefreshCw className="size-3" />
            Retry
          </Button>
        </div>
      )}
      {trialDetail?.transcript_unavailable_reason && !isRunning && (
        <p className="mt-2 text-xs text-muted-foreground">
          {trialDetail.transcript_unavailable_reason}
        </p>
      )}
    </div>
  );
}
