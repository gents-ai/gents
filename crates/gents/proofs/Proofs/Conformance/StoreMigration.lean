import Proofs.Store.StoreMigration
import Proofs.Store.StoreMigration.ManifestContract
import Proofs.Store.StoreMigration.Deployment
import Proofs.Store.StoreMigration.Ownership
import Proofs.Store.StoreMigration.CreateGates
import Proofs.Store.StoreMigration.AcpRelationMigration
import Proofs.Store.StoreMigration.CollectionCatalog
import Proofs.Store.StoreMigration.RemapReplay
import Proofs.Store.StoreMigration.Snapshot
import Proofs.Store.StoreMigration.Attachments
import Proofs.Store.StoreMigration.UpgradeContract
import Proofs.Store.StoreMigration.LineageTransforms
import Proofs.Store.StoreMigration.VerificationGate
import Proofs.Conformance.Family

namespace StoreMigration

deriving instance Lean.ToJson for BackendPreflight.Lineage
deriving instance Lean.ToJson for DeviceRole.Pending

-- Existing 5 baseline conformance functions (preserved 100% backward-compatible)
attribute [conformance_function]
  openDisposition
  changeRule
  migrationStep
  mayFinish
  policyTransition

-- Canonical 1.0 Native Staged Store Migration conformance functions (13 functions + 3 families = 16)
attribute [conformance_function]
  classifyManifest
  classifyPromotedJournal
  Deployment.admitDeploymentMigration
  Deployment.planPolicyBundleRotation
  Ownership.resolveOwnerCustody
  startupAdmission
  composeStrategy
  disposition
  tier
  normalizeInFlightRequest
  evaluateVerification
  stageSealStep
  verificationTransition

structure Rc9UpgradePlanInput where
  fromLineage : Nat
  fromContract : Nat
  toLineage : Nat
  toContract : Nat
  provider : AcpProvider
  deriving BEq, DecidableEq, Repr, Lean.ToJson

@[conformance_family]
def rc9UpgradePlanFamily : Conformance.Family Rc9UpgradePlanInput (Option UpgradePlan) :=
  { inputs :=
      [ -- Real supported RC9 local migrations: lineage 3, 4, 5, 6 (v2 & v3) → 7 (v3)
        { fromLineage := 3, fromContract := 1, toLineage := 7, toContract := 3, provider := .local }
      , { fromLineage := 4, fromContract := 1, toLineage := 7, toContract := 3, provider := .local }
      , { fromLineage := 5, fromContract := 2, toLineage := 7, toContract := 3, provider := .local }
      , { fromLineage := 6, fromContract := 2, toLineage := 7, toContract := 3, provider := .local }
      , { fromLineage := 6, fromContract := 3, toLineage := 7, toContract := 3, provider := .local }
        -- Real supported RC9 Solo Vera migrations: lineage 3, 4, 5, 6 (v2 & v3) → 7 (v3)
      , { fromLineage := 3, fromContract := 1, toLineage := 7, toContract := 3, provider := .vera }
      , { fromLineage := 4, fromContract := 1, toLineage := 7, toContract := 3, provider := .vera }
      , { fromLineage := 5, fromContract := 2, toLineage := 7, toContract := 3, provider := .vera }
      , { fromLineage := 6, fromContract := 2, toLineage := 7, toContract := 3, provider := .vera }
      , { fromLineage := 6, fromContract := 3, toLineage := 7, toContract := 3, provider := .vera }
        -- Negative cases: pre-lineage 3, wrong contract, noop, downgrade, future target
      , { fromLineage := 0, fromContract := 1, toLineage := 7, toContract := 3, provider := .local }
      , { fromLineage := 2, fromContract := 1, toLineage := 7, toContract := 3, provider := .local }
      , { fromLineage := 3, fromContract := 2, toLineage := 7, toContract := 3, provider := .local }
      , { fromLineage := 7, fromContract := 3, toLineage := 7, toContract := 3, provider := .local }
      , { fromLineage := 8, fromContract := 3, toLineage := 7, toContract := 3, provider := .local }
      , { fromLineage := 4, fromContract := 1, toLineage := 8, toContract := 3, provider := .local }
      ]
    model := fun i =>
      rc9UpgradePlan i.fromLineage i.fromContract i.toLineage i.toContract i.provider }

structure HomeDeploymentInput where
  mode : Option Deployment.DeploymentMode
  deriving BEq, DecidableEq, Repr, Lean.ToJson

@[conformance_family]
def homeDeploymentFamily : Conformance.Family HomeDeploymentInput HomeDeployment :=
  { inputs :=
      [ none, some .local, some .soloVera, some .sharedVeraActive, some .sharedVeraBackup
      , some .sharedVeraExternalHost, some .sharedVeraExternalFollower, some .veraHomeClient
      ].map fun mode => { mode }
    model := fun i => HomeDeployment.ofDeploymentMode i.mode }

@[conformance_family]
def rc9CreateGatesFamily :
    Conformance.Family CreateGates.Rc9CreateGateCase CreateGates.CreateGateVerdict :=
  { inputs := CreateGates.rc9AuthorizedMigrationCases ++ CreateGates.rc9RefusedMigrationCases
    model := CreateGates.evaluateRc9CreateGateCase }

@[conformance_family]
def acpRelationMigrationFamily :
    Conformance.Family AcpRelationMigration.AcpRelationMigrationCase
      AcpRelationMigration.AcpRelationDisposition :=
  { inputs := AcpRelationMigration.acpRelationMigrationCases
    model := fun i =>
      AcpRelationMigration.migrateHouseholdRelation i.targetResource i.relation i.subjectType }

@[conformance_family]
def nodeKeyBackfillFamily :
    Conformance.Family AcpRelationMigration.NodeKeyBackfillCase (List String) :=
  { inputs := AcpRelationMigration.nodeKeyBackfillCases
    model := fun i =>
      AcpRelationMigration.backfillNodeKeyRelations i.fromLineage i.existingNodeKeyRels }

@[conformance_family]
def fieldReferenceResolutionFamily :
    Conformance.Family FieldReferenceCase FieldReferenceResolution :=
  { inputs := fieldReferenceResolutionCases
    model := fun i =>
      resolveFieldReference i.collection i.field i.value i.mappedCollection }

end StoreMigration
