import Lean
import Proofs.Store.StoreMigration

/-!
Versioned store manifest classification across 1.0+ contract versions.

Real stores in the field carry earlier manifest contract versions whose
`policy_ids` shapes differ from the current `StoreManifest`:
- lineage 3 (`studio-1`) and lineage 4 (local Mac): `contract_version = 1`,
  `document_acp = "local"`
- lineage 5 and pre-removal lineage 6: `contract_version = 2`
- lineage 6 (post-Mailbox removal) and lineage 7+ (RC9 + `#5121`):
  `contract_version = 3`

To migrate safely from `contract_version < current` without losing fail-closed
corruption detection, the manifest reader peeks at `contract_version` first:
1. A future `contract_version > current` ALWAYS classifies as `newerContract`
   before strict deserialization, so unknown future fields never look corrupt.
2. `contract_version == 0` ALWAYS classifies as `corruptOrMismatched`.
3. A supported older or current contract version is decoded by its versioned
   envelope, and STILL validates `storage_backend == "regolith"`,
   `manifest.lineage ≤ currentLineage`, and agreement with any observed
   `.gents-private-backend-v<N>` marker.
-/

namespace StoreMigration

/-- Relation of an observed manifest's `contract_version` to this build's
supported range `[minSupportedContract, currentContract]`. -/
inductive ContractVersionRel where
  | zeroInvalid
  | olderSupported
  | current
  | newerFuture
  deriving BEq, DecidableEq, Repr, Lean.ToJson

/-- Relation of an observed manifest's `lineage` field to this build's
`LINEAGE_VERSION`. -/
inductive LineageRel where
  | older
  | current
  | newer
  deriving BEq, DecidableEq, Repr, Lean.ToJson

/-- Storage backend recorded in the manifest (`"regolith"` vs anything else). -/
inductive StorageBackendKind where
  | regolith
  | other
  deriving BEq, DecidableEq, Repr, Lean.ToJson

/-- Agreement between the manifest's `lineage` field and the unique parsed
`.gents-private-backend-v<N>` marker observed in `data/`, if any. -/
inductive MarkerAgreement where
  | matchesManifest
  | noMarker
  | disagreesWithManifest
  deriving BEq, DecidableEq, Repr, Lean.ToJson

/-- Classify an observed `contract_version` against `[minSupported, current]`.
`minSupported` is `1` for RC9 / 1.0 (covering v1, v2, v3 manifests). -/
def classifyContractVersion (observed current minSupported : Nat) : ContractVersionRel :=
  if observed == 0 then .zeroInvalid
  else if current < observed then .newerFuture
  else if observed == current then .current
  else if minSupported ≤ observed then .olderSupported
  else .zeroInvalid

/-- Classify an observed `manifest.lineage` against `currentLineage`. -/
def classifyLineageRel (observed currentLineage : Nat) : LineageRel :=
  if currentLineage < observed then .newer
  else if observed == currentLineage then .current
  else .older

/-- Classify a present `.gents-store-manifest.json` into `ManifestState` before
taking the store lock.

Decision order:
1. Future `contract_version` fails closed as `newerContract` before parsing the
   body so additional future fields are never treated as corruption.
2. `contract_version == 0` or a failed versioned parse fails closed as
   `corruptOrMismatched`.
3. Non-Regolith `storage_backend` fails closed as `corruptOrMismatched`.
4. `manifest.lineage > currentLineage` fails closed as `newerContract`.
5. Disagreement between a present `.gents-private-backend-v<N>` marker and
   `manifest.lineage` fails closed as `corruptOrMismatched` across ALL contract
   versions (closing the gap where older contracts skipped marker consistency).
6. Supported older contracts (e.g. v1 on lineage 3/4, v2 on lineage 5/6)
   classify as `olderContract`, eligible for a registered staged migration.
7. Current contract with current lineage classifies as `matching`. -/
def classifyManifest
    (contractRel : ContractVersionRel)
    (parseOk : Bool)
    (backend : StorageBackendKind)
    (lineageRel : LineageRel)
    (markerAgreement : MarkerAgreement) : ManifestState :=
  match contractRel with
  | .newerFuture => .newerContract
  | .zeroInvalid => .corruptOrMismatched
  | .olderSupported =>
      if !parseOk then .corruptOrMismatched
      else match backend, lineageRel, markerAgreement with
        | .other, _, _ => .corruptOrMismatched
        | .regolith, .newer, _ => .newerContract
        | .regolith, _, .disagreesWithManifest => .corruptOrMismatched
        | .regolith, .older, _ => .olderContract
        | .regolith, .current, _ => .olderContract
  | .current =>
      if !parseOk then .corruptOrMismatched
      else match backend, lineageRel, markerAgreement with
        | .other, _, _ => .corruptOrMismatched
        | .regolith, .newer, _ => .newerContract
        | .regolith, _, .disagreesWithManifest => .corruptOrMismatched
        | .regolith, .older, _ => .olderContract
        | .regolith, .current, _ => .matching

/-- Boot-preflight manifest check before reclaiming `data.migration-source/`
and `data.migration.json` (`StoreMigrationFinish.tla`,
`backend_protection.rs`). -/
def manifestMatchesPromotedJournal
    (manifestLineage : Nat)
    (manifestMigratedFrom : Option Nat)
    (journalFromLineage journalToLineage : Nat) : Bool :=
  manifestLineage == journalToLineage && manifestMigratedFrom == some journalFromLineage

theorem newer_contract_always_classifies_newer
    (parseOk : Bool) (backend : StorageBackendKind)
    (lineageRel : LineageRel) (markerAgreement : MarkerAgreement) :
    classifyManifest .newerFuture parseOk backend lineageRel markerAgreement = .newerContract := by
  rfl

theorem zero_contract_always_corrupt
    (parseOk : Bool) (backend : StorageBackendKind)
    (lineageRel : LineageRel) (markerAgreement : MarkerAgreement) :
    classifyManifest .zeroInvalid parseOk backend lineageRel markerAgreement =
      .corruptOrMismatched := by
  rfl

theorem failed_parse_never_matches_or_migrates
    (contractRel : ContractVersionRel) (backend : StorageBackendKind)
    (lineageRel : LineageRel) (markerAgreement : MarkerAgreement)
    (notFuture : contractRel ≠ .newerFuture) :
    classifyManifest contractRel false backend lineageRel markerAgreement =
      .corruptOrMismatched := by
  cases contractRel <;> simp_all [classifyManifest]

theorem non_regolith_backend_never_matches_or_migrates
    (contractRel : ContractVersionRel) (parseOk : Bool)
    (lineageRel : LineageRel) (markerAgreement : MarkerAgreement)
    (notFuture : contractRel ≠ .newerFuture) :
    classifyManifest contractRel parseOk .other lineageRel markerAgreement =
      .corruptOrMismatched := by
  cases contractRel <;> cases parseOk <;> cases lineageRel <;> cases markerAgreement <;>
    simp_all [classifyManifest]

theorem marker_disagreement_fails_closed
    (contractRel : ContractVersionRel) (parseOk : Bool)
    (backend : StorageBackendKind) (lineageRel : LineageRel)
    (notFuture : contractRel ≠ .newerFuture)
    (notNewerLineage : lineageRel ≠ .newer) :
    classifyManifest contractRel parseOk backend lineageRel .disagreesWithManifest =
      .corruptOrMismatched := by
  cases contractRel <;> cases parseOk <;> cases backend <;> cases lineageRel <;>
    simp_all [classifyManifest]

theorem older_supported_valid_manifest_is_older_contract
    (lineageRel : LineageRel) (markerAgreement : MarkerAgreement)
    (notNewer : lineageRel ≠ .newer)
    (notDisagree : markerAgreement ≠ .disagreesWithManifest) :
    classifyManifest .olderSupported true .regolith lineageRel markerAgreement =
      .olderContract := by
  cases lineageRel <;> cases markerAgreement <;> simp_all [classifyManifest]

theorem matching_manifest_exact_conditions
    (contractRel : ContractVersionRel) (parseOk : Bool)
    (backend : StorageBackendKind) (lineageRel : LineageRel)
    (markerAgreement : MarkerAgreement) :
    classifyManifest contractRel parseOk backend lineageRel markerAgreement = .matching ↔
      contractRel = .current ∧ parseOk = true ∧ backend = .regolith ∧
      lineageRel = .current ∧ markerAgreement ≠ .disagreesWithManifest := by
  cases contractRel <;> cases parseOk <;> cases backend <;> cases lineageRel <;>
    cases markerAgreement <;> decide

theorem corrupt_or_disagreeing_manifest_never_opens
    (lineage : BackendPreflight.Lineage)
    (contractRel : ContractVersionRel) (parseOk : Bool)
    (backend : StorageBackendKind) (lineageRel : LineageRel)
    (migratable beforeLock : Bool)
    (notFuture : contractRel ≠ .newerFuture)
    (notNewerLineage : lineageRel ≠ .newer) :
    openDisposition lineage
      (classifyManifest contractRel parseOk backend lineageRel .disagreesWithManifest)
      migratable beforeLock ≠ .open := by
  rw [marker_disagreement_fails_closed contractRel parseOk backend lineageRel notFuture
        notNewerLineage]
  exact corrupt_manifest_never_opens lineage migratable beforeLock

theorem rc9_contract_versions_classify_as_expected :
    classifyContractVersion 0 3 1 = .zeroInvalid ∧
    classifyContractVersion 1 3 1 = .olderSupported ∧
    classifyContractVersion 2 3 1 = .olderSupported ∧
    classifyContractVersion 3 3 1 = .current ∧
    classifyContractVersion 4 3 1 = .newerFuture := by
  decide

theorem manifest_matches_promoted_journal_iff
    (manifestLineage : Nat) (manifestMigratedFrom : Option Nat)
    (journalFrom journalTo : Nat) :
    manifestMatchesPromotedJournal manifestLineage manifestMigratedFrom journalFrom journalTo =
      true ↔
      manifestLineage = journalTo ∧ manifestMigratedFrom = some journalFrom := by
  simp [manifestMatchesPromotedJournal]

end StoreMigration
