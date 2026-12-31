import Lean
import Proofs.Store.StoreMigration
import Proofs.Store.DocumentAcpChoice
import Proofs.Store.DeviceRole

/-!
Deployment-mode admission, provider preservation, shared-home role/handover
fencing, and atomic built-in policy bundle rotation for staged 1.0 store
migrations (`gents_store::local::store_migration`).

A staged migration preserves the store's document ACP provider (`local` stays
`local`, `vera` stays `vera`) and rotates the entire built-in policy bundle
(`Household`, `ClientJournal`, `ToolFileChange`, plus optional `transportV2`
on Vera homes and removal of the pre-contract-v3 `Mailbox` policy) atomically
in a fresh staged store.

Shared Vera homes (`Active`, `Backup`, `ExternalHost`, `ExternalFollower`)
never undergo blind local policy rotation:
- `ExternalHost` and `ExternalFollower` are governed by the external Vera
  cluster's genesis and validators.
- A client of another node's embedded home (`VeraConnection::Client`) is
  governed by that home's genesis in the same way, though it joins no account
  group.
- `Backup` holds no consensus authority to create a new deployment and must
  re-pair with a migrated active home.
- `Active` administers a shared device group under the account key
  (`DocumentAcpChoice.Administrator.account`), so rotating Vera genesis locally
  would fork or orphan paired backups; it refuses local staged execution and
  directs an explicit account-coordinated re-pair ceremony with a strictly
  advancing pairing epoch.
- Any pending role switch (`DeviceRole.Pending ≠ .none`) or unconfirmed
  handover certificate (`pendingHandover = true`) fences migration
  unconditionally.
-/

namespace StoreMigration.Deployment

/-- The deployment topology recorded by a store's manifest and
`.gents-embedded-vera-deployment` record. -/
inductive DeploymentMode where
  | local
  | soloVera
  | sharedVeraActive
  | sharedVeraBackup
  | sharedVeraExternalHost
  | sharedVeraExternalFollower
  /-- A home that hosts no Vera node and no device group: its node verifies
  against the embedded Vera home another node hosts, under that home's
  genesis trust (`VeraConnection::Client`). -/
  | veraHomeClient
  deriving BEq, DecidableEq, Repr, Lean.ToJson

/-- The `StoreMigration.AcpProvider` corresponding to a deployment mode. -/
def DeploymentMode.provider : DeploymentMode → StoreMigration.AcpProvider
  | .local => .local
  | .soloVera
  | .sharedVeraActive
  | .sharedVeraBackup
  | .sharedVeraExternalHost
  | .sharedVeraExternalFollower
  | .veraHomeClient => .vera

/-- The `DocumentAcpChoice.Provider` corresponding to a deployment mode. -/
def DeploymentMode.choiceProvider : DeploymentMode → DocumentAcpChoice.Provider
  | .local => .nodeStore
  | .soloVera
  | .sharedVeraActive
  | .sharedVeraBackup
  | .sharedVeraExternalHost
  | .sharedVeraExternalFollower
  | .veraHomeClient => .embeddedVera

/-- Whether the deployment is shared across devices under an account group.
A client of another node's home joins no account group. -/
def DeploymentMode.isShared : DeploymentMode → Bool
  | .local | .soloVera | .veraHomeClient => false
  | .sharedVeraActive
  | .sharedVeraBackup
  | .sharedVeraExternalHost
  | .sharedVeraExternalFollower => true

/-- Whether the home hosts no Vera node of its own: it runs on an external
standalone Vera cluster, or verifies against the embedded home another node
hosts. Either way the deployment's genesis and validators are not this
home's to replace. -/
def DeploymentMode.isExternal : DeploymentMode → Bool
  | .sharedVeraExternalHost | .sharedVeraExternalFollower | .veraHomeClient => true
  | _ => false

/-- Who administers a Vera deployment of this mode, aligned with
`DocumentAcpChoice.initialAdministration`. -/
def DeploymentMode.administrator (mode : DeploymentMode) : DocumentAcpChoice.Administrator :=
  (DocumentAcpChoice.initialAdministration mode.isShared).administrator

/-- The three built-in document ACP policies shipped in contract version 3
(`gents_protocol::schemas::BuiltInPolicy`). -/
inductive BuiltInPolicyKind where
  | household
  | clientJournal
  | toolFileChange
  deriving BEq, DecidableEq, Repr, Lean.ToJson

def BuiltInPolicyKind.all : List BuiltInPolicyKind :=
  [.household, .clientJournal, .toolFileChange]

/-- Atomic policy-bundle rotation plan for a fresh staged store rebuild.
Whenever any built-in policy, collection resource binding, or legacy
`Mailbox` removal changes the store's policy set, all three contract-v3
built-in policies (`Household`, `ClientJournal`, `ToolFileChange`) are
registered together in the staged store under the provider's registration
mechanism (`nodeCounter` for `local`, `veraSeed` for `vera`) and signed by
the User. `bindsTransportV2` is admitted only on Vera homes. -/
structure PolicyRotationPlan where
  provider : StoreMigration.AcpProvider
  registration : StoreMigration.PolicyRegistration
  rotatesHousehold : Bool
  rotatesClientJournal : Bool
  rotatesToolFileChange : Bool
  dropsLegacyMailbox : Bool
  bindsTransportV2 : Bool
  rebuildsStagedStore : Bool
  reRegistersDocuments : Bool
  signer : StoreMigration.MigrationSigner
  deriving BEq, DecidableEq, Repr, Lean.ToJson

def planPolicyBundleRotation
    (provider : StoreMigration.AcpProvider)
    (householdChanged clientJournalChanged toolFileChangeChanged
     resourceBindingChanged dropsLegacyMailbox usesTransportV2 : Bool) :
    PolicyRotationPlan :=
  let transportV2 :=
    match provider with
    | .local => false
    | .vera => usesTransportV2
  let anyPolicyChange :=
    householdChanged || clientJournalChanged || toolFileChangeChanged ||
      dropsLegacyMailbox || transportV2
  let anyBindingChange := anyPolicyChange || resourceBindingChanged
  if anyBindingChange then
    let registration :=
      if anyPolicyChange then
        match provider with
        | .local => .nodeCounter
        | .vera => .veraSeed
      else .none
    { provider
      registration
      rotatesHousehold := anyPolicyChange
      rotatesClientJournal := anyPolicyChange
      rotatesToolFileChange := anyPolicyChange
      dropsLegacyMailbox
      bindsTransportV2 := transportV2
      rebuildsStagedStore := true
      reRegistersDocuments := true
      signer := .user }
  else
    { provider
      registration := .none
      rotatesHousehold := false
      rotatesClientJournal := false
      rotatesToolFileChange := false
      dropsLegacyMailbox := false
      bindsTransportV2 := false
      rebuildsStagedStore := false
      reRegistersDocuments := false
      signer := .none }

/-- Result of checking whether a deployment may execute a local staged store
migration. Every refusal is explicit and leaves the home untouched. -/
inductive DeploymentMigrationVerdict where
  | admitLocal
  | refuseSoloVeraUnsupported
  | refuseProviderSwitch
  | refuseVeraUnavailable
  | refuseNodeKeyCannotSign
  | refuseDeploymentDamaged
  | refusePendingRoleSwitch
  | refuseSharedActiveRequiresRePair
  | refuseSharedBackupRequiresRePair
  | refuseExternalClusterGoverned
  deriving BEq, DecidableEq, Repr, Lean.ToJson

def DeploymentMigrationVerdict.admitsLocalStagedExecution : DeploymentMigrationVerdict → Bool
  | .admitLocal => true
  | _ => false

def DeploymentMigrationVerdict.requiresRePair : DeploymentMigrationVerdict → Bool
  | .refuseSharedActiveRequiresRePair | .refuseSharedBackupRequiresRePair => true
  | _ => false

/-- Decide whether a store of `mode` may run a local staged migration when
invoked with `requestedProvider`.

Refusal precedence:
1. Provider mismatch (`local` ↔ `vera` switching is forbidden).
2. Pending role switch (`DeviceRole.Pending ≠ .none`) or unconfirmed handover
   certificate (`pendingHandover = true`) fences all writes unconditionally.
3. For `.local`: always admitted (independent of Vera build availability).
4. For Vera modes: requires `veraAvailable`, `nodeKeySigns`, and an intact
   recorded deployment (`deploymentIntact`, matching `DocumentAcpChoice.reopen`).
5. Among intact Vera modes: `.soloVera` fails closed with
   `refuseSoloVeraUnsupported` until User-signed Vera consensus replay is
   implemented; `.sharedVeraActive` and `.sharedVeraBackup` explicitly refuse
   and direct re-pairing; `.sharedVeraExternalHost`,
   `.sharedVeraExternalFollower` and `.veraHomeClient` refuse as governed by
   a deployment they do not host. -/
def admitDeploymentMigration
    (mode : DeploymentMode)
    (requestedProvider : StoreMigration.AcpProvider)
    (veraAvailable nodeKeySigns deploymentIntact : Bool)
    (pendingSwitch : DeviceRole.Pending)
    (pendingHandover : Bool) : DeploymentMigrationVerdict :=
  if requestedProvider != mode.provider then
    .refuseProviderSwitch
  else if pendingSwitch != .none || pendingHandover then
    .refusePendingRoleSwitch
  else
    match mode with
    | .local => .admitLocal
    | .soloVera =>
      if !veraAvailable then .refuseVeraUnavailable
      else if !nodeKeySigns then .refuseNodeKeyCannotSign
      else if !deploymentIntact then .refuseDeploymentDamaged
      else .refuseSoloVeraUnsupported
    | .sharedVeraActive =>
      if !veraAvailable then .refuseVeraUnavailable
      else if !nodeKeySigns then .refuseNodeKeyCannotSign
      else if !deploymentIntact then .refuseDeploymentDamaged
      else .refuseSharedActiveRequiresRePair
    | .sharedVeraBackup =>
      if !veraAvailable then .refuseVeraUnavailable
      else if !nodeKeySigns then .refuseNodeKeyCannotSign
      else if !deploymentIntact then .refuseDeploymentDamaged
      else .refuseSharedBackupRequiresRePair
    | .sharedVeraExternalHost | .sharedVeraExternalFollower | .veraHomeClient =>
      .refuseExternalClusterGoverned

/-- Explicit shared-home re-pair admission post-condition: after a shared
embedded Vera home refuses local staged migration, re-pairing is admitted only
with account approval, no pending role switch or handover, and a strictly
advancing pairing epoch (`priorEpoch < nextEpoch`). -/
def sharedRePairAdmitted
    (mode : DeploymentMode)
    (priorEpoch nextEpoch : Nat)
    (accountApproved : Bool)
    (pendingSwitch : DeviceRole.Pending)
    (pendingHandover : Bool) : Bool :=
  (mode == .sharedVeraActive || mode == .sharedVeraBackup) &&
    accountApproved &&
    pendingSwitch == .none &&
    !pendingHandover &&
    decide (priorEpoch < nextEpoch)

theorem provider_switch_always_refused
    (mode : DeploymentMode) (requested : StoreMigration.AcpProvider)
    (veraAvailable nodeKeySigns deploymentIntact : Bool)
    (pendingSwitch : DeviceRole.Pending) (pendingHandover : Bool)
    (hDiff : requested ≠ mode.provider) :
    admitDeploymentMigration mode requested veraAvailable nodeKeySigns deploymentIntact
      pendingSwitch pendingHandover = .refuseProviderSwitch := by
  revert hDiff
  cases mode <;> cases requested <;> cases veraAvailable <;> cases nodeKeySigns <;>
    cases deploymentIntact <;> cases pendingSwitch <;> cases pendingHandover <;> decide

theorem admitted_migration_preserves_provider
    (mode : DeploymentMode) (requested : StoreMigration.AcpProvider)
    (veraAvailable nodeKeySigns deploymentIntact : Bool)
    (pendingSwitch : DeviceRole.Pending) (pendingHandover : Bool)
    (hAdmit : (admitDeploymentMigration mode requested veraAvailable nodeKeySigns
      deploymentIntact pendingSwitch pendingHandover).admitsLocalStagedExecution = true) :
    requested = mode.provider := by
  revert hAdmit
  cases mode <;> cases requested <;> cases veraAvailable <;> cases nodeKeySigns <;>
    cases deploymentIntact <;> cases pendingSwitch <;> cases pendingHandover <;> decide

theorem pending_switch_or_handover_never_admits
    (mode : DeploymentMode) (requested : StoreMigration.AcpProvider)
    (veraAvailable nodeKeySigns deploymentIntact : Bool)
    (pendingSwitch : DeviceRole.Pending) (pendingHandover : Bool)
    (hFenced : pendingSwitch ≠ .none ∨ pendingHandover = true) :
    (admitDeploymentMigration mode requested veraAvailable nodeKeySigns
      deploymentIntact pendingSwitch pendingHandover).admitsLocalStagedExecution = false := by
  revert hFenced
  cases mode <;> cases requested <;> cases veraAvailable <;> cases nodeKeySigns <;>
    cases deploymentIntact <;> cases pendingSwitch <;> cases pendingHandover <;> decide

theorem shared_vera_never_admits_local_staged_migration
    (mode : DeploymentMode) (requested : StoreMigration.AcpProvider)
    (veraAvailable nodeKeySigns deploymentIntact : Bool)
    (pendingSwitch : DeviceRole.Pending) (pendingHandover : Bool)
    (hShared : mode.isShared = true) :
    (admitDeploymentMigration mode requested veraAvailable nodeKeySigns
      deploymentIntact pendingSwitch pendingHandover).admitsLocalStagedExecution = false := by
  revert hShared
  cases mode <;> cases requested <;> cases veraAvailable <;> cases nodeKeySigns <;>
    cases deploymentIntact <;> cases pendingSwitch <;> cases pendingHandover <;> decide

theorem shared_embedded_vera_refusal_directs_repair
    (mode : DeploymentMode)
    (hEmbeddedShared : mode = .sharedVeraActive ∨ mode = .sharedVeraBackup) :
    (admitDeploymentMigration mode .vera true true true .none false).requiresRePair = true := by
  rcases hEmbeddedShared with rfl | rfl <;> decide

theorem external_vera_refuses_as_external_cluster
    (mode : DeploymentMode) (veraAvailable nodeKeySigns deploymentIntact : Bool)
    (hExt : mode.isExternal = true) :
    admitDeploymentMigration mode .vera veraAvailable nodeKeySigns deploymentIntact
      .none false = .refuseExternalClusterGoverned := by
  revert hExt
  cases mode <;> cases veraAvailable <;> cases nodeKeySigns <;> cases deploymentIntact <;> decide

theorem solo_vera_refused_until_user_signed_vera_replay_supported
    (mode : DeploymentMode) (requested : StoreMigration.AcpProvider)
    (veraAvailable nodeKeySigns deploymentIntact : Bool)
    (pendingSwitch : DeviceRole.Pending) (pendingHandover : Bool)
    (h : admitDeploymentMigration mode requested veraAvailable nodeKeySigns deploymentIntact
      pendingSwitch pendingHandover = .refuseSoloVeraUnsupported) :
    mode = .soloVera ∧ requested = .vera ∧ veraAvailable = true ∧
      nodeKeySigns = true ∧ deploymentIntact = true ∧
      pendingSwitch = .none ∧ pendingHandover = false := by
  revert h
  cases mode <;> cases requested <;> cases veraAvailable <;> cases nodeKeySigns <;>
    cases deploymentIntact <;> cases pendingSwitch <;> cases pendingHandover <;> decide

theorem local_admission_independent_of_vera_flags
    (requested : StoreMigration.AcpProvider)
    (v1 k1 i1 v2 k2 i2 : Bool)
    (pendingSwitch : DeviceRole.Pending) (pendingHandover : Bool) :
    admitDeploymentMigration .local requested v1 k1 i1 pendingSwitch pendingHandover =
      admitDeploymentMigration .local requested v2 k2 i2 pendingSwitch pendingHandover := by
  cases requested <;> cases pendingSwitch <;> cases pendingHandover <;> rfl

theorem policy_bundle_rotation_is_atomic
    (provider : StoreMigration.AcpProvider)
    (hCh cCh tCh rCh dropM tv2 : Bool) :
    let plan := planPolicyBundleRotation provider hCh cCh tCh rCh dropM tv2
    (plan.rotatesHousehold = plan.rotatesClientJournal ∧
      plan.rotatesClientJournal = plan.rotatesToolFileChange) ∧
    (plan.rotatesHousehold = true →
      plan.rebuildsStagedStore = true ∧
      plan.reRegistersDocuments = true ∧
      plan.signer = .user ∧
      plan.registration = match provider with
        | .local => .nodeCounter
        | .vera => .veraSeed) := by
  cases provider <;> cases hCh <;> cases cCh <;> cases tCh <;> cases rCh <;>
    cases dropM <;> cases tv2 <;> decide

theorem policy_bundle_preserves_provider
    (provider : StoreMigration.AcpProvider)
    (hCh cCh tCh rCh dropM tv2 : Bool) :
    (planPolicyBundleRotation provider hCh cCh tCh rCh dropM tv2).provider = provider := by
  cases provider <;> cases hCh <;> cases cCh <;> cases tCh <;> cases rCh <;>
    cases dropM <;> cases tv2 <;> rfl

theorem transport_v2_only_binds_on_vera
    (provider : StoreMigration.AcpProvider)
    (hCh cCh tCh rCh dropM tv2 : Bool)
    (h : (planPolicyBundleRotation provider hCh cCh tCh rCh dropM tv2).bindsTransportV2 = true) :
    provider = .vera := by
  revert h
  cases provider <;> cases hCh <;> cases cCh <;> cases tCh <;> cases rCh <;>
    cases dropM <;> cases tv2 <;> decide

theorem shared_repair_advances_epoch_and_requires_account
    (mode : DeploymentMode) (priorEpoch nextEpoch : Nat) (accountApproved : Bool)
    (pendingSwitch : DeviceRole.Pending) (pendingHandover : Bool)
    (h : sharedRePairAdmitted mode priorEpoch nextEpoch accountApproved
      pendingSwitch pendingHandover = true) :
    priorEpoch < nextEpoch ∧ accountApproved = true ∧
      pendingSwitch = .none ∧ pendingHandover = false ∧
      mode.administrator = .account := by
  unfold sharedRePairAdmitted at h
  cases mode <;> cases accountApproved <;> cases pendingSwitch <;> cases pendingHandover <;>
    simp [DeploymentMode.administrator, DeploymentMode.isShared,
      DocumentAcpChoice.initialAdministration] at h ⊢
  all_goals
    rcases h with ⟨hMode, hLt⟩
    first
    | exact hLt
    | (exfalso; revert hMode; decide)

theorem deployment_agrees_with_document_acp_choice_admit
    (mode : DeploymentMode) (requested : StoreMigration.AcpProvider)
    (veraAvailable nodeKeySigns deploymentIntact : Bool)
    (pendingSwitch : DeviceRole.Pending) (pendingHandover : Bool)
    (hAdmit : (admitDeploymentMigration mode requested veraAvailable nodeKeySigns
      deploymentIntact pendingSwitch pendingHandover).admitsLocalStagedExecution = true) :
    let store := match mode.choiceProvider with
      | .nodeStore => DocumentAcpChoice.Store.createdOnNodeStore
      | .embeddedVera => DocumentAcpChoice.Store.createdOnEmbeddedVera
    (DocumentAcpChoice.admit store mode.choiceProvider veraAvailable nodeKeySigns).started =
      some mode.choiceProvider := by
  revert hAdmit
  cases mode <;> cases requested <;> cases veraAvailable <;> cases nodeKeySigns <;>
    cases deploymentIntact <;> cases pendingSwitch <;> cases pendingHandover <;> decide

end StoreMigration.Deployment
