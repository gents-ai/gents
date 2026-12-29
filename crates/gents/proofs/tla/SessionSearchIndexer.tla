---- MODULE SessionSearchIndexer ----
\* lean: SessionSearchIndex.decideIndex, SessionSearchIndex.decideCommit, SessionSearchIndex.decideRebuild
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
(* - An operator may change the configured chunk cut (`configuredCut`). A    *)
(*   pass that finds a chunk with another cut asks Lean `decideRebuild`,    *)
(*   and a rebuild supersedes every active chunk in the transaction that    *)
(*   writes their replacements. The commit fence is the next free chunk     *)
(*   index, which appends and rebuilds both consume.                        *)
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
(* RED `MCSessionSearchIndexerSupersedeFirst`: superseding the old cut      *)
(* before its replacement is written loses indexed messages from search.    *)
(* RED `MCSessionSearchIndexerIgnoreStaleCut`: a sweep that does not read   *)
(* the chunks' own cut leaves a settled session on the old one forever.     *)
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
  RespectQuietFlush,
  MaxCutChanges,
  AtomicRebuild,
  RebuildStaleCut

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
  crashes,
  configuredCut,
  nextIndex,
  snapIndex,
  snapCut,
  snapRebuild

cutVars == <<configuredCut, nextIndex, snapIndex, snapCut, snapRebuild>>

vars == <<committedSeq, requestsStarted, activity, watermark, chunks, wakePending,
          workerState, snapWatermark, snapEnd, droppedWakes, crashes, cutVars>>

BacklogOf(seq, wm) ==
  IF seq <= wm THEN "empty"
  ELSE IF (seq - wm) >= BatchThreshold THEN "batch_ready"
  ELSE "under_batch"

StaleCut == \E i \in 1..Len(chunks) : chunks[i].cut # configuredCut

RebuildOf(trigger) ==
  IF RebuildStaleCut
    THEN decideRebuild(IF StaleCut THEN "stale" ELSE "current", activity, trigger, "native")
    ELSE "keep"

WatermarkCheckOf(snapIdx, curIdx, curWm, targetEnd) ==
  IF curIdx = snapIdx THEN "matches_snapshot"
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
  /\ configuredCut \in 0..MaxCutChanges
  /\ nextIndex \in Nat
  /\ snapIndex \in [Workers -> Nat]
  /\ snapCut \in [Workers -> 0..MaxCutChanges]
  /\ snapRebuild \in [Workers -> BOOLEAN]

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
  /\ configuredCut = 0
  /\ nextIndex = 1
  /\ snapIndex = [w \in Workers |-> 1]
  /\ snapCut = [w \in Workers |-> 0]
  /\ snapRebuild = [w \in Workers |-> FALSE]

(* Operator *)

ChangeCut ==
  /\ configuredCut < MaxCutChanges
  /\ configuredCut' = configuredCut + 1
  /\ UNCHANGED <<committedSeq, requestsStarted, activity, watermark, chunks, wakePending,
                 workerState, snapWatermark, snapEnd, droppedWakes, crashes,
                 nextIndex, snapIndex, snapCut, snapRebuild>>

(* TurnPublisher *)

StartRequest ==
  /\ activity = "quiet"
  /\ committedSeq < MaxSeq
  /\ requestsStarted < MaxRequests
  /\ activity' = "active"
  /\ requestsStarted' = requestsStarted + 1
  /\ UNCHANGED <<committedSeq, watermark, chunks, wakePending,
                 workerState, snapWatermark, snapEnd, droppedWakes, crashes, cutVars>>

PublishMessageDelivered ==
  /\ activity = "active"
  /\ committedSeq < MaxSeq
  /\ committedSeq' = committedSeq + 1
  /\ wakePending' = TRUE
  /\ UNCHANGED <<requestsStarted, activity, watermark, chunks, workerState,
                 snapWatermark, snapEnd, droppedWakes, crashes, cutVars>>

PublishMessageDroppedWake ==
  /\ activity = "active"
  /\ committedSeq < MaxSeq
  /\ droppedWakes < MaxDroppedWakes
  /\ committedSeq' = committedSeq + 1
  /\ droppedWakes' = droppedWakes + 1
  /\ UNCHANGED <<requestsStarted, activity, watermark, chunks, wakePending,
                 workerState, snapWatermark, snapEnd, crashes, cutVars>>

FinishRequestDelivered ==
  /\ activity = "active"
  /\ activity' = "quiet"
  /\ wakePending' = TRUE
  /\ UNCHANGED <<committedSeq, requestsStarted, watermark, chunks, workerState,
                 snapWatermark, snapEnd, droppedWakes, crashes, cutVars>>

FinishRequestDroppedWake ==
  /\ activity = "active"
  /\ droppedWakes < MaxDroppedWakes
  /\ activity' = "quiet"
  /\ droppedWakes' = droppedWakes + 1
  /\ UNCHANGED <<committedSeq, requestsStarted, watermark, chunks, wakePending,
                 workerState, snapWatermark, snapEnd, crashes, cutVars>>

(* Background Daemon & Explicit Reindex Workers *)

Prepare(w, rebuild) ==
  /\ workerState' = [workerState EXCEPT ![w] = "embedding"]
  /\ snapWatermark' = [snapWatermark EXCEPT ![w] = IF rebuild THEN 0 ELSE watermark]
  /\ snapEnd' = [snapEnd EXCEPT ![w] = committedSeq]
  /\ snapIndex' = [snapIndex EXCEPT ![w] = nextIndex]
  /\ snapCut' = [snapCut EXCEPT ![w] = configuredCut]
  /\ snapRebuild' = [snapRebuild EXCEPT ![w] = rebuild]
  /\ IF rebuild /\ ~AtomicRebuild
       THEN chunks' = <<>> /\ watermark' = 0
       ELSE UNCHANGED <<chunks, watermark>>

StartDaemonPass ==
  /\ workerState["daemon"] = "idle"
  /\ wakePending
  /\ LET backlog == BacklogOf(committedSeq, watermark)
         leanDecision == decideIndex(backlog, activity, "background", "native")
         rebuild == RebuildOf("background") = "rebuild"
         decision ==
           IF ~RespectQuietFlush /\ activity = "quiet" /\ backlog = "under_batch"
             THEN "defer"
             ELSE leanDecision
     IN /\ wakePending' = FALSE
        /\ IF rebuild \/ decision = "flush"
             THEN Prepare("daemon", rebuild)
             ELSE UNCHANGED <<workerState, snapWatermark, snapEnd, snapIndex, snapCut,
                              snapRebuild, chunks, watermark>>
  /\ UNCHANGED <<committedSeq, requestsStarted, activity, droppedWakes, crashes,
                 configuredCut, nextIndex>>

StartReindexPass ==
  /\ workerState["reindex"] = "idle"
  /\ LET backlog == BacklogOf(committedSeq, watermark)
         decision == decideIndex(backlog, activity, "explicit_reindex", "native")
         rebuild == RebuildOf("explicit_reindex") = "rebuild"
     IN /\ rebuild \/ decision = "flush"
        /\ Prepare("reindex", rebuild)
  /\ UNCHANGED <<committedSeq, requestsStarted, activity, wakePending, droppedWakes, crashes,
                 configuredCut, nextIndex>>

FinishCommit(w) ==
  /\ workerState[w] = "embedding"
  /\ LET check == WatermarkCheckOf(snapIndex[w], nextIndex, watermark, snapEnd[w])
         cut == IF \E i \in 1..Len(chunks) : chunks[i].cut # snapCut[w]
                  THEN "stale" ELSE "current"
         decision == IF CheckWatermark THEN decideCommit(check, cut) ELSE "commit_chunks"
         written == [start |-> snapWatermark[w] + 1, end |-> snapEnd[w], cut |-> snapCut[w]]
     IN /\ workerState' = [workerState EXCEPT ![w] = "idle"]
        /\ IF decision = "commit_chunks"
             THEN /\ chunks' = IF snapRebuild[w] THEN <<written>> ELSE Append(chunks, written)
                  /\ watermark' = IF snapEnd[w] > watermark THEN snapEnd[w] ELSE watermark
                  /\ nextIndex' = nextIndex + 1
                  /\ UNCHANGED wakePending
             ELSE /\ UNCHANGED <<chunks, watermark, nextIndex>>
                  /\ wakePending' =
                       IF decision = "retry_from_fresh_watermark" /\ w = "daemon"
                         THEN TRUE
                         ELSE wakePending
  /\ UNCHANGED <<committedSeq, requestsStarted, activity, snapWatermark, snapEnd, droppedWakes,
                 crashes, configuredCut, snapIndex, snapCut, snapRebuild>>

CrashWorker(w) ==
  /\ workerState[w] = "embedding"
  /\ crashes < MaxCrashes
  /\ workerState' = [workerState EXCEPT ![w] = "idle"]
  /\ crashes' = crashes + 1
  /\ UNCHANGED <<committedSeq, requestsStarted, activity, watermark, chunks, wakePending,
                 snapWatermark, snapEnd, droppedWakes, cutVars>>

PeriodicSweep ==
  /\ EnableSweep
  /\ ~wakePending
  /\ workerState["daemon"] = "idle"
  /\ committedSeq > watermark \/ StaleCut
  /\ wakePending' = TRUE
  /\ UNCHANGED <<committedSeq, requestsStarted, activity, watermark, chunks, workerState,
                 snapWatermark, snapEnd, droppedWakes, crashes, cutVars>>

Next ==
  \/ ChangeCut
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

IndexedStaysSearchable ==
  [][watermark' >= watermark]_vars

EventuallyConfiguredCut ==
  <>[]~StaleCut

====
