import Lean
import Proofs.Store.StoreMigration
import Proofs.Store.StoreMigration.UpgradeContract

/-!
Explicit pre-promotion verification gates, commit-point stage sealing, and
inductive crash-safety / recovery proofs for staged store migrations.

Every staged migration must pass ALL seven verification gates inside the
isolated `data.migration-stage/` directory while `data/` remains strictly
read-only and byte-untouched:
1. `docCountParity` — per-collection document count parity (accounting for
   explicitly retired collections declared in the `UpgradePlan`)
2. `identityDidParity` — Node DID, User (NAC owner) DID, and all Agent DIDs
   preserved identically
3. `acpReadProbe` — positive authorized read + negative outsider read (`0` rows)
   through real DefraDB ACP
4. `acpWriteProbe` — NAC enabled, User owns NAC, Node holds
   `nodeRuntimePermissions` and does not hold `bypass-dac` / NAC admin
5. `schemaCompatible` — `store_compat::fingerprint(target_ids)` and
   `validate_binding` pass on the staged store
6. `manifestWritten` — `.gents-store-manifest.json` written and fsynced with
   target `contract_version`, target `lineage`, and `migrated_from = Some(from)`
7. `provenanceHmacWritten` — `.gents-private-backend-v<to>` HMAC-SHA256 marker
   written and fsynced strictly LAST after manifest and compatibility stamp

Machine-checked below:
- Failed verification NEVER advances the journal to `verified`, NEVER promotes
  `stage/`, and NEVER mutates `data/`.
- Every promoted store in every reachable crash/recovery trace passed all seven
  verification gates.
- Across all reachable states (including arbitrary crashes), either the
  original source store is intact on disk (`data/` or `data.migration-source/`)
  or a fully verified target store has been promoted AND accepted on boot.
- From every reachable crash point, a finite legal recovery trace finishes the
  migration cleanly.
-/

namespace StoreMigration

/-- Explicit typed verdict of the pre-promotion verification suite run against
`data.migration-stage/` before `MigrationPhase.verified` may be recorded. -/
inductive VerifyOutcome where
  | passed
  | failedDocCountParity
  | failedIdentityDidParity
  | failedAcpReadProbe
  | failedAcpWriteProbe
  | failedSchemaCompatibility
  | failedManifestWrite
  | failedProvenanceHmac
  deriving BEq, DecidableEq, Repr, Lean.ToJson

/-- Evaluate the seven pre-promotion verification gates in deterministic
diagnostic order. Returns `.passed` iff EVERY gate succeeded. -/
def evaluateVerification
    (docCountParity identityDidParity acpReadProbe acpWriteProbe
     schemaCompatible manifestWritten provenanceHmacWritten : Bool) : VerifyOutcome :=
  if !docCountParity then .failedDocCountParity
  else if !identityDidParity then .failedIdentityDidParity
  else if !acpReadProbe then .failedAcpReadProbe
  else if !acpWriteProbe then .failedAcpWriteProbe
  else if !schemaCompatible then .failedSchemaCompatibility
  else if !manifestWritten then .failedManifestWrite
  else if !provenanceHmacWritten then .failedProvenanceHmac
  else .passed

/-- Strict commit-point sealing order for `data.migration-stage/` after
transform and probes succeed (`FreshBackendStore::finish` order).
The `.gents-private-backend-v<N>` provenance HMAC marker is strictly LAST. -/
inductive StageSealAction where
  | writeDeploymentRecord
  | writeCompatibilityStamp
  | writeManifest
  | writeProvenanceHmac
  | sealed
  | refuse
  deriving BEq, DecidableEq, Repr, Lean.ToJson

def stageSealStep
    (needsDeploymentRecord deploymentWritten compatWritten
     manifestWritten provenanceWritten : Bool) : StageSealAction :=
  let depOk := !needsDeploymentRecord || deploymentWritten
  if provenanceWritten then
    if depOk && compatWritten && manifestWritten then .sealed else .refuse
  else if manifestWritten then
    if depOk && compatWritten then .writeProvenanceHmac else .refuse
  else if compatWritten then
    if depOk then .writeManifest else .refuse
  else if !depOk then
    .writeDeploymentRecord
  else
    .writeCompatibilityStamp

/-- Journal phase transition produced by running the verification suite. -/
inductive VerificationTransition where
  | advanceToVerified
  | abortKeepSource
  | refuse
  deriving BEq, DecidableEq, Repr, Lean.ToJson

def verificationTransition (phase : MigrationPhase) (outcome : VerifyOutcome) :
    VerificationTransition :=
  match phase, outcome with
  | .staging, .passed => .advanceToVerified
  | .staging, _ => .abortKeepSource
  | _, _ => .refuse

-- Direct gate theorems

theorem evaluateVerification_passed_iff
    (docCountParity identityDidParity acpReadProbe acpWriteProbe
     schemaCompatible manifestWritten provenanceHmacWritten : Bool) :
    evaluateVerification docCountParity identityDidParity acpReadProbe acpWriteProbe
      schemaCompatible manifestWritten provenanceHmacWritten = .passed ↔
      docCountParity = true ∧ identityDidParity = true ∧ acpReadProbe = true ∧
      acpWriteProbe = true ∧ schemaCompatible = true ∧ manifestWritten = true ∧
      provenanceHmacWritten = true := by
  cases docCountParity <;> cases identityDidParity <;> cases acpReadProbe <;>
    cases acpWriteProbe <;> cases schemaCompatible <;> cases manifestWritten <;>
    cases provenanceHmacWritten <;> decide

theorem failed_verification_never_advances_phase
    (phase : MigrationPhase) (outcome : VerifyOutcome) (hFail : outcome ≠ .passed) :
    verificationTransition phase outcome ≠ .advanceToVerified := by
  cases phase <;> cases outcome <;> simp_all [verificationTransition]

theorem provenance_hmac_is_strictly_last
    (needsDep depWritten compatWritten manWritten provWritten : Bool)
    (h : stageSealStep needsDep depWritten compatWritten manWritten provWritten =
      .writeProvenanceHmac) :
    compatWritten = true ∧ manWritten = true ∧ provWritten = false ∧
      (needsDep = true → depWritten = true) := by
  cases needsDep <;> cases depWritten <;> cases compatWritten <;>
    cases manWritten <;> cases provWritten <;> simp_all [stageSealStep]

theorem sealed_stage_has_all_artifacts
    (needsDep depWritten compatWritten manWritten provWritten : Bool)
    (h : stageSealStep needsDep depWritten compatWritten manWritten provWritten = .sealed) :
    compatWritten = true ∧ manWritten = true ∧ provWritten = true ∧
      (needsDep = true → depWritten = true) := by
  cases needsDep <;> cases depWritten <;> cases compatWritten <;>
    cases manWritten <;> cases provWritten <;> simp_all [stageSealStep]

-- End-to-end crash-safe staged execution model & inductive safety proofs

/-- Logical contents of a store directory on disk. -/
inductive DirContent where
  | originalSource
  | unverifiedStage
  | verifiedStage
  deriving BEq, DecidableEq, Repr

/-- Inputs observed by a verification attempt during `StageAndTransform`. -/
structure VerifyChecks where
  docCountParity : Bool
  identityDidParity : Bool
  acpReadProbe : Bool
  acpWriteProbe : Bool
  schemaCompatible : Bool
  manifestWritten : Bool
  provenanceHmacWritten : Bool
  deriving BEq, DecidableEq, Repr

def VerifyChecks.outcome (c : VerifyChecks) : VerifyOutcome :=
  evaluateVerification c.docCountParity c.identityDidParity c.acpReadProbe
    c.acpWriteProbe c.schemaCompatible c.manifestWritten c.provenanceHmacWritten

/-- Durable on-disk state of a home undergoing a staged migration. -/
structure StagedDiskState where
  source : Option DirContent
  stage : Option DirContent
  retired : Option DirContent
  journal : Option MigrationPhase
  /-- Ghost evidence: all seven verification gates passed on the staged copy. -/
  allGatesPassed : Bool
  /-- Ghost evidence: promoted target passed verified boot preflight and
  manifest `(lineage, migrated_from)` matched the journal. -/
  bootAccepted : Bool
  /-- Ghost evidence: migration completed and reclaimed retired source + journal. -/
  finished : Bool
  deriving BEq, DecidableEq, Repr

/-- Initial on-disk state of an older home before migration begins. -/
def StagedDiskState.initial : StagedDiskState :=
  { source := some .originalSource
    stage := none
    retired := none
    journal := none
    allGatesPassed := false
    bootAccepted := false
    finished := false }

/-- Atomic durable steps (including arbitrary crashes and failed verifications)
governed by `StoreMigration.migrationStep`, `StoreMigration.mayFinish`,
`evaluateVerification`, and `verificationTransition`. -/
inductive ExecStep : StagedDiskState → StagedDiskState → Prop where
  /-- Begin staged migration: write `data.migration.json` with `phase = staging`
  before touching `data/`. -/
  | begin (s : StagedDiskState) :
      s.source = some .originalSource →
      s.stage = none →
      s.retired = none →
      s.journal = none →
      s.finished = false →
      ExecStep s { s with journal := some .staging }
  /-- Stage transform started and crashed before verification finished:
  `stage/` holds partial/unverified bytes, `source/` is untouched, journal
  remains in `staging`. -/
  | stagePartialCrash (s : StagedDiskState) :
      s.journal = some .staging →
      migrationStep .staging s.source.isSome s.stage.isSome s.retired.isSome = .stageAndTransform →
      ExecStep s { s with stage := some .unverifiedStage }
  /-- Stage transform + verification suite ran and FAILED at least one gate:
  `stage/` is discarded, `source/` is untouched, journal does NOT advance. -/
  | stageAndVerifyFail (s : StagedDiskState) (checks : VerifyChecks) :
      s.journal = some .staging →
      migrationStep .staging s.source.isSome s.stage.isSome s.retired.isSome = .stageAndTransform →
      verificationTransition .staging checks.outcome = .abortKeepSource →
      ExecStep s { s with stage := none }
  /-- Cleanly abort a failed migration while still in `staging` (before any
  mutation of `data/`): remove `stage/` and `data.migration.json`. -/
  | abortStagingClean (s : StagedDiskState) :
      s.journal = some .staging →
      s.retired = none →
      ExecStep s { s with stage := none, journal := none }
  /-- Stage transform + ALL seven verification gates passed: `stage/` is sealed
  and journal durably records `verified`. -/
  | stageAndVerifyPass (s : StagedDiskState) (checks : VerifyChecks) :
      s.journal = some .staging →
      migrationStep .staging s.source.isSome s.stage.isSome s.retired.isSome = .stageAndTransform →
      verificationTransition .staging checks.outcome = .advanceToVerified →
      ExecStep s { s with
        stage := some .verifiedStage
        journal := some .verified
        allGatesPassed := true }
  /-- Atomic rename `data/` → `data.migration-source/`. -/
  | retireSource (s : StagedDiskState) (p : MigrationPhase) :
      s.journal = some p →
      migrationStep p s.source.isSome s.stage.isSome s.retired.isSome = .retireSource →
      ExecStep s { s with source := none, retired := s.source }
  /-- Atomic rename `data.migration-stage/` → `data/`. -/
  | promoteStage (s : StagedDiskState) (p : MigrationPhase) :
      s.journal = some p →
      migrationStep p s.source.isSome s.stage.isSome s.retired.isSome = .promoteStage →
      ExecStep s { s with source := s.stage, stage := none }
  /-- Durable journal update `verified` → `promoted`. -/
  | recordPromoted (s : StagedDiskState) (p : MigrationPhase) :
      s.journal = some p →
      migrationStep p s.source.isSome s.stage.isSome s.retired.isSome = .recordPromoted →
      ExecStep s { s with journal := some .promoted }
  /-- Verified boot preflight accepts the promoted store and reclaims
  `data.migration-source/` + `data.migration.json`. -/
  | finish (s : StagedDiskState) (p : MigrationPhase) (manifestMatches targetAccepted : Bool) :
      s.journal = some p →
      migrationStep p s.source.isSome s.stage.isSome s.retired.isSome = .verifyAndFinish →
      mayFinish p (manifestMatches && targetAccepted) = true →
      ExecStep s { s with
        retired := none
        journal := none
        bootAccepted := true
        finished := true }
  /-- Process crash / power loss between atomic durable steps: leaves durable
  disk state unchanged. -/
  | crash (s : StagedDiskState) :
      ExecStep s s

/-- Reflexive-transitive closure of `ExecStep`. -/
inductive Reachable : StagedDiskState → Prop where
  | init : Reachable StagedDiskState.initial
  | step {s s' : StagedDiskState} : Reachable s → ExecStep s s' → Reachable s'

/-- Complete structural invariant characterizing every valid durable state of
the crash-safe staged migration machine. -/
def StagedInvariant (s : StagedDiskState) : Prop :=
  -- (0) Pre-start / cleanly aborted
  (s.source = some .originalSource ∧ s.stage = none ∧ s.retired = none ∧
   s.journal = none ∧ s.finished = false) ∨
  -- (1) Staging (no stage yet or partial/unverified stage after crash): `data/` untouched
  (s.source = some .originalSource ∧
   (s.stage = none ∨ s.stage = some .unverifiedStage) ∧
   s.retired = none ∧ s.journal = some .staging ∧ s.finished = false) ∨
  -- (2) Verified, before `RetireSource`
  (s.source = some .originalSource ∧ s.stage = some .verifiedStage ∧
   s.retired = none ∧ s.journal = some .verified ∧
   s.allGatesPassed = true ∧ s.finished = false) ∨
  -- (3) Verified, crashed between `RetireSource` and `PromoteStage`
  (s.source = none ∧ s.stage = some .verifiedStage ∧
   s.retired = some .originalSource ∧ s.journal = some .verified ∧
   s.allGatesPassed = true ∧ s.finished = false) ∨
  -- (4) Verified, crashed between `PromoteStage` and `RecordPromoted`
  (s.source = some .verifiedStage ∧ s.stage = none ∧
   s.retired = some .originalSource ∧ s.journal = some .verified ∧
   s.allGatesPassed = true ∧ s.finished = false) ∨
  -- (5) Promoted, awaiting verified boot preflight to reclaim `retired`
  (s.source = some .verifiedStage ∧ s.stage = none ∧
   s.retired = some .originalSource ∧ s.journal = some .promoted ∧
   s.allGatesPassed = true ∧ s.finished = false) ∨
  -- (6) Finished after verified boot preflight accepted the promoted store
  (s.source = some .verifiedStage ∧ s.stage = none ∧ s.retired = none ∧
   s.journal = none ∧ s.allGatesPassed = true ∧ s.bootAccepted = true ∧
   s.finished = true)

theorem staged_invariant_init : StagedInvariant StagedDiskState.initial := by
  left
  simp [StagedDiskState.initial]

theorem staged_invariant_preserved {s s' : StagedDiskState}
    (hInv : StagedInvariant s) (hStep : ExecStep s s') : StagedInvariant s' := by
  cases hStep with
  | begin hSrc hSt hRet hJ hFin =>
      right; left
      simp [hSrc, hSt, hRet, hFin]
  | stagePartialCrash hJ _ =>
      rcases hInv with h0 | h1 | h2 | h3 | h4 | h5 | h6
      · simp [hJ] at h0
      · right; left
        exact ⟨h1.1, Or.inr rfl, h1.2.2.1, hJ, h1.2.2.2.2⟩
      · simp [hJ] at h2
      · simp [hJ] at h3
      · simp [hJ] at h4
      · simp [hJ] at h5
      · simp [hJ] at h6
  | stageAndVerifyFail _ hJ _ _ =>
      rcases hInv with h0 | h1 | h2 | h3 | h4 | h5 | h6
      · simp [hJ] at h0
      · right; left
        exact ⟨h1.1, Or.inl rfl, h1.2.2.1, hJ, h1.2.2.2.2⟩
      · simp [hJ] at h2
      · simp [hJ] at h3
      · simp [hJ] at h4
      · simp [hJ] at h5
      · simp [hJ] at h6
  | abortStagingClean hJ _ =>
      rcases hInv with h0 | h1 | h2 | h3 | h4 | h5 | h6
      · simp [hJ] at h0
      · left
        exact ⟨h1.1, rfl, h1.2.2.1, rfl, h1.2.2.2.2⟩
      · simp [hJ] at h2
      · simp [hJ] at h3
      · simp [hJ] at h4
      · simp [hJ] at h5
      · simp [hJ] at h6
  | stageAndVerifyPass _ hJ _ _ =>
      rcases hInv with h0 | h1 | h2 | h3 | h4 | h5 | h6
      · simp [hJ] at h0
      · right; right; left
        exact ⟨h1.1, rfl, h1.2.2.1, rfl, rfl, h1.2.2.2.2⟩
      · simp [hJ] at h2
      · simp [hJ] at h3
      · simp [hJ] at h4
      · simp [hJ] at h5
      · simp [hJ] at h6
  | retireSource p hJ hAct =>
      rcases hInv with h0 | h1 | h2 | h3 | h4 | h5 | h6
      · simp [hJ] at h0
      · obtain ⟨hSrc, hSt, hRet, hJ', _⟩ := h1
        rw [hJ'] at hJ; cases hJ
        rcases hSt with hSt | hSt <;> simp [hSrc, hSt, hRet, migrationStep] at hAct
      · obtain ⟨hSrc, hSt, hRet, hJ', hGates, hFin⟩ := h2
        right; right; right; left
        exact ⟨rfl, hSt, hSrc, hJ', hGates, hFin⟩
      · obtain ⟨hSrc, hSt, hRet, hJ', _, _⟩ := h3
        rw [hJ'] at hJ; cases hJ
        simp [hSrc, hSt, hRet, migrationStep] at hAct
      · obtain ⟨hSrc, hSt, hRet, hJ', _, _⟩ := h4
        rw [hJ'] at hJ; cases hJ
        simp [hSrc, hSt, hRet, migrationStep] at hAct
      · obtain ⟨hSrc, hSt, hRet, hJ', _, _⟩ := h5
        rw [hJ'] at hJ; cases hJ
        simp [hSrc, hSt, hRet, migrationStep] at hAct
      · simp [hJ] at h6
  | promoteStage p hJ hAct =>
      rcases hInv with h0 | h1 | h2 | h3 | h4 | h5 | h6
      · simp [hJ] at h0
      · obtain ⟨hSrc, hSt, hRet, hJ', _⟩ := h1
        rw [hJ'] at hJ; cases hJ
        rcases hSt with hSt | hSt <;> simp [hSrc, hSt, hRet, migrationStep] at hAct
      · obtain ⟨hSrc, hSt, hRet, hJ', _, _⟩ := h2
        rw [hJ'] at hJ; cases hJ
        simp [hSrc, hSt, hRet, migrationStep] at hAct
      · obtain ⟨hSrc, hSt, hRet, hJ', hGates, hFin⟩ := h3
        right; right; right; right; left
        exact ⟨hSt, rfl, hRet, hJ', hGates, hFin⟩
      · obtain ⟨hSrc, hSt, hRet, hJ', _, _⟩ := h4
        rw [hJ'] at hJ; cases hJ
        simp [hSrc, hSt, hRet, migrationStep] at hAct
      · obtain ⟨hSrc, hSt, hRet, hJ', _, _⟩ := h5
        rw [hJ'] at hJ; cases hJ
        simp [hSrc, hSt, hRet, migrationStep] at hAct
      · simp [hJ] at h6
  | recordPromoted p hJ hAct =>
      rcases hInv with h0 | h1 | h2 | h3 | h4 | h5 | h6
      · simp [hJ] at h0
      · obtain ⟨hSrc, hSt, hRet, hJ', _⟩ := h1
        rw [hJ'] at hJ; cases hJ
        rcases hSt with hSt | hSt <;> simp [hSrc, hSt, hRet, migrationStep] at hAct
      · obtain ⟨hSrc, hSt, hRet, hJ', _, _⟩ := h2
        rw [hJ'] at hJ; cases hJ
        simp [hSrc, hSt, hRet, migrationStep] at hAct
      · obtain ⟨hSrc, hSt, hRet, hJ', _, _⟩ := h3
        rw [hJ'] at hJ; cases hJ
        simp [hSrc, hSt, hRet, migrationStep] at hAct
      · obtain ⟨hSrc, hSt, hRet, hJ', hGates, hFin⟩ := h4
        right; right; right; right; right; left
        exact ⟨hSrc, hSt, hRet, rfl, hGates, hFin⟩
      · obtain ⟨hSrc, hSt, hRet, hJ', _, _⟩ := h5
        rw [hJ'] at hJ; cases hJ
        simp [hSrc, hSt, hRet, migrationStep] at hAct
      · simp [hJ] at h6
  | finish p manifestMatches targetAccepted hJ hAct hMay =>
      rcases hInv with h0 | h1 | h2 | h3 | h4 | h5 | h6
      · simp [hJ] at h0
      · obtain ⟨_, _, _, hJ', _⟩ := h1
        rw [hJ'] at hJ; cases hJ
        exact absurd ((finish_requires_promoted_and_accepted _ _).mp hMay).1 (by decide)
      · obtain ⟨_, _, _, hJ', _, _⟩ := h2
        rw [hJ'] at hJ; cases hJ
        exact absurd ((finish_requires_promoted_and_accepted _ _).mp hMay).1 (by decide)
      · obtain ⟨_, _, _, hJ', _, _⟩ := h3
        rw [hJ'] at hJ; cases hJ
        exact absurd ((finish_requires_promoted_and_accepted _ _).mp hMay).1 (by decide)
      · obtain ⟨_, _, _, hJ', _, _⟩ := h4
        rw [hJ'] at hJ; cases hJ
        exact absurd ((finish_requires_promoted_and_accepted _ _).mp hMay).1 (by decide)
      · obtain ⟨hSrc, hSt, _, _, hGates, _⟩ := h5
        right; right; right; right; right; right
        exact ⟨hSrc, hSt, rfl, rfl, hGates, rfl, rfl⟩
      · simp [hJ] at h6
  | crash =>
      exact hInv

theorem reachable_satisfies_invariant {s : StagedDiskState} (h : Reachable s) :
    StagedInvariant s := by
  induction h with
  | init => exact staged_invariant_init
  | step _ hStep ih => exact staged_invariant_preserved ih hStep

/-- Master Safety Theorem 1 (Failed Verification Never Mutates `data/`):
In any reachable state, a `stageAndVerifyFail` step leaves `data/` (`source`)
equal to the untouched `originalSource`, leaves `retired = none`, and never
advances the journal to `verified` or `promoted`. -/
theorem failed_verification_never_mutates_data_or_promotes
    {s s' : StagedDiskState} (hReach : Reachable s)
    (checks : VerifyChecks) (hFail : checks.outcome ≠ .passed)
    (hJ : s.journal = some .staging)
    (hNext : s' = { s with stage := none }) :
    verificationTransition .staging checks.outcome = .abortKeepSource ∧
    s'.source = some .originalSource ∧
    s'.source = s.source ∧
    s'.retired = none ∧
    s'.journal ≠ some .verified ∧
    s'.journal ≠ some .promoted := by
  have hInv := reachable_satisfies_invariant hReach
  have hTrans : verificationTransition .staging checks.outcome = .abortKeepSource := by
    cases ho : checks.outcome <;> simp_all [verificationTransition]
  rcases hInv with h0 | h1 | h2 | h3 | h4 | h5 | h6
  · simp [hJ] at h0
  · subst hNext
    exact ⟨hTrans, h1.1, rfl, h1.2.2.1, by simp [hJ], by simp [hJ]⟩
  · simp [hJ] at h2
  · simp [hJ] at h3
  · simp [hJ] at h4
  · simp [hJ] at h5
  · simp [hJ] at h6

/-- Master Safety Theorem 2 (No Unverified Promotion):
In EVERY reachable state across all crashes and retries, `data/` NEVER holds an
unverified stage, and whenever `data/` holds `verifiedStage`, ALL seven
verification gates passed. -/
theorem promotion_requires_all_seven_verification_gates
    {s : StagedDiskState} (hReach : Reachable s) :
    s.source ≠ some .unverifiedStage ∧
    (s.source = some .verifiedStage → s.allGatesPassed = true) := by
  have hInv := reachable_satisfies_invariant hReach
  rcases hInv with h0 | h1 | h2 | h3 | h4 | h5 | h6
  · simp [h0.1]
  · simp [h1.1]
  · simp [h2.1]
  · simp [h3.1]
  · exact ⟨by simp [h4.1], fun _ => h4.2.2.2.2.1⟩
  · exact ⟨by simp [h5.1], fun _ => h5.2.2.2.2.1⟩
  · exact ⟨by simp [h6.1], fun _ => h6.2.2.2.2.1⟩

/-- Master Safety Theorem 3 (Durable Data Preservation):
At EVERY reachable point (including mid-rename crashes!), either the intact
original `data/` still exists on disk (`source` or `retired`), OR the migration
finished with a fully verified and boot-accepted target store. -/
theorem durable_data_preservation {s : StagedDiskState} (hReach : Reachable s) :
    s.source = some .originalSource ∨
    s.retired = some .originalSource ∨
    (s.source = some .verifiedStage ∧ s.allGatesPassed = true ∧
     s.bootAccepted = true ∧ s.finished = true) := by
  have hInv := reachable_satisfies_invariant hReach
  rcases hInv with h0 | h1 | h2 | h3 | h4 | h5 | h6
  · exact Or.inl h0.1
  · exact Or.inl h1.1
  · exact Or.inl h2.1
  · exact Or.inr (Or.inl h3.2.2.1)
  · exact Or.inr (Or.inl h4.2.2.1)
  · exact Or.inr (Or.inl h5.2.2.1)
  · exact Or.inr (Or.inr ⟨h6.1, h6.2.2.2.2.1, h6.2.2.2.2.2.1, h6.2.2.2.2.2.2⟩)

/-- Helper: reflexive-transitive multi-step execution from an arbitrary state. -/
inductive StepsFrom : StagedDiskState → StagedDiskState → Prop where
  | refl (s : StagedDiskState) : StepsFrom s s
  | trans {a b c : StagedDiskState} : ExecStep a b → StepsFrom b c → StepsFrom a c

def allPassingChecks : VerifyChecks :=
  { docCountParity := true
    identityDidParity := true
    acpReadProbe := true
    acpWriteProbe := true
    schemaCompatible := true
    manifestWritten := true
    provenanceHmacWritten := true }

/-- Existential Crash-Recovery Liveness:
From ANY reachable state (including every crash point: pre-start, staging with
partial stage, verified pre-retire, verified post-retire with `data/` absent,
verified post-promote, or promoted awaiting boot finish), there exists a finite
legal execution sequence reaching the clean finished state. -/
theorem crash_recovery_reaches_finished {s : StagedDiskState} (hReach : Reachable s) :
    ∃ sFinal, StepsFrom s sFinal ∧
      sFinal.source = some .verifiedStage ∧
      sFinal.stage = none ∧
      sFinal.retired = none ∧
      sFinal.journal = none ∧
      sFinal.allGatesPassed = true ∧
      sFinal.bootAccepted = true ∧
      sFinal.finished = true := by
  have hInv := reachable_satisfies_invariant hReach
  have fromPromoted : ∀ t : StagedDiskState,
      t.source = some .verifiedStage → t.stage = none →
      t.retired = some .originalSource → t.journal = some .promoted →
      t.allGatesPassed = true → t.finished = false →
      ∃ sFinal, StepsFrom t sFinal ∧
        sFinal.source = some .verifiedStage ∧ sFinal.stage = none ∧
        sFinal.retired = none ∧ sFinal.journal = none ∧
        sFinal.allGatesPassed = true ∧ sFinal.bootAccepted = true ∧
        sFinal.finished = true := by
    intro t hSrc hSt hRet hJ hGates _
    refine ⟨{ t with retired := none, journal := none, bootAccepted := true, finished := true },
      StepsFrom.trans
        (ExecStep.finish t .promoted true true hJ
          (by simp [hSrc, hSt, hRet, migrationStep]) (by decide))
        (StepsFrom.refl _),
      hSrc, hSt, rfl, rfl, hGates, rfl, rfl⟩
  have fromPostPromote : ∀ t : StagedDiskState,
      t.source = some .verifiedStage → t.stage = none →
      t.retired = some .originalSource → t.journal = some .verified →
      t.allGatesPassed = true → t.finished = false →
      ∃ sFinal, StepsFrom t sFinal ∧
        sFinal.source = some .verifiedStage ∧ sFinal.stage = none ∧
        sFinal.retired = none ∧ sFinal.journal = none ∧
        sFinal.allGatesPassed = true ∧ sFinal.bootAccepted = true ∧
        sFinal.finished = true := by
    intro t hSrc hSt hRet hJ hGates hFin
    have hStep : ExecStep t { t with journal := some .promoted } :=
      ExecStep.recordPromoted t .verified hJ (by simp [hSrc, hSt, hRet, migrationStep])
    obtain ⟨sf, hRest, hProps⟩ :=
      fromPromoted { t with journal := some .promoted } hSrc hSt hRet rfl hGates hFin
    exact ⟨sf, StepsFrom.trans hStep hRest, hProps⟩
  have fromPostRetire : ∀ t : StagedDiskState,
      t.source = none → t.stage = some .verifiedStage →
      t.retired = some .originalSource → t.journal = some .verified →
      t.allGatesPassed = true → t.finished = false →
      ∃ sFinal, StepsFrom t sFinal ∧
        sFinal.source = some .verifiedStage ∧ sFinal.stage = none ∧
        sFinal.retired = none ∧ sFinal.journal = none ∧
        sFinal.allGatesPassed = true ∧ sFinal.bootAccepted = true ∧
        sFinal.finished = true := by
    intro t hSrc hSt hRet hJ hGates hFin
    have hStep : ExecStep t { t with source := t.stage, stage := none } :=
      ExecStep.promoteStage t .verified hJ (by simp [hSrc, hSt, hRet, migrationStep])
    obtain ⟨sf, hRest, hProps⟩ :=
      fromPostPromote { t with source := t.stage, stage := none } hSt rfl hRet hJ hGates hFin
    exact ⟨sf, StepsFrom.trans hStep hRest, hProps⟩
  have fromVerified : ∀ t : StagedDiskState,
      t.source = some .originalSource → t.stage = some .verifiedStage →
      t.retired = none → t.journal = some .verified →
      t.allGatesPassed = true → t.finished = false →
      ∃ sFinal, StepsFrom t sFinal ∧
        sFinal.source = some .verifiedStage ∧ sFinal.stage = none ∧
        sFinal.retired = none ∧ sFinal.journal = none ∧
        sFinal.allGatesPassed = true ∧ sFinal.bootAccepted = true ∧
        sFinal.finished = true := by
    intro t hSrc hSt hRet hJ hGates hFin
    have hStep : ExecStep t { t with source := none, retired := t.source } :=
      ExecStep.retireSource t .verified hJ (by simp [hSrc, hSt, hRet, migrationStep])
    obtain ⟨sf, hRest, hProps⟩ :=
      fromPostRetire { t with source := none, retired := t.source } rfl hSt hSrc hJ hGates hFin
    exact ⟨sf, StepsFrom.trans hStep hRest, hProps⟩
  have fromStaging : ∀ t : StagedDiskState,
      t.source = some .originalSource →
      (t.stage = none ∨ t.stage = some .unverifiedStage) →
      t.retired = none → t.journal = some .staging → t.finished = false →
      ∃ sFinal, StepsFrom t sFinal ∧
        sFinal.source = some .verifiedStage ∧ sFinal.stage = none ∧
        sFinal.retired = none ∧ sFinal.journal = none ∧
        sFinal.allGatesPassed = true ∧ sFinal.bootAccepted = true ∧
        sFinal.finished = true := by
    intro t hSrc hSt hRet hJ hFin
    have hAct : migrationStep .staging t.source.isSome t.stage.isSome t.retired.isSome =
        .stageAndTransform := by
      rcases hSt with hSt | hSt <;> simp [hSrc, hSt, hRet, migrationStep]
    have hStep : ExecStep t { t with
        stage := some .verifiedStage
        journal := some .verified
        allGatesPassed := true } :=
      ExecStep.stageAndVerifyPass t allPassingChecks hJ hAct (by decide)
    obtain ⟨sf, hRest, hProps⟩ := fromVerified
      { t with stage := some .verifiedStage, journal := some .verified, allGatesPassed := true }
      hSrc rfl hRet rfl rfl hFin
    exact ⟨sf, StepsFrom.trans hStep hRest, hProps⟩
  rcases hInv with h0 | h1 | h2 | h3 | h4 | h5 | h6
  · obtain ⟨hSrc, hSt, hRet, hJ, hFin⟩ := h0
    have hStep : ExecStep s { s with journal := some .staging } :=
      ExecStep.begin s hSrc hSt hRet hJ hFin
    obtain ⟨sf, hRest, hProps⟩ :=
      fromStaging { s with journal := some .staging } hSrc (Or.inl hSt) hRet rfl hFin
    exact ⟨sf, StepsFrom.trans hStep hRest, hProps⟩
  · exact fromStaging s h1.1 h1.2.1 h1.2.2.1 h1.2.2.2.1 h1.2.2.2.2
  · exact fromVerified s h2.1 h2.2.1 h2.2.2.1 h2.2.2.2.1 h2.2.2.2.2.1 h2.2.2.2.2.2
  · exact fromPostRetire s h3.1 h3.2.1 h3.2.2.1 h3.2.2.2.1 h3.2.2.2.2.1 h3.2.2.2.2.2
  · exact fromPostPromote s h4.1 h4.2.1 h4.2.2.1 h4.2.2.2.1 h4.2.2.2.2.1 h4.2.2.2.2.2
  · exact fromPromoted s h5.1 h5.2.1 h5.2.2.1 h5.2.2.2.1 h5.2.2.2.2.1 h5.2.2.2.2.2
  · exact ⟨s, StepsFrom.refl s, h6.1, h6.2.1, h6.2.2.1, h6.2.2.2.1,
      h6.2.2.2.2.1, h6.2.2.2.2.2.1, h6.2.2.2.2.2.2⟩

end StoreMigration
