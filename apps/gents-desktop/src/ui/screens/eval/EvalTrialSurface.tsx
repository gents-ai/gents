/* Native Desktop Dock tab surface for watching one eval trial live and
   inspecting its retained transcript. Reuses Desktop's existing Session View
   `TranscriptPanel` directly below a compact Eval Strip header. */
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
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
  AlertTriangle,
} from "lucide-react";
import type {
  EvalCaseDetailResponse,
  EvalRunDetailResponse,
  EvalTrialDetailResponse,
  EvalTrialVerdictWire,
} from "@source-inc/gents-desktop-client";
import { Badge } from "@gents/ui/components/badge";
import { Button } from "@gents/ui/components/button";
import { ScrollArea } from "@gents/ui/components/scroll-area";
import { cn } from "@gents/ui/lib/utils";
import { toast } from "sonner";

import { useApp } from "@/app/AppContext";
import { useHomeDid } from "@/hooks/useClient";
import { useFleet } from "@/hooks/useFleet";
import { copyText } from "@/lib/clipboard";
import { isLocalNode } from "@/lib/firstRun";
import { useScroller } from "@/lib/scroll";
import { nodeOf } from "../../../hooks/fleetStore";
import { revealInFolder } from "../../../lib/nativeShell";
import { TranscriptPanel, type TranscriptSource } from "../Transcript";
import type { ParentWork } from "../parentWork";
import type { WorkerActions } from "../WorkerActions";
import { NO_WORKERS } from "../workers";
import {
  buildStageSteps,
  extractRunMetaForTrial,
  projectEvalTrialTimeline,
} from "./evalTranscriptAdapter";
import type { EvalTrialTabDescriptor } from "./evalTrialTabs";

const EMPTY_PARENT_WORK: ParentWork = {
  parent: null,
  hasSenders: false,
  sentBy: () => null,
};

const NOOP_WORKER_ACTIONS: WorkerActions = {
  interrupt: () => {},
};

const EMPTY_VERDICTS: readonly EvalTrialVerdictWire[] = [];

function formatScoreBp(bp: number | null | undefined): string | null {
  if (typeof bp !== "number") return null;
  return `${(bp / 100).toFixed(1)}%`;
}

function statusPillTone(
  outcome: string | null,
  running: boolean,
  queued: boolean,
): {
  label: string;
  className: string;
} {
  if (running) {
    return {
      label: "Running",
      className: "border-brand/40 bg-brand/10 text-brand",
    };
  }
  if (queued) {
    return {
      label: "Queued",
      className: "border-border bg-muted/50 text-muted-foreground",
    };
  }
  switch (outcome) {
    case "pass":
    case "passed":
      return {
        label: "Passed",
        className:
          "border-emerald-500/40 bg-emerald-500/10 text-emerald-600 dark:text-emerald-400",
      };
    case "fail":
    case "failed":
      return {
        label: "Failed",
        className: "border-destructive/40 bg-destructive/10 text-destructive",
      };
    case "cancelled":
    case "abandoned":
      return {
        label: outcome === "cancelled" ? "Cancelled" : "Abandoned",
        className:
          "border-amber-500/40 bg-amber-500/10 text-amber-600 dark:text-amber-400",
      };
    case "not_evidence":
      return {
        label: "Not Evidence",
        className:
          "border-amber-500/40 bg-amber-500/10 text-amber-600 dark:text-amber-400",
      };
    default:
      return {
        label: outcome ? outcome.replace(/_/g, " ") : "Pending",
        className: "border-border bg-muted/50 text-muted-foreground",
      };
  }
}

export function EvalTrialSurface({
  descriptor,
  onStatusChange,
}: {
  descriptor: EvalTrialTabDescriptor;
  onStatusChange?: (status: "running" | "passed" | "failed" | "idle") => void;
}) {
  const { actions } = useApp();
  const { nodeDid, runId, trialId } = descriptor;
  const homeDid = useHomeDid();
  const node = useFleet((state) => nodeOf(state, nodeDid));
  const canRevealLocal = Boolean(node && isLocalNode(node, homeDid));
  const [runDetail, setRunDetail] = useState<EvalRunDetailResponse | null>(null);
  const [trialDetail, setTrialDetail] = useState<EvalTrialDetailResponse | null>(null);
  const [caseDetail, setCaseDetail] = useState<EvalCaseDetailResponse | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [streamStatus, setStreamStatus] = useState<
    "connecting" | "live" | "reconnecting" | "complete" | "unavailable"
  >("connecting");
  const [streamError, setStreamError] = useState<string | null>(null);
  const [streamAttempt, setStreamAttempt] = useState(0);
  const [cancelling, setCancelling] = useState(false);
  const [criteriaOpen, setCriteriaOpen] = useState(false);
  const [expandedVerdict, setExpandedVerdict] = useState<string | null>(null);
  const [scroller, scrollerRef] = useScroller();
  const snapshotSeenRef = useRef(false);
  const prevLiveRef = useRef(false);
  const prevSlotClassRef = useRef<string | null>(null);

  const fetchTrialDetail = useCallback(async () => {
    try {
      const detail = await actions.evalTrialDetail({ nodeDid, runId, trialId });
      setTrialDetail(detail);
      setLoadError(null);
    } catch (error) {
      setLoadError(
        (prev) => prev ?? (error instanceof Error ? error.message : String(error)),
      );
    }
  }, [actions, nodeDid, runId, trialId]);

  useEffect(() => {
    let active = true;
    let stopStream: (() => void) | undefined;
    snapshotSeenRef.current = false;
    setStreamStatus("connecting");
    setStreamError(null);

    void actions
      .evalRunDetail({ nodeDid, runId })
      .then((detail) => {
        if (!active || snapshotSeenRef.current) return;
        setRunDetail(detail);
        setLoadError(null);
      })
      .catch((error: unknown) => {
        if (!active) return;
        setLoadError(error instanceof Error ? error.message : String(error));
      });

    void fetchTrialDetail();

    void actions
      .watchEvalRun({ nodeDid, runId }, (event) => {
        if (!active) return;
        if (event.kind === "snapshot") {
          snapshotSeenRef.current = true;
          setStreamStatus("live");
          setStreamError(null);
          setRunDetail(event.detail);
          setLoadError(null);
          if (!event.detail.active) {
            void fetchTrialDetail();
          }
        } else if (event.kind === "complete") {
          setStreamStatus("complete");
          setStreamError(null);
          void fetchTrialDetail();
        } else if (event.kind === "reconnecting") {
          setStreamStatus("reconnecting");
        } else {
          setStreamStatus("unavailable");
          setStreamError(event.message);
        }
      })
      .then((unlisten) => {
        if (!active) unlisten();
        else {
          stopStream = unlisten;
          setStreamStatus((prev) => (prev === "connecting" ? "live" : prev));
        }
      })
      .catch((error: unknown) => {
        if (!active) return;
        setStreamStatus("unavailable");
        setStreamError(error instanceof Error ? error.message : String(error));
      });

    return () => {
      active = false;
      stopStream?.();
    };
  }, [actions, nodeDid, runId, trialId, fetchTrialDetail, streamAttempt]);

  const runMeta = useMemo(
    () =>
      extractRunMetaForTrial(runDetail, {
        trialId,
        caseId: trialDetail?.case_id ?? descriptor.caseId,
        cellId: trialDetail?.cell_id ?? descriptor.cellId,
      }),
    [
      runDetail,
      trialId,
      trialDetail?.case_id,
      trialDetail?.cell_id,
      descriptor.caseId,
      descriptor.cellId,
    ],
  );

  const resolvedDefinitionId = descriptor.definitionId ?? runMeta.definitionId;
  const resolvedCaseId = trialDetail?.case_id ?? descriptor.caseId ?? trialId;
  const resolvedCellLabel =
    runMeta.cellLabel ?? trialDetail?.cell_id ?? descriptor.cellId ?? null;

  useEffect(() => {
    if (!resolvedDefinitionId || !resolvedCaseId) return;
    let active = true;
    void actions
      .evalCaseDetail({
        nodeDid,
        definitionId: resolvedDefinitionId,
        caseId: resolvedCaseId,
      })
      .then((detail) => {
        if (active) setCaseDetail(detail);
      })
      .catch(() => {
        /* criteria drawer is optional if definition is unavailable */
      });
    return () => {
      active = false;
    };
  }, [actions, nodeDid, resolvedDefinitionId, resolvedCaseId]);

  const outcome = trialDetail?.outcome_kind ?? runMeta.slotClass ?? null;
  const isRunning = Boolean(runDetail?.active && runMeta.liveSlot !== null);
  const isQueued = Boolean(runDetail?.active && !isRunning && outcome === null);
  const scoreBp = trialDetail?.score_bp ?? runMeta.scoreBp ?? null;
  const verdicts: readonly EvalTrialVerdictWire[] =
    trialDetail?.verdicts ?? EMPTY_VERDICTS;

  useEffect(() => {
    const nowLive = runMeta.liveSlot !== null;
    const nowSlotClass = runMeta.slotClass;
    const finishedLive = prevLiveRef.current && !nowLive;
    const newlySettled = prevSlotClassRef.current === null && nowSlotClass !== null;
    prevLiveRef.current = nowLive;
    prevSlotClassRef.current = nowSlotClass;
    if (finishedLive || newlySettled) {
      void fetchTrialDetail();
    }
  }, [runMeta.liveSlot, runMeta.slotClass, fetchTrialDetail]);

  useEffect(() => {
    if (!onStatusChange) return;
    if (isRunning) onStatusChange("running");
    else if (outcome === "pass" || outcome === "passed") onStatusChange("passed");
    else if (outcome === "fail" || outcome === "failed") onStatusChange("failed");
    else onStatusChange("idle");
  }, [isRunning, outcome, onStatusChange]);

  const stageSteps = useMemo(
    () =>
      buildStageSteps(
        caseDetail,
        verdicts,
        runMeta.liveSlot?.stage_id ?? null,
        isRunning,
      ),
    [caseDetail, verdicts, runMeta.liveSlot?.stage_id, isRunning],
  );

  const timelineItems = useMemo(
    () =>
      projectEvalTrialTimeline({
        trialDetail,
        caseDetail,
        liveSlot: runMeta.liveSlot,
        isRunning,
      }),
    [trialDetail, caseDetail, runMeta.liveSlot, isRunning],
  );

  const transcriptSource = useMemo<TranscriptSource>(
    () => ({
      sessionId: `eval:${encodeURIComponent(runId)}:${encodeURIComponent(trialId)}`,
      nodeDid,
      timelineItems,
    }),
    [runId, trialId, nodeDid, timelineItems],
  );

  const pill = statusPillTone(outcome, isRunning, isQueued);
  const scoreText = formatScoreBp(scoreBp);
  const liveStats = runMeta.liveSlot?.live;

  const handleCancel = async () => {
    if (cancelling) return;
    const confirmed = window.confirm(
      `Cancel the entire eval run ${runId}? All in-flight trials in this run will be stopped.`,
    );
    if (!confirmed) return;
    setCancelling(true);
    try {
      await actions.evalCancel({ nodeDid, runId });
      toast.info(`Cancellation requested for ${runId}`);
    } catch (error) {
      toast.error(error instanceof Error ? error.message : String(error));
    } finally {
      setCancelling(false);
    }
  };

  return (
    <div
      className="flex h-full min-h-0 flex-col bg-background"
      data-testid="eval-trial-surface"
      data-run-id={runId}
      data-trial-id={trialId}
    >
      {/* Compact Eval Strip Header */}
      <div
        className="shrink-0 border-b border-border/60 bg-muted/20 px-3 py-2.5"
        data-testid="eval-trial-strip"
      >
        <div className="flex flex-wrap items-center gap-2">
          <span className="min-w-0 truncate font-heading text-sm font-medium text-heading">
            {resolvedCaseId}
          </span>
          {resolvedCellLabel && (
            <Badge variant="secondary" className="text-[11px] font-normal">
              {resolvedCellLabel}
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
                    void revealInFolder(trialDetail.trial_home!).catch(
                      (error: unknown) =>
                        toast.error(
                          error instanceof Error ? error.message : String(error),
                        ),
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
            {runDetail?.active && (
              <Button
                variant="outline"
                size="xs"
                disabled={cancelling}
                onClick={handleCancel}
                data-testid="eval-trial-cancel"
              >
                <Square className="size-3 fill-current" />
                {cancelling ? "Stopping…" : "Cancel run"}
              </Button>
            )}
          </div>
        </div>

        {/* Stage Stepper */}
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
                  step.status === "pending" &&
                    "border-border/60 bg-background text-muted-foreground",
                )}
              >
                {step.status === "running" && (
                  <Loader2 className="size-3 animate-spin" />
                )}
                {step.status === "passed" && <CheckCircle2 className="size-3" />}
                {step.status === "failed" && <XCircle className="size-3" />}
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

        {/* Live Check Verdicts */}
        {verdicts.length > 0 && (
          <div
            className="mt-2 flex flex-wrap items-center gap-1"
            aria-label="Check verdicts"
            data-testid="eval-check-verdicts"
          >
            {verdicts.map((verdict) => {
              const passed = verdict.kind === "pass";
              const failed = verdict.kind === "fail" || verdict.kind === "error";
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
                    passed &&
                      "border-emerald-500/30 bg-emerald-500/5 text-emerald-700 dark:text-emerald-300",
                    failed &&
                      "border-destructive/40 bg-destructive/10 text-destructive",
                    !passed &&
                      !failed &&
                      "border-amber-500/40 bg-amber-500/10 text-amber-700 dark:text-amber-300",
                  )}
                  title={verdict.detail ?? verdict.provider_reason ?? verdict.kind}
                >
                  {passed ? (
                    <CheckCircle2 className="size-3 shrink-0" />
                  ) : failed ? (
                    <XCircle className="size-3 shrink-0" />
                  ) : (
                    <AlertTriangle className="size-3 shrink-0" />
                  )}
                  <span className="truncate max-w-44">
                    {verdict.stage_id}:{verdict.check}
                  </span>
                </button>
              );
            })}
          </div>
        )}

        {/* Expanded Verdict Detail */}
        {expandedVerdict &&
          (() => {
            const selected = verdicts.find(
              (v) => `${v.stage_id}:${v.verdict_id}` === expandedVerdict,
            );
            if (!selected) return null;
            return (
              <div className="mt-2 rounded-lg border border-border/60 bg-background p-2 text-xs">
                <div className="font-medium text-foreground">
                  {selected.stage_id} · {selected.check} ({selected.tier},{" "}
                  {selected.kind})
                </div>
                {selected.detail && (
                  <p className="mt-1 whitespace-pre-wrap text-muted-foreground">
                    {selected.detail}
                  </p>
                )}
                {selected.provider_reason && (
                  <p className="mt-1 text-amber-600 dark:text-amber-400">
                    Provider reason: {selected.provider_reason}
                  </p>
                )}
              </div>
            );
          })()}

        {/* Collapsible Prompt & Criteria Drawer */}
        {criteriaOpen && caseDetail && (
          <div
            className="mt-2 max-h-56 space-y-2 overflow-y-auto rounded-lg border border-border/60 bg-background p-2.5 text-xs"
            data-testid="eval-trial-criteria"
          >
            {caseDetail.stages.map((stage) => (
              <div key={stage.stage_id} className="space-y-1">
                <div className="font-medium text-foreground">
                  Stage: {stage.stage_id}
                </div>
                {stage.prompt && (
                  <p className="whitespace-pre-wrap rounded bg-muted/40 p-1.5 text-muted-foreground">
                    {stage.prompt}
                  </p>
                )}
                {stage.checks.length > 0 && (
                  <ul className="space-y-0.5 pl-3 text-muted-foreground list-disc">
                    {stage.checks.map((check, idx) => (
                      <li key={`${stage.stage_id}-${check.check}-${idx}`}>
                        <span className="font-medium text-foreground">
                          {check.check}
                        </span>{" "}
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
            <Button
              variant="ghost"
              size="xs"
              onClick={() => setStreamAttempt((n) => n + 1)}
            >
              <RefreshCw className="size-3" />
              Retry
            </Button>
          </div>
        )}
        {loadError && !runDetail && !trialDetail && (
          <p className="mt-2 text-xs text-destructive">{loadError}</p>
        )}
        {trialDetail?.transcript_unavailable_reason && !isRunning && (
          <p className="mt-2 text-xs text-muted-foreground">
            {trialDetail.transcript_unavailable_reason}
          </p>
        )}
      </div>

      {/* Existing Desktop Session View Transcript */}
      <div ref={scrollerRef} className="min-h-0 flex-1">
        <ScrollArea className="h-full">
          <div
            data-transcript-content
            className="mx-auto flex min-h-full w-full max-w-page flex-col px-4 pb-6"
          >
            <TranscriptPanel
              readOnly
              inFlight={isRunning}
              scroller={scroller}
              session={transcriptSource}
              workers={NO_WORKERS}
              parentWork={EMPTY_PARENT_WORK}
              workerActions={NOOP_WORKER_ACTIONS}
            />
          </div>
        </ScrollArea>
      </div>
    </div>
  );
}
