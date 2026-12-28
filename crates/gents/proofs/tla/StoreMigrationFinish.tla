---- MODULE StoreMigrationFinish ----
\* lean: StoreMigration.migrationStep, StoreMigration.mayFinish
\* crates: gents-store
(***************************************************************************)
(* Crash-safe staged store migration promotion and verified-boot cleanup   *)
(* of `data.migration-source/` (`finish_staged_migration`).                *)
(*                                                                         *)
(* A staged migration advances through `staging -> verified -> promoted`   *)
(* under the exclusive store lock. On subsequent boot, preflight validates *)
(* the opened store AND checks that the store manifest's `(lineage,        *)
(* migrated_from)` matches the promoted journal's `(to_lineage,            *)
(* from_lineage)` before passing `target_accepted = TRUE` to `mayFinish`.  *)
(***************************************************************************)
EXTENDS Naturals, LeanDecision_StoreMigration

CONSTANTS
  RequirePromotedBeforeFinish,
  RequireManifestLineageMatch

VARIABLES
  journalPresent,
  phase,          \* "staging" | "verified" | "promoted"
  sourceExists,
  stageExists,
  retiredExists,
  manifestMatches, \* whether opened store manifest matches journal (to_lineage, from_lineage)
  bootVerified,
  prematureDelete,
  wrongLineageDelete

vars == <<
  journalPresent, phase, sourceExists, stageExists, retiredExists,
  manifestMatches, bootVerified, prematureDelete, wrongLineageDelete
>>

Init ==
  /\ journalPresent = TRUE
  /\ phase = "staging"
  /\ sourceExists = TRUE
  /\ stageExists = FALSE
  /\ retiredExists = FALSE
  /\ manifestMatches \in BOOLEAN
  /\ bootVerified = FALSE
  /\ prematureDelete = FALSE
  /\ wrongLineageDelete = FALSE

StageAndVerify ==
  /\ journalPresent
  /\ migrationStep(phase, sourceExists, stageExists, retiredExists) = "stage_and_transform"
  /\ stageExists' = TRUE
  /\ phase' = "verified"
  /\ UNCHANGED <<journalPresent, sourceExists, retiredExists, manifestMatches,
                 bootVerified, prematureDelete, wrongLineageDelete>>

RetireSource ==
  /\ journalPresent
  /\ migrationStep(phase, sourceExists, stageExists, retiredExists) = "retire_source"
  /\ sourceExists' = FALSE
  /\ retiredExists' = TRUE
  /\ UNCHANGED <<journalPresent, phase, stageExists, manifestMatches,
                 bootVerified, prematureDelete, wrongLineageDelete>>

PromoteStage ==
  /\ journalPresent
  /\ migrationStep(phase, sourceExists, stageExists, retiredExists) = "promote_stage"
  /\ sourceExists' = TRUE
  /\ stageExists' = FALSE
  /\ UNCHANGED <<journalPresent, phase, retiredExists, manifestMatches,
                 bootVerified, prematureDelete, wrongLineageDelete>>

RecordPromoted ==
  /\ journalPresent
  /\ migrationStep(phase, sourceExists, stageExists, retiredExists) = "record_promoted"
  /\ phase' = "promoted"
  /\ UNCHANGED <<journalPresent, sourceExists, stageExists, retiredExists,
                 manifestMatches, bootVerified, prematureDelete, wrongLineageDelete>>

\* Verified boot preflight opens and validates the promoted target store
\* (only after `PromoteStage` has placed the migrated target at `data/` and
\* retired the pre-migration source to `data.migration-source/`).
BootPreflight ==
  /\ sourceExists
  /\ retiredExists
  /\ ~stageExists
  /\ ~bootVerified
  /\ bootVerified' = TRUE
  /\ UNCHANGED <<journalPresent, phase, sourceExists, stageExists, retiredExists,
                 manifestMatches, prematureDelete, wrongLineageDelete>>

\* Boot finishes staged migration and reclaims `data.migration-source` + journal.
FinishMigration ==
  /\ journalPresent
  /\ retiredExists
  /\ bootVerified
  /\ LET accepted == IF RequireManifestLineageMatch THEN manifestMatches ELSE TRUE
         allowed == IF RequirePromotedBeforeFinish
                      THEN mayFinish(phase, accepted)
                           /\ migrationStep(phase, sourceExists, stageExists, retiredExists) = "verify_and_finish"
                      ELSE accepted
     IN /\ allowed
        /\ prematureDelete' = (prematureDelete \/ phase # "promoted")
        /\ wrongLineageDelete' = (wrongLineageDelete \/ ~manifestMatches)
        /\ retiredExists' = FALSE
        /\ journalPresent' = FALSE
        /\ UNCHANGED <<phase, sourceExists, stageExists, manifestMatches, bootVerified>>

Next ==
  \/ StageAndVerify
  \/ RetireSource
  \/ PromoteStage
  \/ RecordPromoted
  \/ BootPreflight
  \/ FinishMigration

Spec ==
  /\ Init
  /\ [][Next]_vars
  /\ WF_vars(StageAndVerify)
  /\ WF_vars(RetireSource)
  /\ WF_vars(PromoteStage)
  /\ WF_vars(RecordPromoted)
  /\ WF_vars(BootPreflight)
  /\ WF_vars(FinishMigration)

SourcePreservedUntilVerifiedAccept == ~prematureDelete
NoWrongLineageFinish == ~wrongLineageDelete
RetiredSourceEventuallyReclaimed == manifestMatches ~> (~retiredExists /\ ~journalPresent)

====
