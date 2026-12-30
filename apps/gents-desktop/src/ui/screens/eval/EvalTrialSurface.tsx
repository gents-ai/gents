/* Native Desktop Dock tab surface for watching one eval trial live and
   inspecting its retained transcript. Reuses Desktop's existing Session View
   `TranscriptPanel` directly below `EvalTrialStrip`. */
import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import type {
  EvalCaseDetailResponse,
  EvalRunDetailResponse,
  EvalTrialDetailResponse,
} from "@source-inc/gents-desktop-client";
import { TranscriptScrollViewport } from "@/ui/screens/TranscriptScrollViewport";
import { toast } from "sonner";

import { useApp } from "@/ui/app/AppContext";
import { useHomeDid } from "@/ui/hooks/useClient";
import { useFleet } from "@/ui/hooks/useFleet";
import { isLocalNode } from "@/ui/lib/firstRun";
import { useScroller } from "@/ui/lib/scroll";
import { nodeOf } from "@/hooks/fleetStore";
import { TranscriptPanel, type TranscriptSource } from "@/ui/screens/Transcript";
import type { ParentWork } from "@/ui/screens/parentWork";
import type { WorkerActions } from "@/ui/screens/WorkerActions";
import { NO_WORKERS } from "@/ui/screens/workers";
import { EvalTrialStrip, type SharedRunStreamStatus } from "./EvalTrialStrip";
import {
  buildStageSteps,
  classifyVerdictOutcome,
  extractLiveVerdicts,
  extractRunMetaForTrial,
  projectEvalTrialTimeline,
} from "./evalTranscriptAdapter";
import { toastFailure } from "@/ui/lib/failure";
import { useQuestion } from "@/ui/components/useQuestion";

export type TrialTabStatus = "running" | "passed" | "failed" | "idle";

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

export interface SharedEvalRunSnapshot {
  detail: EvalRunDetailResponse | null;
  streamStatus: SharedRunStreamStatus;
  streamError: string | null;
  runError: string | null;
  suspended: boolean;
  retry: () => void;
}

const EMPTY_PARENT_WORK: ParentWork = {
  parent: null,
  hasSenders: false,
  sentBy: () => null,
};

const NOOP_WORKER_ACTIONS: WorkerActions = {
  interrupt: () => {},
};

export function EvalTrialSurface({
  descriptor,
  subscribeRun,
  getRunSnapshot,
  onStatusChange,
}: {
  descriptor: EvalTrialTabDescriptor;
  subscribeRun: (onStoreChange: () => void) => () => void;
  getRunSnapshot: () => SharedEvalRunSnapshot;
  onStatusChange: (id: string, status: TrialTabStatus) => void;
}) {
  const { actions } = useApp();
  const { id, nodeDid, runId, trialId } = descriptor;
  const homeDid = useHomeDid();
  const node = useFleet((state) => nodeOf(state, nodeDid));
  const canRevealLocal = Boolean(node && isLocalNode(node, homeDid));

  const sharedRun = useSyncExternalStore(subscribeRun, getRunSnapshot, getRunSnapshot);
  const runDetail = sharedRun.detail;

  const [trialDetail, setTrialDetail] = useState<EvalTrialDetailResponse | null>(null);
  const [trialError, setTrialError] = useState<string | null>(null);
  const [caseDetail, setCaseDetail] = useState<EvalCaseDetailResponse | null>(null);
  const [cancelling, setCancelling] = useState(false);
  const [ask, question] = useQuestion();
  const [scroller, scrollerRef] = useScroller();

  const mountedRef = useRef(true);
  const trialFetchGenRef = useRef(0);
  const settledFetchedRef = useRef(false);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const fetchTrialDetail = useCallback(async () => {
    const mine = ++trialFetchGenRef.current;
    try {
      const detail = await actions.evalTrialDetail({ nodeDid, runId, trialId });
      if (!mountedRef.current || trialFetchGenRef.current !== mine) return;
      setTrialDetail(detail);
      setTrialError(null);
    } catch (error) {
      if (!mountedRef.current || trialFetchGenRef.current !== mine) return;
      setTrialError(error instanceof Error ? error.message : String(error));
    }
  }, [actions, nodeDid, runId, trialId]);

  useEffect(() => {
    settledFetchedRef.current = false;
    setTrialDetail(null);
    setTrialError(null);
    void fetchTrialDetail();
  }, [fetchTrialDetail]);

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

  // Prioritize canonical run metadata over page-supplied descriptor hints.
  const resolvedDefinitionId = runMeta.definitionId ?? descriptor.definitionId;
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

  // Deduplicated single refetch once the trial settles mid-run or at run completion.
  const trialSettled = Boolean(
    runDetail &&
    (!runDetail.active || (runMeta.liveSlot === null && runMeta.slotClass !== null)),
  );
  useEffect(() => {
    if (!trialSettled || settledFetchedRef.current) return;
    if (trialDetail?.outcome_kind && trialDetail.transcript) {
      settledFetchedRef.current = true;
      return;
    }
    settledFetchedRef.current = true;
    void fetchTrialDetail();
  }, [
    trialSettled,
    trialDetail?.outcome_kind,
    trialDetail?.transcript,
    fetchTrialDetail,
  ]);

  useEffect(() => {
    if (isRunning) {
      onStatusChange(id, "running");
    } else if (outcome) {
      const cls = classifyVerdictOutcome(outcome);
      onStatusChange(
        id,
        cls === "pass" ? "passed" : cls === "fail" ? "failed" : "idle",
      );
    } else {
      onStatusChange(id, "idle");
    }
  }, [id, isRunning, outcome, onStatusChange]);

  const verdicts = useMemo(() => {
    if (trialDetail && trialDetail.verdicts.length > 0) return trialDetail.verdicts;
    return extractLiveVerdicts(runMeta.liveSlot);
  }, [trialDetail, runMeta.liveSlot]);

  const stageSteps = useMemo(
    () =>
      buildStageSteps(
        caseDetail,
        verdicts,
        runMeta.liveSlot?.stage_id ?? null,
        isRunning,
        runMeta.liveSlot?.live?.stages ?? null,
      ),
    [caseDetail, verdicts, runMeta.liveSlot, isRunning],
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
      sessionId: `eval:${encodeURIComponent(nodeDid)}:${encodeURIComponent(runId)}:${encodeURIComponent(trialId)}`,
      nodeDid,
      timelineItems,
    }),
    [nodeDid, runId, trialId, timelineItems],
  );

  const handleCancel = async () => {
    if (cancelling) return;
    const sure = await ask({
      title: "Cancel this eval run?",
      description: `Every trial still running in ${runId} will be stopped.`,
      yes: "Cancel run",
      no: "Keep running",
    });
    if (!sure) return;
    setCancelling(true);
    try {
      await actions.evalCancel({ nodeDid, runId });
      toast.info(`Cancellation requested for ${runId}`);
    } catch (error) {
      toastFailure("cancel the run", error);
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
      {question}
      <EvalTrialStrip
        trialId={trialId}
        caseId={resolvedCaseId}
        cellLabel={resolvedCellLabel}
        definitionChanged={runMeta.definitionChanged}
        outcome={outcome}
        scoreBp={scoreBp}
        isRunning={isRunning}
        isQueued={isQueued}
        runActive={Boolean(runDetail?.active)}
        cancelling={cancelling}
        canRevealLocal={canRevealLocal}
        liveStats={runMeta.liveSlot?.live}
        stageSteps={stageSteps}
        verdicts={verdicts}
        caseDetail={caseDetail}
        trialDetail={trialDetail}
        streamStatus={sharedRun.streamStatus}
        streamError={sharedRun.streamError}
        runError={sharedRun.runError}
        trialError={trialError}
        onRetryStream={sharedRun.retry}
        onRetryTrial={() => void fetchTrialDetail()}
        onCancelRun={() => void handleCancel()}
      />

      {/* Existing Desktop Session View Transcript */}
      <div ref={scrollerRef} className="min-h-0 flex-1">
        <TranscriptScrollViewport>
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
        </TranscriptScrollViewport>
      </div>
    </div>
  );
}
