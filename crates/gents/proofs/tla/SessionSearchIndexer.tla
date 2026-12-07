---- MODULE SessionSearchIndexer ----
\* lean: SessionSearchIndex.decideIndex, SessionSearchIndex.decideCommit
\* crates: gents-tools, gents
(***************************************************************************)
(* Concurrent interleaving of live native session indexing:                 *)
(*                                                                          *)
(* - TurnPublisher starts requests (`activity = "active"`), appends         *)
(*   immutable `AgentMessage` rows (`committedSeq`), and terminates         *)
(*   requests (`activity = "quiet"`), emitting store subscription wakes     *)
(*   that may be dropped on overflow.                                       *)
(* - The background runtime indexer (`"daemon"`) wakes on subscription      *)
(*   events or periodic sweeps, queries Lean `decideIndex`, prepares and    *)
(*   embeds chunks off-thread (`"embedding"`), then re-checks the durable   *)
(*   watermark via Lean `decideCommit` before appending `SessionSearchChunk`*)
(*   rows.                                                                  *)
(* - An explicit operator `gents sessions reindex` (`"reindex"`) may run    *)
(*   concurrently with `"daemon"`; either worker may crash mid-embedding.   *)
(*                                                                          *)
(* GREEN `MCSessionSearchIndexerGreen`: watermark fencing, quiet flush,     *)
(* and periodic sweep all enabled -> contiguous gap-free chunks with zero   *)
(* overlap, and every committed message is eventually indexed.              *)
(* RED `MCSessionSearchIndexerNoWatermarkFence`: skipping `decideCommit`    *)
(* allows concurrent daemon + reindex to commit overlapping chunk ranges.   *)
(* RED `MCSessionSearchIndexerLostWakeNoSweep`: without periodic sweep, a   *)
(* dropped subscription wake leaves a settled session unindexed forever.    *)
(* RED `MCSessionSearchIndexerSkipQuietFlush`: deferring partial tails even *)
(* when the session is quiet leaves the final turn unindexed forever.       *)
(***************************************************************************)
EXTENDS Naturals, Sequences, LeanDecision_SessionSearchIndex

CONSTANTS
  MaxSeq,
  MaxRequests,
  BatchThreshold,
  MaxDroppedWakes,
  MaxCrashes,
  CheckWatermark,
  EnableSweep,
  RespectQuietFlush

Workers == {"daemon", "reindex"}

VARIABLES
  committedSeq,
  requestsStarted,
  activity,
  watermark,
  chunks,
  wakePending,
  workerState,
  snapWatermark,
  snapEnd,
  droppedWakes,
  crashes

vars == <<committedSeq, requestsStarted, activity, watermark, chunks, wakePending,
          workerState, snapWatermark, snapEnd, droppedWakes, crashes>>

BacklogOf(seq, wm) ==
  IF seq <= wm THEN "empty"
  ELSE IF (seq - wm) >= BatchThreshold THEN "batch_ready"
  ELSE "under_batch"

WatermarkCheckOf(snapWm, curWm, targetEnd) ==
  IF curWm = snapWm THEN "matches_snapshot"
  ELSE IF curWm >= targetEnd THEN "already_covered"
  ELSE "advanced_partially"

TypeOK ==
  /\ committedSeq \in 0..MaxSeq
  /\ requestsStarted \in 0..MaxRequests
  /\ activity \in {"active", "quiet"}
  /\ watermark \in 0..MaxSeq
  /\ wakePending \in BOOLEAN
  /\ workerState \in [Workers -> {"idle", "embedding"}]
  /\ snapWatermark \in [Workers -> 0..MaxSeq]
  /\ snapEnd \in [Workers -> 0..MaxSeq]
  /\ droppedWakes \in 0..MaxDroppedWakes
  /\ crashes \in 0..MaxCrashes

Init ==
  /\ committedSeq = 0
  /\ requestsStarted = 0
  /\ activity = "quiet"
  /\ watermark = 0
  /\ chunks = <<>>
  /\ wakePending = FALSE
  /\ workerState = [w \in Workers |-> "idle"]
  /\ snapWatermark = [w \in Workers |-> 0]
  /\ snapEnd = [w \in Workers |-> 0]
  /\ droppedWakes = 0
  /\ crashes = 0

(* TurnPublisher *)

StartRequest ==
  /\ activity = "quiet"
  /\ committedSeq < MaxSeq
  /\ requestsStarted < MaxRequests
  /\ activity' = "active"
  /\ requestsStarted' = requestsStarted + 1
  /\ UNCHANGED <<committedSeq, watermark, chunks, wakePending,
                 workerState, snapWatermark, snapEnd, droppedWakes, crashes>>

PublishMessageDelivered ==
  /\ activity = "active"
  /\ committedSeq < MaxSeq
  /\ committedSeq' = committedSeq + 1
  /\ wakePending' = TRUE
  /\ UNCHANGED <<requestsStarted, activity, watermark, chunks, workerState,
                 snapWatermark, snapEnd, droppedWakes, crashes>>

PublishMessageDroppedWake ==
  /\ activity = "active"
  /\ committedSeq < MaxSeq
  /\ droppedWakes < MaxDroppedWakes
  /\ committedSeq' = committedSeq + 1
  /\ droppedWakes' = droppedWakes + 1
  /\ UNCHANGED <<requestsStarted, activity, watermark, chunks, wakePending,
                 workerState, snapWatermark, snapEnd, crashes>>

FinishRequestDelivered ==
  /\ activity = "active"
  /\ activity' = "quiet"
  /\ wakePending' = TRUE
  /\ UNCHANGED <<committedSeq, requestsStarted, watermark, chunks, workerState,
                 snapWatermark, snapEnd, droppedWakes, crashes>>

FinishRequestDroppedWake ==
  /\ activity = "active"
  /\ droppedWakes < MaxDroppedWakes
  /\ activity' = "quiet"
  /\ droppedWakes' = droppedWakes + 1
  /\ UNCHANGED <<committedSeq, requestsStarted, watermark, chunks, wakePending,
                 workerState, snapWatermark, snapEnd, crashes>>

(* Background Daemon & Explicit Reindex Workers *)

StartDaemonPass ==
  /\ workerState["daemon"] = "idle"
  /\ wakePending
  /\ LET backlog == BacklogOf(committedSeq, watermark)
         leanDecision == decideIndex(backlog, activity, "background", "native")
         decision ==
           IF ~RespectQuietFlush /\ activity = "quiet" /\ backlog = "under_batch"
             THEN "defer"
             ELSE leanDecision
     IN /\ wakePending' = FALSE
        /\ IF decision = "flush"
             THEN /\ workerState' = [workerState EXCEPT !["daemon"] = "embedding"]
                  /\ snapWatermark' = [snapWatermark EXCEPT !["daemon"] = watermark]
                  /\ snapEnd' = [snapEnd EXCEPT !["daemon"] = committedSeq]
             ELSE UNCHANGED <<workerState, snapWatermark, snapEnd>>
  /\ UNCHANGED <<committedSeq, requestsStarted, activity, watermark, chunks, droppedWakes, crashes>>

StartReindexPass ==
  /\ workerState["reindex"] = "idle"
  /\ LET backlog == BacklogOf(committedSeq, watermark)
         decision == decideIndex(backlog, activity, "explicit_reindex", "native")
     IN /\ decision = "flush"
        /\ workerState' = [workerState EXCEPT !["reindex"] = "embedding"]
        /\ snapWatermark' = [snapWatermark EXCEPT !["reindex"] = watermark]
        /\ snapEnd' = [snapEnd EXCEPT !["reindex"] = committedSeq]
  /\ UNCHANGED <<committedSeq, requestsStarted, activity, watermark, chunks, wakePending,
                 droppedWakes, crashes>>

FinishCommit(w) ==
  /\ workerState[w] = "embedding"
  /\ LET check == WatermarkCheckOf(snapWatermark[w], watermark, snapEnd[w])
         decision == IF CheckWatermark THEN decideCommit(check) ELSE "commit_chunks"
     IN /\ workerState' = [workerState EXCEPT ![w] = "idle"]
        /\ IF decision = "commit_chunks"
             THEN /\ chunks' = Append(chunks, [start |-> snapWatermark[w] + 1, end |-> snapEnd[w]])
                  /\ watermark' = IF snapEnd[w] > watermark THEN snapEnd[w] ELSE watermark
                  /\ UNCHANGED wakePending
             ELSE IF decision = "retry_from_fresh_watermark"
               THEN /\ UNCHANGED <<chunks, watermark>>
                    /\ wakePending' = IF w = "daemon" THEN TRUE ELSE wakePending
               ELSE UNCHANGED <<chunks, watermark, wakePending>>
  /\ UNCHANGED <<committedSeq, requestsStarted, activity, snapWatermark, snapEnd, droppedWakes, crashes>>

CrashWorker(w) ==
  /\ workerState[w] = "embedding"
  /\ crashes < MaxCrashes
  /\ workerState' = [workerState EXCEPT ![w] = "idle"]
  /\ crashes' = crashes + 1
  /\ UNCHANGED <<committedSeq, requestsStarted, activity, watermark, chunks, wakePending,
                 snapWatermark, snapEnd, droppedWakes>>

PeriodicSweep ==
  /\ EnableSweep
  /\ ~wakePending
  /\ workerState["daemon"] = "idle"
  /\ committedSeq > watermark
  /\ wakePending' = TRUE
  /\ UNCHANGED <<committedSeq, requestsStarted, activity, watermark, chunks, workerState,
                 snapWatermark, snapEnd, droppedWakes, crashes>>

Next ==
  \/ StartRequest
  \/ PublishMessageDelivered
  \/ PublishMessageDroppedWake
  \/ FinishRequestDelivered
  \/ FinishRequestDroppedWake
  \/ StartDaemonPass
  \/ StartReindexPass
  \/ (\E w \in Workers : FinishCommit(w))
  \/ (\E w \in Workers : CrashWorker(w))
  \/ PeriodicSweep

Fairness ==
  /\ WF_vars(FinishRequestDelivered \/ FinishRequestDroppedWake)
  /\ WF_vars(StartDaemonPass)
  /\ WF_vars(PeriodicSweep)
  /\ \A w \in Workers : WF_vars(FinishCommit(w))

Spec == Init /\ [][Next]_vars /\ Fairness

(* Safety Properties *)

NoWriteOutsideCommitted ==
  watermark <= committedSeq

NoDuplicateOrOverlappingChunks ==
  /\ \A i \in 1..Len(chunks) :
       /\ chunks[i].start <= chunks[i].end
       /\ chunks[i].end <= committedSeq
  /\ (Len(chunks) = 0 => watermark = 0)
  /\ (Len(chunks) > 0 =>
       /\ chunks[1].start = 1
       /\ chunks[Len(chunks)].end = watermark
       /\ \A i \in 1..(Len(chunks) - 1) : chunks[i + 1].start = chunks[i].end + 1)

(* Liveness Property *)

EventuallyFullyIndexed ==
  \A k \in 1..MaxSeq : [](committedSeq >= k => <>(watermark >= k))

====
