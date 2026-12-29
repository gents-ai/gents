---- MODULE StoreMigrationReplay ----
\* lean: StoreMigration.migrationStep, StoreMigration.mayFinish
\* crates: gents-store
\* models: StoreMigration.admitMigrationStart, StoreMigration.replayPhase1, StoreMigration.replayPhase2, StoreMigration.replayStore
(***************************************************************************)
(* One stopped-home migration, a runtime draining work, and a competing    *)
(* lock holder. The journal and directory renames are durable atomic steps. *)
(* A request and its terminal message exercise a deferred forward edge and *)
(* an immutable back edge. Rows follow the stage through the rename. The   *)
(* attempt number distinguishes fresh writes from abandoned copies.        *)
(* Liveness assumes the valid target passes boot and storage makes progress. *)
(***************************************************************************)
EXTENDS Naturals, LeanDecision_StoreMigration

CONSTANTS RequireStoppedRuntime, RequireCleanStageOnRetry, RequirePhase2BeforeVerify,
          RequireSourceDigestBeforeRetire, MaxCrashes

VARIABLES running, lock, pc, crashes, phase, source, stage, retired,
          rows, manifest, acceptedOnce, sourceGen, stagedForGen

process == <<running, lock, pc, crashes>>
disk == <<phase, source, stage, retired, rows, manifest, sourceGen, stagedForGen>>
vars == <<process, disk, acceptedOnce>>

Init ==
  /\ running = TRUE
  /\ lock \in {"free", "other"}
  /\ pc = "waiting"
  /\ crashes = 0
  /\ phase = "absent"
  /\ source = "original"
  /\ stage = FALSE
  /\ retired = FALSE
  /\ rows = {}
  /\ manifest = FALSE
  /\ acceptedOnce = FALSE
  /\ sourceGen = 0
  /\ stagedForGen = 0

Action == IF phase = "absent" THEN "begin"
          ELSE migrationStep(phase, source # "empty", stage, retired)

StopRuntime ==
  /\ running
  /\ running' = FALSE
  /\ UNCHANGED <<lock, pc, crashes, disk, acceptedOnce>>

ReleaseOther ==
  /\ lock = "other"
  /\ lock' = "free"
  /\ UNCHANGED <<running, pc, crashes, disk, acceptedOnce>>

Acquire ==
  /\ pc = "waiting"
  /\ lock = "free"
  /\ (~RequireStoppedRuntime \/ ~running)
  /\ lock' = "held"
  /\ pc' = "dispatch"
  /\ UNCHANGED <<running, crashes, disk, acceptedOnce>>

Begin ==
  /\ pc = "dispatch"
  /\ Action = "begin"
  /\ phase' = "staging"
  /\ UNCHANGED <<process, source, stage, retired, rows, manifest, sourceGen, stagedForGen, acceptedOnce>>

PrepareStage ==
  /\ pc = "dispatch"
  /\ Action = "stage_and_transform"
  /\ stage' = TRUE
  /\ rows' = IF RequireCleanStageOnRetry THEN {} ELSE rows
  /\ manifest' = FALSE
  /\ stagedForGen' = sourceGen
  /\ pc' = "request"
  /\ UNCHANGED <<running, lock, crashes, phase, source, retired, sourceGen, acceptedOnce>>

WriteRequest ==
  /\ pc = "request"
  /\ rows' = rows \cup {[attempt |-> crashes, id |-> 101, peer |-> 0]}
  /\ pc' = "message"
  /\ UNCHANGED <<running, lock, crashes, phase, source, stage, retired, manifest, sourceGen, stagedForGen, acceptedOnce>>

WriteMessage ==
  /\ pc = "message"
  /\ rows' = rows \cup {[attempt |-> crashes, id |-> 102, peer |-> 101]}
  /\ pc' = "phase2"
  /\ UNCHANGED <<running, lock, crashes, phase, source, stage, retired, manifest, sourceGen, stagedForGen, acceptedOnce>>

PatchRequest ==
  /\ pc = "phase2"
  /\ rows' = {IF r.id = 101 /\ r.attempt = crashes THEN [r EXCEPT !.peer = 102] ELSE r : r \in rows}
  /\ pc' = "patched"
  /\ UNCHANGED <<running, lock, crashes, phase, source, stage, retired, manifest, sourceGen, stagedForGen, acceptedOnce>>

WriteManifest ==
  /\ (pc = "patched" \/ (~RequirePhase2BeforeVerify /\ pc = "phase2"))
  /\ manifest' = TRUE
  /\ pc' = "verify"
  /\ UNCHANGED <<running, lock, crashes, phase, source, stage, retired, rows, sourceGen, stagedForGen, acceptedOnce>>

RecordVerified ==
  /\ pc = "verify"
  /\ manifest
  /\ phase' = "verified"
  /\ pc' = "dispatch"
  /\ UNCHANGED <<running, lock, crashes, source, stage, retired, rows, manifest, sourceGen, stagedForGen, acceptedOnce>>

ResetStaleStage ==
  /\ pc = "dispatch"
  /\ Action = "retire_source"
  /\ RequireSourceDigestBeforeRetire
  /\ stagedForGen # sourceGen
  /\ stage' = FALSE
  /\ rows' = {}
  /\ manifest' = FALSE
  /\ phase' = "staging"
  /\ UNCHANGED <<process, source, retired, sourceGen, stagedForGen, acceptedOnce>>

RetireSource ==
  /\ pc = "dispatch"
  /\ Action = "retire_source"
  /\ (~RequireSourceDigestBeforeRetire \/ stagedForGen = sourceGen)
  /\ source' = "empty"
  /\ retired' = TRUE
  /\ UNCHANGED <<process, phase, stage, rows, manifest, sourceGen, stagedForGen, acceptedOnce>>

PromoteStage ==
  /\ pc = "dispatch"
  /\ Action = "promote_stage"
  /\ source' = "target"
  /\ stage' = FALSE
  /\ UNCHANGED <<process, phase, retired, rows, manifest, sourceGen, stagedForGen, acceptedOnce>>

RecordPromoted ==
  /\ pc = "dispatch"
  /\ Action = "record_promoted"
  /\ phase' = "promoted"
  /\ UNCHANGED <<process, source, stage, retired, rows, manifest, sourceGen, stagedForGen, acceptedOnce>>

AcceptBoot ==
  /\ pc = "dispatch"
  /\ Action = "verify_and_finish"
  /\ manifest
  /\ pc' = "accepted"
  /\ acceptedOnce' = TRUE
  /\ UNCHANGED <<running, lock, crashes, disk>>

ReclaimSource ==
  /\ retired
  /\ Action = "verify_and_finish"
  /\ mayFinish(phase, pc = "accepted")
  /\ retired' = FALSE
  /\ UNCHANGED <<process, phase, source, stage, rows, manifest, sourceGen, stagedForGen, acceptedOnce>>

FinishMigration ==
  /\ ~retired
  /\ Action = "verify_and_finish"
  /\ mayFinish(phase, pc = "accepted")
  /\ phase' = "absent"
  /\ lock' = "free"
  /\ pc' = "done"
  /\ UNCHANGED <<running, crashes, source, stage, retired, rows, manifest, sourceGen, stagedForGen, acceptedOnce>>

IncumbentMutateSource ==
  /\ lock = "free"
  /\ source = "original"
  /\ phase = "verified"
  /\ sourceGen < 1
  /\ sourceGen' = sourceGen + 1
  /\ UNCHANGED <<process, phase, source, stage, retired, rows, manifest, stagedForGen, acceptedOnce>>

Crash ==
  /\ lock = "held"
  /\ crashes < MaxCrashes
  /\ crashes' = crashes + 1
  /\ lock' = "free"
  /\ pc' = "waiting"
  /\ UNCHANGED <<running, disk, acceptedOnce>>

Progress ==
  \/ StopRuntime \/ ReleaseOther \/ Acquire \/ Begin \/ PrepareStage
  \/ WriteRequest \/ WriteMessage \/ PatchRequest \/ WriteManifest \/ RecordVerified
  \/ ResetStaleStage \/ RetireSource \/ PromoteStage \/ RecordPromoted \/ AcceptBoot
  \/ ReclaimSource \/ FinishMigration

Next == Progress \/ Crash \/ IncumbentMutateSource
Spec == Init /\ [][Next]_vars /\ WF_vars(Progress)

NoLiveRuntimeDuringStaging ==
  /\ (phase # "absent" => ~running)
  /\ (pc \notin {"waiting", "done"} => lock = "held")

SourceUntouchedUntilVerified ==
  source # "original" => manifest /\ (phase \in {"verified", "promoted"} \/ pc = "done")

NoDanglingRefInPromotedStore ==
  source = "target" =>
    /\ {r.id : r \in rows} = {101, 102}
    /\ \A r \in rows : \E t \in rows : t.id = r.peer /\ t.id # r.id

NoStalePartialStagePromoted ==
  source = "target" => \A r, t \in rows : r.attempt = t.attempt

NoStaleSourcePromoted ==
  source = "target" => stagedForGen = sourceGen

SourcePreservedUntilVerifiedAccept ==
  source = "original" \/ retired \/ (source = "target" /\ acceptedOnce)

EventuallyPromotedAndReclaimed ==
  <>(source = "target" /\ acceptedOnce /\ ~retired /\ phase = "absent" /\ pc = "done")
====
