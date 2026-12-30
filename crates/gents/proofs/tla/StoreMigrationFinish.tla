---- MODULE StoreMigrationFinish ----
\* lean: StoreMigration.migrationStep, StoreMigration.mayFinish, StoreMigration.classifyPromotedJournal
\* crates: gents-store
(***************************************************************************)
(* Crash-safe staged store migration promotion, verified-boot cleanup of   *)
(* `data.migration-source/` (`finish_staged_migration`), and prior-hop     *)
(* promoted journal reclamation when a newer binary arrives before the     *)
(* prior hop finished its post-promotion cleanup.                          *)
(*                                                                         *)
(* Current-hop boot preflight validates the opened store AND checks that   *)
(* the store manifest's `(lineage, migrated_from)` matches the promoted    *)
(* journal's `(to_lineage, from_lineage)` before passing                   *)
(* `target_accepted = TRUE` to `mayFinish`.                                *)
(*                                                                         *)
(* Prior-hop reclamation checks `classifyPromotedJournal` requiring BOTH   *)
(* `manifestMatches` (no contradicting `migrated_from`) AND                *)
(* `priorTargetVerified` (MANIFEST + provenance HMAC + openable read).     *)
(***************************************************************************)
EXTENDS Naturals, LeanDecision_StoreMigration

CONSTANTS
  RequirePromotedBeforeFinish,
  RequireManifestLineageMatch,
  RequirePriorHopVerified

VARIABLES
  journalPresent,
  phase,          \* "staging" | "verified" | "promoted"
  sourceExists,
  stageExists,
  retiredExists,
  matchesTarget,  \* whether arriving binary targets journal.to_lineage (FALSE = newer binary)
  manifestMatches, \* whether live store manifest matches journal (to_lineage, from_lineage)
  priorTargetVerified, \* whether prior-hop target passed MANIFEST + provenance HMAC + openable check
  bootVerified,
  prematureDelete,
  wrongLineageDelete,
  unverifiedPriorHopReclaim

vars == <<
  journalPresent, phase, sourceExists, stageExists, retiredExists,
  matchesTarget, manifestMatches, priorTargetVerified, bootVerified,
  prematureDelete, wrongLineageDelete, unverifiedPriorHopReclaim
>>

Init ==
  /\ journalPresent = TRUE
  /\ phase = "staging"
  /\ sourceExists = TRUE
  /\ stageExists = FALSE
  /\ retiredExists = FALSE
  /\ matchesTarget \in BOOLEAN
  /\ manifestMatches \in BOOLEAN
  /\ priorTargetVerified \in BOOLEAN
  /\ bootVerified = FALSE
  /\ prematureDelete = FALSE
  /\ wrongLineageDelete = FALSE
  /\ unverifiedPriorHopReclaim = FALSE

StageAndVerify ==
  /\ journalPresent
  /\ migrationStep(phase, sourceExists, stageExists, retiredExists) = "stage_and_transform"
  /\ stageExists' = TRUE
  /\ phase' = "verified"
  /\ UNCHANGED <<journalPresent, sourceExists, retiredExists, matchesTarget,
                 manifestMatches, priorTargetVerified, bootVerified,
                 prematureDelete, wrongLineageDelete, unverifiedPriorHopReclaim>>

RetireSource ==
  /\ journalPresent
  /\ migrationStep(phase, sourceExists, stageExists, retiredExists) = "retire_source"
  /\ sourceExists' = FALSE
  /\ retiredExists' = TRUE
  /\ UNCHANGED <<journalPresent, phase, stageExists, matchesTarget,
                 manifestMatches, priorTargetVerified, bootVerified,
                 prematureDelete, wrongLineageDelete, unverifiedPriorHopReclaim>>

PromoteStage ==
  /\ journalPresent
  /\ migrationStep(phase, sourceExists, stageExists, retiredExists) = "promote_stage"
  /\ sourceExists' = TRUE
  /\ stageExists' = FALSE
  /\ UNCHANGED <<journalPresent, phase, retiredExists, matchesTarget,
                 manifestMatches, priorTargetVerified, bootVerified,
                 prematureDelete, wrongLineageDelete, unverifiedPriorHopReclaim>>

RecordPromoted ==
  /\ journalPresent
  /\ migrationStep(phase, sourceExists, stageExists, retiredExists) = "record_promoted"
  /\ phase' = "promoted"
  /\ UNCHANGED <<journalPresent, sourceExists, stageExists, retiredExists,
                 matchesTarget, manifestMatches, priorTargetVerified, bootVerified,
                 prematureDelete, wrongLineageDelete, unverifiedPriorHopReclaim>>

\* Verified boot preflight opens and validates the promoted target store
\* (only after `PromoteStage` has placed the migrated target at `data/` and
\* retired the pre-migration source to `data.migration-source/`).
BootPreflight ==
  /\ matchesTarget
  /\ sourceExists
  /\ retiredExists
  /\ ~stageExists
  /\ ~bootVerified
  /\ bootVerified' = TRUE
  /\ UNCHANGED <<journalPresent, phase, sourceExists, stageExists, retiredExists,
                 matchesTarget, manifestMatches, priorTargetVerified,
                 prematureDelete, wrongLineageDelete, unverifiedPriorHopReclaim>>

\* Current-hop boot finishes staged migration and reclaims `data.migration-source` + journal.
FinishMigration ==
  /\ matchesTarget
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
        /\ UNCHANGED <<phase, sourceExists, stageExists, matchesTarget,
                       manifestMatches, priorTargetVerified, bootVerified,
                       unverifiedPriorHopReclaim>>

\* Newer binary reclaims a completed prior-hop promoted journal before staging
\* the next hop, only after Lean `classifyPromotedJournal` admits
\* `stale_promoted_prior_hop` (manifest matches journal and prior target verified).
ReclaimPriorHop ==
  /\ ~matchesTarget
  /\ journalPresent
  /\ sourceExists
  /\ retiredExists
  /\ LET classified ==
           IF RequirePriorHopVerified
             THEN classifyPromotedJournal(FALSE, manifestMatches, priorTargetVerified, TRUE, stageExists)
             ELSE "stale_promoted_prior_hop"
         allowed ==
           IF RequirePromotedBeforeFinish
             THEN classified = "stale_promoted_prior_hop"
                  /\ mayFinish(phase, TRUE)
                  /\ migrationStep(phase, sourceExists, stageExists, retiredExists) = "verify_and_finish"
             ELSE classified = "stale_promoted_prior_hop"
     IN /\ allowed
        /\ prematureDelete' = (prematureDelete \/ phase # "promoted")
        /\ wrongLineageDelete' = (wrongLineageDelete \/ ~manifestMatches)
        /\ unverifiedPriorHopReclaim' =
             (unverifiedPriorHopReclaim \/ ~manifestMatches \/ ~priorTargetVerified)
        /\ retiredExists' = FALSE
        /\ journalPresent' = FALSE
        /\ UNCHANGED <<phase, sourceExists, stageExists, matchesTarget,
                       manifestMatches, priorTargetVerified, bootVerified>>

Next ==
  \/ StageAndVerify
  \/ RetireSource
  \/ PromoteStage
  \/ RecordPromoted
  \/ BootPreflight
  \/ FinishMigration
  \/ ReclaimPriorHop

Spec ==
  /\ Init
  /\ [][Next]_vars
  /\ WF_vars(StageAndVerify)
  /\ WF_vars(RetireSource)
  /\ WF_vars(PromoteStage)
  /\ WF_vars(RecordPromoted)
  /\ WF_vars(BootPreflight)
  /\ WF_vars(FinishMigration)
  /\ WF_vars(ReclaimPriorHop)

SourcePreservedUntilVerifiedAccept == ~prematureDelete
NoWrongLineageFinish == ~wrongLineageDelete
NoUnverifiedPriorHopReclaim == ~unverifiedPriorHopReclaim
RetiredSourceEventuallyReclaimed ==
  (manifestMatches /\ (matchesTarget \/ priorTargetVerified)) ~> (~retiredExists /\ ~journalPresent)

====
