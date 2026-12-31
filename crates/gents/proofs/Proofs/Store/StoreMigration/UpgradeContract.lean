import Lean
import Proofs.Store.StoreMigration
import Proofs.Store.StoreMigration.ManifestContract
import Proofs.Store.StoreMigration.Deployment

/-!
Generalizable 1.0 `N → M` store upgrade registry and startup/CLI admission.

Models two cleanly separated decisions owned by `gents_store::local::store_migration`
and consumed by `gents-host` and `gents-cli`:
1. **Upgrade path resolution (`resolveUpgradePlan` / `rc9UpgradePlan`)**:
   Composes contiguous release edges `N → N+1 → ... → M` into ONE atomic staged
   migration plan (`UpgradePlan`) with joined execution strategy
   (`copyAndPatch ⊔ rebuildAndReplay`), required DID signer, and
   `PolicyTransitionPlan`. Supports real migrations from:
   - lineage 3 (`studio-1`, `contract_version: 1`, `document_acp: "local"`)
   - lineage 4 (local Mac, `contract_version: 1`, `document_acp: "local"`)
   - lineage 5 (`contract_version: 2`)
   - lineage 6 (`contract_version: 2` or `3`)
   → lineage 7 (`contract_version: 3`, RC9), and
   generalizes directly to any post-1.0 `N → M` catalog.
2. **Startup & CLI admission (`startupAdmission`)**:
   Decides how `gents` (automatic on start) and `gents migrate` (explicit
   operator invocation) handle `Local`, `Solo Vera`, `Shared Vera`, and
   corrupt/future homes, including crash recovery when `data.migration.json`
   is present (even if a crash occurred between `RetireSource` and
   `PromoteStage` when `data/` is temporarily absent).
   - `Local` homes run crash-safe staged migration automatically on start AND
     via explicit `gents migrate`.
   - `Solo Vera` homes fail closed before staging with `refuseSoloVeraUnsupported`
     until User-signed Vera consensus replay is implemented, while healthy
     current Solo Vera homes open directly.
   - `Shared Vera` homes (`Active`, `Backup`, `ExternalHost`, `ExternalFollower`)
     ALWAYS fail closed here and delegate exact re-pair / external-cluster
     diagnostics to `Deployment.admitDeploymentMigration`.
-/

namespace StoreMigration

/-- Startup-admission projection of `Deployment.DeploymentMode`, adding
`unknownOrCorrupt` for missing/unreadable `.gents-embedded-vera-deployment`
records or manifest/deployment disagreement. -/
inductive HomeDeployment where
  /-- Single-device home with `document_acp = "local"`. Eligible for safe
  automatic staged migration on `gents` start and explicit `gents migrate`. -/
  | local
  /-- Single-device home with `document_acp = "vera"` and `VeraConnection::Solo`.
  Healthy current stores open directly; older stores fail closed until
  User-signed Vera consensus replay is implemented. -/
  | soloVera
  /-- A home whose Vera deployment other nodes use too: a multi-device shared
  home (`VeraConnection::Shared`), or a client of the embedded home another
  node hosts (`VeraConnection::Client`). Unilateral single-node store
  migration is forbidden and fails closed. -/
  | sharedVera
  /-- Missing Vera deployment record, unreadable deployment record, or mismatch
  between manifest `document_acp` and deployment record. Fails closed. -/
  | unknownOrCorrupt
  deriving BEq, DecidableEq, Repr, Lean.ToJson

/-- Canonical projection from `Option Deployment.DeploymentMode` (where `none`
means missing/unreadable/mismatched deployment metadata) to `HomeDeployment`. -/
def HomeDeployment.ofDeploymentMode : Option Deployment.DeploymentMode → HomeDeployment
  | none => .unknownOrCorrupt
  | some .local => .local
  | some .soloVera => .soloVera
  | some .sharedVeraActive
  | some .sharedVeraBackup
  | some .sharedVeraExternalHost
  | some .sharedVeraExternalFollower
  | some .veraHomeClient => .sharedVera

/-- Whether the caller is ordinary startup (`gents` / `gents-host` service
boot) or an explicit operator migration invocation (`gents migrate`). -/
inductive InvocationMode where
  | automaticOnStart
  | explicitMigrate
  deriving BEq, DecidableEq, Repr, Lean.ToJson

/-- Execution strategy for a staged `N → M` migration, ordered as a
join-semilattice: `copyAndPatch < rebuildAndReplay < forbidden`. -/
inductive UpgradeStrategy where
  /-- Copy the closed Regolith tree into `data.migration-stage/`, apply
  additive nullable patches as Node, verify, seal manifest + provenance HMAC. -/
  | copyAndPatch
  /-- Initialize a fresh staged Regolith store under target policy/schema,
  export documents and ACP relationships from read-only source as User,
  transform & recreate in stage, verify all gates, seal manifest + provenance
  HMAC. -/
  | rebuildAndReplay
  /-- Unmigratable transition (e.g. `identityDerivationChange`). -/
  | forbidden
  deriving BEq, DecidableEq, Repr, Lean.ToJson

/-- Join of two upgrade strategies across a multi-hop `N → K → M` path.
Any `forbidden` edge poisons the whole path; any `rebuildAndReplay` edge
dominates `copyAndPatch` so the composed migration runs as ONE atomic staged
rebuild rather than multiple intermediate promotions. -/
def composeStrategy (a b : UpgradeStrategy) : UpgradeStrategy :=
  match a, b with
  | .forbidden, _ => .forbidden
  | _, .forbidden => .forbidden
  | .rebuildAndReplay, _ => .rebuildAndReplay
  | _, .rebuildAndReplay => .rebuildAndReplay
  | .copyAndPatch, .copyAndPatch => .copyAndPatch

/-- Required DID signer uniquely determined by the composed strategy. -/
def requiredSignerOfStrategy : UpgradeStrategy → MigrationSigner
  | .copyAndPatch => .node
  | .rebuildAndReplay => .user
  | .forbidden => .none

/-- Whether the available signing authority satisfies a staged migration's
required DID signer. A `none` signer corresponds to a forbidden change and is
never satisfied for staged execution. -/
def signerSatisfied (required : MigrationSigner) (userKeyAvailable : Bool) : Bool :=
  match required with
  | .none => false
  | .node => true
  | .user => userKeyAvailable

/-- One registered release-to-release migration edge in a 1.0+ upgrade catalog. -/
structure UpgradeEdge where
  fromLineage : Nat
  toLineage : Nat
  fromContract : Nat
  toContract : Nat
  changeKind : ChangeKind
  policyIdChanged : Bool
  resourceChanged : Bool
  samePolicyIdRulesChanged : Bool
  rewritesInlineBlobsToRefs : Bool
  movesExternalImportCursor : Bool
  dropsRetiredCollections : Bool
  deriving BEq, DecidableEq, Repr, Lean.ToJson

/-- Execution strategy required by a single edge, consistent with `changeRule`. -/
def UpgradeEdge.strategy (e : UpgradeEdge) : UpgradeStrategy :=
  match (changeRule e.changeKind).handling with
  | .forbidden => .forbidden
  | .inPlaceOnBoot => .forbidden
  | .stagedMigration =>
      if e.policyIdChanged || e.resourceChanged || e.samePolicyIdRulesChanged ||
         e.rewritesInlineBlobsToRefs || e.movesExternalImportCursor ||
         e.dropsRetiredCollections ||
         (changeRule e.changeKind).signer == .user then
        .rebuildAndReplay
      else
        .copyAndPatch

/-- An edge is well-formed iff it strictly ascends in lineage, stays in valid
non-decreasing contract versions (`≥ 1`), and represents a staged migration. -/
def UpgradeEdge.isValid (e : UpgradeEdge) : Bool :=
  decide (e.fromLineage < e.toLineage) &&
  decide (0 < e.fromContract) &&
  decide (e.fromContract ≤ e.toContract) &&
  (e.strategy != .forbidden)

/-- Concrete composed upgrade plan for a single atomic staged `from → to`
execution. -/
structure UpgradePlan where
  fromLineage : Nat
  toLineage : Nat
  fromContract : Nat
  toContract : Nat
  strategy : UpgradeStrategy
  signer : MigrationSigner
  policyPlan : PolicyTransitionPlan
  rewritesInlineBlobsToRefs : Bool
  movesExternalImportCursor : Bool
  dropsRetiredCollections : Bool
  stepCount : Nat
  deriving BEq, DecidableEq, Repr, Lean.ToJson

private def composeEdgesGo
    (firstLineage firstContract : Nat) (provider : AcpProvider)
    (prevLineage prevContract : Nat)
    (strat : UpgradeStrategy)
    (polId resCh rulesCh blobs cursors drops : Bool)
    (count : Nat)
    (remaining : List UpgradeEdge) : Option UpgradePlan :=
  match remaining with
  | [] =>
      match strat with
      | .forbidden => none
      | _ =>
        some
          { fromLineage := firstLineage
            toLineage := prevLineage
            fromContract := firstContract
            toContract := prevContract
            strategy := strat
            signer := requiredSignerOfStrategy strat
            policyPlan := policyTransition polId resCh rulesCh provider
            rewritesInlineBlobsToRefs := blobs
            movesExternalImportCursor := cursors
            dropsRetiredCollections := drops
            stepCount := count }
  | e :: es =>
      if e.isValid && e.fromLineage == prevLineage && e.fromContract == prevContract then
        composeEdgesGo firstLineage firstContract provider
          e.toLineage e.toContract
          (composeStrategy strat e.strategy)
          (polId || e.policyIdChanged)
          (resCh || e.resourceChanged)
          (rulesCh || e.samePolicyIdRulesChanged)
          (blobs || e.rewritesInlineBlobsToRefs)
          (cursors || e.movesExternalImportCursor)
          (drops || e.dropsRetiredCollections)
          (count + 1)
          es
      else
        none

/-- Compose a non-empty contiguous chain of valid `UpgradeEdge`s into a single
atomic `UpgradePlan`. Returns `none` if the chain is empty, non-contiguous,
contains an invalid/forbidden edge, or fails to strictly ascend. -/
def composeEdges (edges : List UpgradeEdge) (provider : AcpProvider) : Option UpgradePlan :=
  match edges with
  | [] => none
  | first :: rest =>
      if first.isValid then
        composeEdgesGo first.fromLineage first.fromContract provider
          first.toLineage first.toContract first.strategy
          first.policyIdChanged first.resourceChanged first.samePolicyIdRulesChanged
          first.rewritesInlineBlobsToRefs first.movesExternalImportCursor
          first.dropsRetiredCollections 1 rest
      else
        none

/-- Bounded deterministic path search over an upgrade catalog. Strictly
ascending lineage bounds the depth by `toLineage - fromLineage`. -/
def findUpgradeChain
    (catalog : List UpgradeEdge)
    (fromLineage fromContract toLineage toContract : Nat) : Option (List UpgradeEdge) :=
  if toLineage ≤ fromLineage then none
  else
    let rec search (fuel curLineage curContract : Nat) : Option (List UpgradeEdge) :=
      match fuel with
      | 0 => none
      | fuel' + 1 =>
          let candidates := catalog.filter fun e =>
            e.isValid && e.fromLineage == curLineage && e.fromContract == curContract &&
            decide (e.toLineage ≤ toLineage) && decide (e.toContract ≤ toContract)
          candidates.findSome? fun e =>
            if e.toLineage == toLineage && e.toContract == toContract then
              some [e]
            else
              match search fuel' e.toLineage e.toContract with
              | some tail => some (e :: tail)
              | none => none
    search (toLineage - fromLineage) fromLineage fromContract

/-- Resolve a general `N → M` upgrade plan from a release catalog. -/
def resolveUpgradePlan
    (catalog : List UpgradeEdge)
    (fromLineage fromContract toLineage toContract : Nat)
    (provider : AcpProvider) : Option UpgradePlan :=
  match findUpgradeChain catalog fromLineage fromContract toLineage toContract with
  | none => none
  | some chain => composeEdges chain provider

/-- Concrete RC9 / 1.0 release upgrade catalog supporting real homes from
lineages 3, 4, 5, and 6 (both contract v2 and v3) → lineage 7 (`contract_version = 3`).
Post-1.0 releases append new edges `7 → 8`, `8 → 9`, etc. without altering the
engine or state machine. -/
def rc9UpgradeCatalog : List UpgradeEdge :=
  [ -- Lineage 3 (`studio-1`, contract v1) → Lineage 4 (contract v1):
    -- inline request/message attachment bytes rewritten to content references.
    { fromLineage := 3
      toLineage := 4
      fromContract := 1
      toContract := 1
      changeKind := .breakingSchemaChange
      policyIdChanged := false
      resourceChanged := false
      samePolicyIdRulesChanged := false
      rewritesInlineBlobsToRefs := true
      movesExternalImportCursor := false
      dropsRetiredCollections := false }
  , -- Lineage 4 (local Mac, contract v1) → Lineage 5 (contract v2):
    -- shared-home enrollment & policy update.
    { fromLineage := 4
      toLineage := 5
      fromContract := 1
      toContract := 2
      changeKind := .policyIdOrRuleChange
      policyIdChanged := true
      resourceChanged := false
      samePolicyIdRulesChanged := false
      rewritesInlineBlobsToRefs := false
      movesExternalImportCursor := false
      dropsRetiredCollections := false }
  , -- Lineage 5 (contract v2) → Lineage 6 (contract v2):
    -- ACP/index hardening & `ExternalImportCursor` resource transition (`sessions → agent_children`).
    { fromLineage := 5
      toLineage := 6
      fromContract := 2
      toContract := 2
      changeKind := .documentOwnershipOrResourceChange
      policyIdChanged := false
      resourceChanged := true
      samePolicyIdRulesChanged := true
      rewritesInlineBlobsToRefs := false
      movesExternalImportCursor := true
      dropsRetiredCollections := false }
  , -- Lineage 6 (contract v2) → Lineage 7 (contract v3):
    -- `MailboxItem` retirement, v3 manifest contract, and session access governance.
    { fromLineage := 6
      toLineage := 7
      fromContract := 2
      toContract := 3
      changeKind := .policyIdOrRuleChange
      policyIdChanged := true
      resourceChanged := false
      samePolicyIdRulesChanged := false
      rewritesInlineBlobsToRefs := false
      movesExternalImportCursor := false
      dropsRetiredCollections := true }
  , -- Lineage 6 (contract v3) → Lineage 7 (contract v3):
    -- Post-Mailbox-removal lineage 6 branch converging into lineage 7.
    { fromLineage := 6
      toLineage := 7
      fromContract := 3
      toContract := 3
      changeKind := .policyIdOrRuleChange
      policyIdChanged := false
      resourceChanged := false
      samePolicyIdRulesChanged := true
      rewritesInlineBlobsToRefs := false
      movesExternalImportCursor := false
      dropsRetiredCollections := true }
  ]

/-- RC9 / 1.0 upgrade plan resolver specialized to `rc9UpgradeCatalog`. -/
def rc9UpgradePlan
    (fromLineage fromContract toLineage toContract : Nat)
    (provider : AcpProvider) : Option UpgradePlan :=
  resolveUpgradePlan rc9UpgradeCatalog fromLineage fromContract toLineage toContract provider

/-- Result of read-only store inspection before deciding startup admission.
Extends `OpenDisposition` with `absent` to represent a `data/` directory that
was moved to `data.migration-source/` before a crash between `RetireSource` and
`PromoteStage`. -/
inductive StoreStatus where
  | open
  | migrate
  | refuseOlder
  | refuseOlderContract
  | refuseNewer
  | refuseCorrupt
  | absent
  deriving BEq, DecidableEq, Repr, Lean.ToJson

def StoreStatus.ofOpenDisposition : OpenDisposition → StoreStatus
  | .open => .open
  | .migrate => .migrate
  | .refuseOlder => .refuseOlder
  | .refuseOlderContract => .refuseOlderContract
  | .refuseNewer => .refuseNewer
  | .refuseCorrupt => .refuseCorrupt

/-- State of `data.migration.json` observed before opening DefraDB. -/
inductive JournalState where
  | absent
  | staging
  | verified
  | promoted
  | stalePromotedPriorHop
  | corrupt
  deriving BEq, DecidableEq, Repr, Lean.ToJson

/-- Classify a `promoted` migration journal relative to the live store's
manifest lineage and the binary's target lineage:
- `matchesTarget`: `journal.to_lineage == target_lineage`
- `manifestMatchesPromotedJournal`: `source_manifest.lineage == journal.to_lineage ∧ source_manifest.lineage < target_lineage ∧ source_manifest.migrated_from.isNoneOr (· == journal.from_lineage)`
- `priorTargetVerified`: prior-hop target store has `MANIFEST` and verified provenance HMAC for `journal.to_lineage`
- `validHop`: `journal.from_lineage < journal.to_lineage`
- `stageExists`: `data.migration-stage/` unexpectedly exists alongside a promoted journal

A completed prior-hop promoted journal matching an older live source lineage is
safely reclaimable under the store lock before starting the next hop only when
the live manifest matches the promoted journal (without contradicting
`migrated_from`) and the prior target is verified; any mismatched lineage,
contradicting `migrated_from`, unverified prior target, non-ascending hop, or
stray staging directory fails closed as `.corrupt`. -/
def classifyPromotedJournal
    (matchesTarget manifestMatchesPromotedJournal priorTargetVerified validHop stageExists : Bool) :
    JournalState :=
  if !validHop || stageExists then
    .corrupt
  else if matchesTarget then
    .promoted
  else if manifestMatchesPromotedJournal && priorTargetVerified then
    .stalePromotedPriorHop
  else
    .corrupt

/-- What `gents` (automatic startup) or `gents migrate` (explicit CLI) does
after read-only pre-lock inspection of the store, migration journal, and
deployment metadata. -/
inductive StartupDecision where
  /-- Current store with no migration journal: open normally. -/
  | openDirectly
  /-- Promoted store at current lineage with `promoted` journal: open, run
  verified boot preflight, and reclaim `data.migration-source/` + journal via
  `finish_staged_migration`. -/
  | openAndFinishMigration
  /-- Interrupted `staging` or `verified` migration: acquire the exclusive
  store lock and resume `run_staged_migration` deterministically. -/
  | resumeStagedMigration
  /-- Eligible older `Local` home on ordinary start: acquire the exclusive
  store lock and execute the crash-safe staged migration automatically. -/
  | runAutomaticStagedMigration
  /-- Eligible older `Local` home under `gents migrate`: acquire the exclusive
  store lock and execute the crash-safe staged migration. -/
  | runExplicitStagedMigration
  /-- Older or mid-migration `Solo Vera` home: fail closed before touching
  disk until User-signed Vera consensus replay is implemented. -/
  | refuseSoloVeraUnsupported
  /-- Migration or `staging` resume requires the home's User signing authority
  which is not currently available; refuse without downgrading authority. -/
  | refuseMissingUserSigner
  /-- `Shared Vera` multi-device home requires migration or carries a migration
  journal: fail closed without touching the store. -/
  | refuseSharedVeraUnsupported
  /-- Newer store lineage or future manifest contract: fail closed,
  byte-untouched, never offered for deletion. -/
  | refuseNewer
  /-- Older store with no registered migration path: fail closed,
  byte-untouched. -/
  | refuseOlderUnsupported
  /-- Corrupt manifest, corrupt journal, corrupt deployment record, missing
  `data/` without a journal, or inconsistent `promoted` journal: fail closed,
  byte-untouched. -/
  | refuseCorrupt
  deriving BEq, DecidableEq, Repr, Lean.ToJson

/-- Pure startup / CLI admission owner (`gents-store`, called by `gents-host`
and `gents-cli`).

Key invariants:
- `refuseNewer` always wins first (future stores are never mutated or deleted).
- `Shared Vera` NEVER starts or resumes a staged migration.
- `Solo Vera` NEVER starts or resumes a staged migration until User-signed
  Vera consensus replay is implemented; healthy current Solo Vera homes open
  directly.
- `verified` mid-promotion crash recovery (including when `status = .absent`
  between `RetireSource` and `PromoteStage`) does NOT require `signerReady`,
  because the staged store is already verified and sealed. -/
def startupAdmission
    (status : StoreStatus)
    (journal : JournalState)
    (deployment : HomeDeployment)
    (invocation : InvocationMode)
    (signerReady : Bool) : StartupDecision :=
  match status with
  | .refuseNewer => .refuseNewer
  | .refuseCorrupt => .refuseCorrupt
  | _ =>
      match journal with
      | .corrupt => .refuseCorrupt
      | .promoted =>
          match deployment, status with
          | .unknownOrCorrupt, _ => .refuseCorrupt
          | .sharedVera, _ => .refuseSharedVeraUnsupported
          | .soloVera, _ => .refuseSoloVeraUnsupported
          | .local, .open => .openAndFinishMigration
          | _, _ => .refuseCorrupt
      | .stalePromotedPriorHop =>
          match deployment, status with
          | .unknownOrCorrupt, _ => .refuseCorrupt
          | .sharedVera, _ => .refuseSharedVeraUnsupported
          | .soloVera, _ => .refuseSoloVeraUnsupported
          | _, .refuseOlder => .refuseOlderUnsupported
          | _, .refuseOlderContract => .refuseOlderUnsupported
          | .local, .migrate =>
              if !signerReady then .refuseMissingUserSigner
              else match invocation with
                | .automaticOnStart => .runAutomaticStagedMigration
                | .explicitMigrate => .runExplicitStagedMigration
          | _, _ => .refuseCorrupt
      | .verified =>
          match deployment with
          | .unknownOrCorrupt => .refuseCorrupt
          | .sharedVera => .refuseSharedVeraUnsupported
          | .soloVera => .refuseSoloVeraUnsupported
          | .local => .resumeStagedMigration
      | .staging =>
          match deployment with
          | .unknownOrCorrupt => .refuseCorrupt
          | .sharedVera => .refuseSharedVeraUnsupported
          | .soloVera => .refuseSoloVeraUnsupported
          | .local =>
              if signerReady then .resumeStagedMigration else .refuseMissingUserSigner
      | .absent =>
          match deployment, status with
          | .unknownOrCorrupt, _ => .refuseCorrupt
          | _, .open => .openDirectly
          | _, .absent => .refuseCorrupt
          | _, .refuseOlder => .refuseOlderUnsupported
          | _, .refuseOlderContract => .refuseOlderUnsupported
          | _, .refuseNewer => .refuseNewer
          | _, .refuseCorrupt => .refuseCorrupt
          | .sharedVera, .migrate => .refuseSharedVeraUnsupported
          | .soloVera, .migrate => .refuseSoloVeraUnsupported
          | .local, .migrate =>
              if !signerReady then .refuseMissingUserSigner
              else match invocation with
                | .automaticOnStart => .runAutomaticStagedMigration
                | .explicitMigrate => .runExplicitStagedMigration

-- Algebraic laws of strategy composition

theorem composeStrategy_comm (a b : UpgradeStrategy) :
    composeStrategy a b = composeStrategy b a := by
  cases a <;> cases b <;> rfl

theorem composeStrategy_assoc (a b c : UpgradeStrategy) :
    composeStrategy (composeStrategy a b) c = composeStrategy a (composeStrategy b c) := by
  cases a <;> cases b <;> cases c <;> rfl

theorem composeStrategy_idem (a : UpgradeStrategy) :
    composeStrategy a a = a := by
  cases a <;> rfl

theorem forbidden_absorbs_strategy (a : UpgradeStrategy) :
    composeStrategy .forbidden a = .forbidden ∧ composeStrategy a .forbidden = .forbidden := by
  cases a <;> decide

theorem rebuild_dominates_copy :
    composeStrategy .copyAndPatch .rebuildAndReplay = .rebuildAndReplay ∧
    composeStrategy .rebuildAndReplay .copyAndPatch = .rebuildAndReplay := by
  decide

-- General `N → M` path soundness proofs

private theorem edge_isValid_bounds (e : UpgradeEdge) (h : e.isValid = true) :
    e.fromLineage < e.toLineage ∧ 0 < e.fromContract ∧ e.fromContract ≤ e.toContract := by
  unfold UpgradeEdge.isValid at h
  simp only [Bool.and_eq_true, decide_eq_true_eq] at h
  exact ⟨h.1.1.1, h.1.1.2, h.1.2⟩

private theorem composeEdgesGo_sound
    (firstLineage firstContract : Nat) (provider : AcpProvider)
    (prevLineage prevContract : Nat)
    (strat : UpgradeStrategy)
    (polId resCh rulesCh blobs cursors drops : Bool)
    (count : Nat)
    (remaining : List UpgradeEdge)
    (plan : UpgradePlan)
    (hFirst : firstLineage < prevLineage)
    (hContract : firstContract ≤ prevContract)
    (hCount : 0 < count)
    (hGo : composeEdgesGo firstLineage firstContract provider prevLineage prevContract strat
      polId resCh rulesCh blobs cursors drops count remaining = some plan) :
    plan.fromLineage < plan.toLineage ∧
    plan.fromContract ≤ plan.toContract ∧
    plan.strategy ≠ .forbidden ∧
    plan.signer ≠ .none ∧
    0 < plan.stepCount := by
  induction remaining generalizing prevLineage prevContract strat polId resCh rulesCh blobs cursors drops count with
  | nil =>
      dsimp only [composeEdgesGo] at hGo
      cases strat with
      | forbidden => cases hGo
      | copyAndPatch =>
          cases hGo
          exact ⟨hFirst, hContract, by simp, by simp [requiredSignerOfStrategy], hCount⟩
      | rebuildAndReplay =>
          cases hGo
          exact ⟨hFirst, hContract, by simp, by simp [requiredSignerOfStrategy], hCount⟩
  | cons e es ih =>
      unfold composeEdgesGo at hGo
      split at hGo
      · rename_i hOk
        simp only [Bool.and_eq_true, beq_iff_eq] at hOk
        obtain ⟨⟨hValid, hEqLin⟩, hEqCon⟩ := hOk
        have hEdge := edge_isValid_bounds e hValid
        exact ih e.toLineage e.toContract (composeStrategy strat e.strategy)
          (polId || e.policyIdChanged) (resCh || e.resourceChanged)
          (rulesCh || e.samePolicyIdRulesChanged) (blobs || e.rewritesInlineBlobsToRefs)
          (cursors || e.movesExternalImportCursor)
          (drops || e.dropsRetiredCollections) (count + 1)
          (by omega) (by omega) (by omega) hGo
      · cases hGo

theorem composeEdges_strictly_ascending
    (edges : List UpgradeEdge) (provider : AcpProvider) (plan : UpgradePlan)
    (h : composeEdges edges provider = some plan) :
    plan.fromLineage < plan.toLineage ∧
    plan.fromContract ≤ plan.toContract ∧
    plan.strategy ≠ .forbidden ∧
    plan.signer ≠ .none ∧
    0 < plan.stepCount := by
  cases edges with
  | nil => simp [composeEdges] at h
  | cons first rest =>
      dsimp only [composeEdges] at h
      split at h
      · rename_i hValid
        have hEdge := edge_isValid_bounds first hValid
        exact composeEdgesGo_sound first.fromLineage first.fromContract provider
          first.toLineage first.toContract first.strategy
          first.policyIdChanged first.resourceChanged first.samePolicyIdRulesChanged
          first.rewritesInlineBlobsToRefs first.movesExternalImportCursor
          first.dropsRetiredCollections 1 rest plan
          hEdge.1 hEdge.2.2 (by omega) h
      · cases h

theorem downgrade_or_same_lineage_never_resolves
    (catalog : List UpgradeEdge)
    (fromLineage fromContract toLineage toContract : Nat)
    (provider : AcpProvider)
    (h : toLineage ≤ fromLineage) :
    resolveUpgradePlan catalog fromLineage fromContract toLineage toContract provider = none := by
  simp [resolveUpgradePlan, findUpgradeChain, h]

theorem resolveUpgradePlan_strictly_ascending
    (catalog : List UpgradeEdge)
    (fromLineage fromContract toLineage toContract : Nat)
    (provider : AcpProvider) (plan : UpgradePlan)
    (h : resolveUpgradePlan catalog fromLineage fromContract toLineage toContract provider = some plan) :
    plan.fromLineage < plan.toLineage ∧
    plan.fromContract ≤ plan.toContract ∧
    plan.strategy ≠ .forbidden ∧
    plan.signer ≠ .none ∧
    0 < plan.stepCount := by
  unfold resolveUpgradePlan at h
  cases hc : findUpgradeChain catalog fromLineage fromContract toLineage toContract with
  | none => simp [hc] at h
  | some chain =>
      simp [hc] at h
      exact composeEdges_strictly_ascending chain provider plan h

-- Concrete RC9 / 1.0 upgrade coverage proofs (lineages 3, 4, 5, 6 → 7)

theorem rc9_lineage_3_reaches_7 (provider : AcpProvider) :
    ∃ plan, rc9UpgradePlan 3 1 7 3 provider = some plan ∧
      plan.fromLineage = 3 ∧ plan.toLineage = 7 ∧
      plan.fromContract = 1 ∧ plan.toContract = 3 ∧
      plan.strategy = .rebuildAndReplay ∧
      plan.signer = .user ∧
      plan.policyPlan.rebuildStagedStore = true ∧
      plan.rewritesInlineBlobsToRefs = true ∧
      plan.movesExternalImportCursor = true ∧
      plan.dropsRetiredCollections = true := by
  cases provider <;> exact ⟨_, rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl⟩

theorem rc9_lineage_4_reaches_7 (provider : AcpProvider) :
    ∃ plan, rc9UpgradePlan 4 1 7 3 provider = some plan ∧
      plan.fromLineage = 4 ∧ plan.toLineage = 7 ∧
      plan.fromContract = 1 ∧ plan.toContract = 3 ∧
      plan.strategy = .rebuildAndReplay ∧
      plan.signer = .user ∧
      plan.policyPlan.rebuildStagedStore = true ∧
      plan.rewritesInlineBlobsToRefs = false ∧
      plan.movesExternalImportCursor = true ∧
      plan.dropsRetiredCollections = true := by
  cases provider <;> exact ⟨_, rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl⟩

theorem rc9_lineage_5_reaches_7 (provider : AcpProvider) :
    ∃ plan, rc9UpgradePlan 5 2 7 3 provider = some plan ∧
      plan.fromLineage = 5 ∧ plan.toLineage = 7 ∧
      plan.fromContract = 2 ∧ plan.toContract = 3 ∧
      plan.strategy = .rebuildAndReplay ∧
      plan.signer = .user ∧
      plan.policyPlan.rebuildStagedStore = true ∧
      plan.movesExternalImportCursor = true ∧
      plan.dropsRetiredCollections = true := by
  cases provider <;> exact ⟨_, rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl⟩

theorem rc9_lineage_6_v2_and_v3_reach_7 (provider : AcpProvider) :
    (∃ plan, rc9UpgradePlan 6 2 7 3 provider = some plan ∧
      plan.strategy = .rebuildAndReplay ∧ plan.signer = .user ∧
      plan.movesExternalImportCursor = false ∧
      plan.dropsRetiredCollections = true) ∧
    (∃ plan, rc9UpgradePlan 6 3 7 3 provider = some plan ∧
      plan.strategy = .rebuildAndReplay ∧ plan.signer = .user ∧
      plan.movesExternalImportCursor = false ∧
      plan.dropsRetiredCollections = true) := by
  cases provider <;> exact ⟨⟨_, rfl, rfl, rfl, rfl, rfl⟩, ⟨_, rfl, rfl, rfl, rfl, rfl⟩⟩

theorem rc9_refuses_pre_lineage_3 (fromLineage fromContract : Nat) (provider : AcpProvider)
    (h : fromLineage < 3) :
    rc9UpgradePlan fromLineage fromContract 7 3 provider = none := by
  match fromLineage, h with
  | 0, _ =>
      unfold rc9UpgradePlan resolveUpgradePlan findUpgradeChain
      simp [rc9UpgradeCatalog, findUpgradeChain.search]
  | 1, _ =>
      unfold rc9UpgradePlan resolveUpgradePlan findUpgradeChain
      simp [rc9UpgradeCatalog, findUpgradeChain.search]
  | 2, _ =>
      unfold rc9UpgradePlan resolveUpgradePlan findUpgradeChain
      simp [rc9UpgradeCatalog, findUpgradeChain.search]

-- Startup & CLI admission safety theorems

def StartupDecision.mutatesStore : StartupDecision → Bool
  | .runAutomaticStagedMigration => true
  | .runExplicitStagedMigration => true
  | .resumeStagedMigration => true
  | _ => false

theorem shared_vera_never_migrates_or_resumes
    (status : StoreStatus) (journal : JournalState)
    (invocation : InvocationMode) (signerReady : Bool) :
    (startupAdmission status journal .sharedVera invocation signerReady).mutatesStore = false := by
  cases status <;> cases journal <;> cases invocation <;> cases signerReady <;> decide

theorem solo_vera_never_migrates_or_resumes
    (status : StoreStatus) (journal : JournalState)
    (invocation : InvocationMode) (signerReady : Bool) :
    (startupAdmission status journal .soloVera invocation signerReady).mutatesStore =
      false := by
  cases status <;> cases journal <;> cases invocation <;> cases signerReady <;> decide

theorem newer_store_always_refused_as_newer
    (journal : JournalState) (deployment : HomeDeployment)
    (invocation : InvocationMode) (signerReady : Bool) :
    startupAdmission .refuseNewer journal deployment invocation signerReady = .refuseNewer := by
  cases journal <;> cases deployment <;> cases invocation <;> cases signerReady <;> rfl

theorem corrupt_store_never_opens_or_mutates
    (journal : JournalState) (deployment : HomeDeployment)
    (invocation : InvocationMode) (signerReady : Bool) :
    startupAdmission .refuseCorrupt journal deployment invocation signerReady = .refuseCorrupt := by
  cases journal <;> cases deployment <;> cases invocation <;> cases signerReady <;> rfl

theorem corrupt_deployment_never_opens_or_mutates
    (status : StoreStatus) (journal : JournalState)
    (invocation : InvocationMode) (signerReady : Bool) :
    let d := startupAdmission status journal .unknownOrCorrupt invocation signerReady
    d = .refuseNewer ∨ d = .refuseCorrupt := by
  cases status <;> cases journal <;> cases invocation <;> cases signerReady <;> decide

theorem corrupt_journal_never_opens_or_mutates
    (status : StoreStatus) (deployment : HomeDeployment)
    (invocation : InvocationMode) (signerReady : Bool) :
    let d := startupAdmission status .corrupt deployment invocation signerReady
    d = .refuseNewer ∨ d = .refuseCorrupt := by
  cases status <;> cases deployment <;> cases invocation <;> cases signerReady <;> decide

theorem new_migration_never_starts_without_signer
    (status : StoreStatus) (journal : JournalState)
    (deployment : HomeDeployment) (invocation : InvocationMode) :
    let d := startupAdmission status journal deployment invocation false
    d ≠ .runAutomaticStagedMigration ∧ d ≠ .runExplicitStagedMigration := by
  cases status <;> cases journal <;> cases deployment <;> cases invocation <;> decide

theorem staging_resume_requires_signer
    (status : StoreStatus) (deployment : HomeDeployment) (invocation : InvocationMode) :
    startupAdmission status .staging deployment invocation false ≠ .resumeStagedMigration := by
  cases status <;> cases deployment <;> cases invocation <;> decide

theorem verified_local_mid_promotion_crash_resumes_without_user_signer
    (status : StoreStatus) (invocation : InvocationMode)
    (notNewer : status ≠ .refuseNewer) (notCorrupt : status ≠ .refuseCorrupt) :
    startupAdmission status .verified .local invocation false = .resumeStagedMigration := by
  cases status <;> cases invocation <;> simp_all [startupAdmission]

theorem promoted_local_home_opens_and_finishes_on_next_start
    (invocation : InvocationMode) (signerReady : Bool) :
    startupAdmission .open .promoted .local invocation signerReady =
      .openAndFinishMigration := by
  cases invocation <;> cases signerReady <;> rfl

theorem prior_hop_promoted_journal_reclaimable_iff
    (matchesTarget manifestMatchesPromotedJournal priorTargetVerified validHop stageExists : Bool) :
    classifyPromotedJournal matchesTarget manifestMatchesPromotedJournal priorTargetVerified
        validHop stageExists =
      .stalePromotedPriorHop ↔
      matchesTarget = false ∧ manifestMatchesPromotedJournal = true ∧
        priorTargetVerified = true ∧ validHop = true ∧ stageExists = false := by
  cases matchesTarget <;> cases manifestMatchesPromotedJournal <;>
    cases priorTargetVerified <;> cases validHop <;> cases stageExists <;> decide

theorem mismatched_promoted_journal_is_corrupt
    (priorTargetVerified validHop stageExists : Bool) :
    classifyPromotedJournal false false priorTargetVerified validHop stageExists = .corrupt := by
  cases priorTargetVerified <;> cases validHop <;> cases stageExists <;> rfl

theorem unverified_prior_hop_is_corrupt
    (manifestMatchesPromotedJournal validHop stageExists : Bool) :
    classifyPromotedJournal false manifestMatchesPromotedJournal false validHop stageExists =
      .corrupt := by
  cases manifestMatchesPromotedJournal <;> cases validHop <;> cases stageExists <;> decide

theorem stage_present_poisons_promoted_journal
    (matchesTarget manifestMatchesPromotedJournal priorTargetVerified validHop : Bool) :
    classifyPromotedJournal matchesTarget manifestMatchesPromotedJournal priorTargetVerified
        validHop true = .corrupt := by
  cases matchesTarget <;> cases manifestMatchesPromotedJournal <;>
    cases priorTargetVerified <;> cases validHop <;> rfl

theorem stale_prior_hop_promoted_journal_admits_local_migration
    (invocation : InvocationMode) :
    startupAdmission .migrate .stalePromotedPriorHop .local invocation true =
      match invocation with
      | .automaticOnStart => .runAutomaticStagedMigration
      | .explicitMigrate => .runExplicitStagedMigration := by
  cases invocation <;> rfl

theorem active_journal_never_opens_directly
    (status : StoreStatus) (journal : JournalState)
    (deployment : HomeDeployment) (invocation : InvocationMode) (signerReady : Bool)
    (nonAbsent : journal ≠ .absent) :
    startupAdmission status journal deployment invocation signerReady ≠ .openDirectly := by
  cases status <;> cases journal <;> cases deployment <;> cases invocation <;> cases signerReady <;>
    simp_all [startupAdmission]

theorem local_older_home_auto_migrates_on_start :
    startupAdmission .migrate .absent .local .automaticOnStart true =
      .runAutomaticStagedMigration := by
  rfl

theorem solo_vera_older_home_refuses_until_supported :
    startupAdmission .migrate .absent .soloVera .automaticOnStart true =
      .refuseSoloVeraUnsupported ∧
    startupAdmission .migrate .absent .soloVera .explicitMigrate true =
      .refuseSoloVeraUnsupported := by
  decide

theorem healthy_current_home_opens_directly
    (deployment : HomeDeployment) (invocation : InvocationMode) (signerReady : Bool)
    (valid : deployment ≠ .unknownOrCorrupt) :
    startupAdmission .open .absent deployment invocation signerReady = .openDirectly := by
  cases deployment <;> cases invocation <;> cases signerReady <;> simp_all [startupAdmission]

theorem signer_satisfied_user_requires_key (userKeyAvailable : Bool) :
    signerSatisfied .user userKeyAvailable = userKeyAvailable ∧
    signerSatisfied .node userKeyAvailable = true ∧
    signerSatisfied .none userKeyAvailable = false := by
  cases userKeyAvailable <;> decide

-- Bridge theorems uniting `Deployment.DeploymentMode` and `HomeDeployment` / `startupAdmission`

theorem shared_deployment_mode_maps_to_shared_vera (mode : Deployment.DeploymentMode)
    (hShared : mode.isShared = true) :
    HomeDeployment.ofDeploymentMode (some mode) = .sharedVera := by
  cases mode <;> simp_all [Deployment.DeploymentMode.isShared, HomeDeployment.ofDeploymentMode]

theorem shared_deployment_mode_never_mutates_on_startup
    (mode : Deployment.DeploymentMode) (hShared : mode.isShared = true)
    (status : StoreStatus) (journal : JournalState)
    (invocation : InvocationMode) (signerReady : Bool) :
    (startupAdmission status journal (HomeDeployment.ofDeploymentMode (some mode))
      invocation signerReady).mutatesStore = false := by
  rw [shared_deployment_mode_maps_to_shared_vera mode hShared]
  exact shared_vera_never_migrates_or_resumes status journal invocation signerReady

/-- A home that hosts no Vera node (`isExternal`: a device of an external
cluster, or a client of the embedded home another node hosts) is projected
with the shared homes although a client joins no account group, so
`isShared` alone does not cover it. -/
theorem external_deployment_mode_maps_to_shared_vera (mode : Deployment.DeploymentMode)
    (hExternal : mode.isExternal = true) :
    HomeDeployment.ofDeploymentMode (some mode) = .sharedVera := by
  cases mode <;> simp_all [Deployment.DeploymentMode.isExternal, HomeDeployment.ofDeploymentMode]

theorem external_deployment_mode_never_mutates_on_startup
    (mode : Deployment.DeploymentMode) (hExternal : mode.isExternal = true)
    (status : StoreStatus) (journal : JournalState)
    (invocation : InvocationMode) (signerReady : Bool) :
    (startupAdmission status journal (HomeDeployment.ofDeploymentMode (some mode))
      invocation signerReady).mutatesStore = false := by
  rw [external_deployment_mode_maps_to_shared_vera mode hExternal]
  exact shared_vera_never_migrates_or_resumes status journal invocation signerReady

theorem external_deployment_mode_never_admits_local_staged_migration
    (mode : Deployment.DeploymentMode) (requested : AcpProvider)
    (veraAvailable nodeKeySigns deploymentIntact : Bool)
    (pendingSwitch : DeviceRole.Pending) (pendingHandover : Bool)
    (hExternal : mode.isExternal = true) :
    (Deployment.admitDeploymentMigration mode requested veraAvailable nodeKeySigns
      deploymentIntact pendingSwitch pendingHandover).admitsLocalStagedExecution = false := by
  revert hExternal
  cases mode <;> cases requested <;> cases veraAvailable <;> cases nodeKeySigns <;>
    cases deploymentIntact <;> cases pendingSwitch <;> cases pendingHandover <;> decide

theorem vera_home_client_is_external_and_joins_no_group :
    Deployment.DeploymentMode.veraHomeClient.isExternal = true ∧
      Deployment.DeploymentMode.veraHomeClient.isShared = false := by
  decide

theorem vera_home_client_never_migrates
    (requested : AcpProvider) (veraAvailable nodeKeySigns deploymentIntact : Bool)
    (pendingSwitch : DeviceRole.Pending) (pendingHandover : Bool)
    (status : StoreStatus) (journal : JournalState)
    (invocation : InvocationMode) (signerReady : Bool) :
    (Deployment.admitDeploymentMigration .veraHomeClient requested veraAvailable nodeKeySigns
      deploymentIntact pendingSwitch pendingHandover).admitsLocalStagedExecution = false ∧
    (startupAdmission status journal (HomeDeployment.ofDeploymentMode (some .veraHomeClient))
      invocation signerReady).mutatesStore = false :=
  ⟨external_deployment_mode_never_admits_local_staged_migration _ requested veraAvailable
      nodeKeySigns deploymentIntact pendingSwitch pendingHandover (by decide),
    external_deployment_mode_never_mutates_on_startup _ (by decide) status journal invocation
      signerReady⟩

theorem admitted_deployment_agrees_with_home_deployment
    (mode : Deployment.DeploymentMode) (requested : AcpProvider)
    (veraAvailable nodeKeySigns deploymentIntact : Bool)
    (pendingSwitch : DeviceRole.Pending) (pendingHandover : Bool) :
    (Deployment.admitDeploymentMigration mode requested veraAvailable nodeKeySigns
      deploymentIntact pendingSwitch pendingHandover = .admitLocal →
        HomeDeployment.ofDeploymentMode (some mode) = .local) ∧
    (Deployment.admitDeploymentMigration mode requested veraAvailable nodeKeySigns
      deploymentIntact pendingSwitch pendingHandover = .refuseSoloVeraUnsupported →
        HomeDeployment.ofDeploymentMode (some mode) = .soloVera) := by
  cases mode <;> cases requested <;> cases veraAvailable <;> cases nodeKeySigns <;>
    cases deploymentIntact <;> cases pendingSwitch <;> cases pendingHandover <;> decide

end StoreMigration
