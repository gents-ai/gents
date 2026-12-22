import Proofs.Store.Identity.ClientDelegation
import Proofs.Store.Identity.DetachedGrantFence
import Proofs.Store.Identity.GrantSets
import Proofs.Store.Identity.EnrollmentGrant
import Proofs.Store.Identity.RuntimeActorAuthority
import Proofs.Store.Identity.SchemaMigrationGate
import Proofs.Store.Identity.SourceWorkspaceAccess
import Proofs.Store.SchemaInstall
import Proofs.Store.Scratch
import Proofs.Store.SchemaView
import Proofs.Store.AccessClassification
import Proofs.Conformance.Family

namespace Identity.GrantSets

deriving instance Lean.ToJson for GrantSet

attribute [conformance_vocabulary] GrantSet.name

attribute [conformance_function] GrantSet.nativeAdmin GrantSet.permissions

end Identity.GrantSets

namespace Identity.EnrollmentGrant

deriving instance Lean.ToJson for ApprovalStep, DecisionStep, Standing, SettlementStep,
  AfterRemoval, RestorationStep, LevelStep, AgentReach, Admission, Probe

attribute [conformance_function] reaches afterGrant afterStanding nonApprovalDecision
  observeMemberAdministrator settlementStep afterRemoval permissionGrantAdmitted restorationStep

end Identity.EnrollmentGrant

namespace SchemaInstall

deriving instance Lean.ToJson for Live, Decision, ConstraintMismatch, MismatchKind,
  InstallRefusalGuidance

attribute [conformance_function] decide requestAdmitted classifyConstraintMismatch
  constraintMismatchPatchable mismatchGuidance

end SchemaInstall

namespace SchemaView

deriving instance Lean.ToJson for Storage, Source, Refusal, Reached, View, Change

attribute [conformance_function] Storage.copiesSource sourceRefusal

end SchemaView

namespace Conformance.SchemaView

open _root_.SchemaView

def storages : List Storage := [.virtual, .materialized, .downsample]

def collections : List Reached :=
  [.application, .runtime, .unknown].flatMap fun source =>
    [false, true].flatMap fun hasPolicy => [⟨source, hasPolicy, false⟩, ⟨source, hasPolicy, true⟩]

/-- Every root alone, with each one collection joined to it, and with a
refused collection behind an admitted one. -/
def views : List View :=
  storages.flatMap fun storage => [false, true].flatMap fun targetHasPolicy =>
    collections.flatMap fun root =>
      let admitted : Reached := ⟨.application, false, false⟩
      ([[]] ++ collections.map ([·]) ++ collections.map ([admitted, ·])).map
        fun joined => ⟨storage, targetHasPolicy, root, joined⟩

@[conformance_family]
def refusal : Family View (Option Refusal) := ⟨views, _root_.SchemaView.refusal⟩

def refusals : List (Option Refusal) :=
  [none, some .targetPolicy, some .sourceUnknown, some .runtimeSource, some .protectedSource]

def changes : List Change :=
  [false, true].flatMap fun established => refusals.flatMap fun before =>
    refusals.map fun after => ⟨established, before, after⟩

@[conformance_family]
def changeRefusal : Family Change (Option Refusal) :=
  ⟨changes, _root_.SchemaView.changeRefusal⟩

end Conformance.SchemaView

namespace AccessClassification

deriving instance Lean.ToJson for Classification, Failure, Erasure, StoreWrapper,
  InferenceWrapper, SessionWrapper, P2pWrapper, ServiceWrapper, ToolsWrapper, ObserveWrapper, DesktopBridgeWrapper,
  StoreRetryWrapper, ProtocolRetryWrapper, OwnerProbe, StoreOwnerWrapper, PassthroughWrapper,
  Printer, EvalWrapper, PluginExecWrapper, ToolcallsWrapper, DocumentsWrapper,
  StoreTransientClass, StoreFailure

attribute [conformance_function] storeWrapped inferenceWrapped sessionWrapped p2pWrapped
  serviceWrapped toolsWrapped observeWrapped desktopBridgeWrapped storeRetryWrapped protocolRetryWrapped
  storeOwnerFound passthroughWrapped passthroughPrinted evalWrapped pluginExecWrapped toolcallsWrapped
  documentsWrapped storeTransientClassified

end AccessClassification

attribute [conformance_function] Identity.ClientDelegation.credentialForActor

namespace Identity.DetachedGrantFence

deriving instance Lean.ToJson for GrantOrigin, CompletionDecision

attribute [conformance_function] decideGrant

end Identity.DetachedGrantFence

namespace Identity.RuntimeActorAuthority

deriving instance Lean.ToJson for RuntimePath, RequiredAuthority, ActingPrincipal

attribute [conformance_function] requiredAuthority actorAdmitted

end Identity.RuntimeActorAuthority

namespace Scratch

deriving instance Lean.ToJson for OwnerLiveness, Disposition

attribute [conformance_function] disposition staysDue

end Scratch

namespace Identity.SourceWorkspaceAccess

deriving instance Lean.ToJson for OwnerRead, DeleteResult

attribute [conformance_function] attestedByNode passesReceiptGate

structure DeleteDigestInput where
  expected_digest : String
  current_digest : String
  deriving Lean.ToJson

@[conformance_family]
def deleteDigestAdmittedCases : Conformance.Family DeleteDigestInput Bool where
  inputs := [
    ⟨"sha256:aaa", "sha256:aaa"⟩,
    ⟨"sha256:aaa", "sha256:bbb"⟩,
    ⟨"", "sha256:aaa"⟩,
    ⟨"", ""⟩,
    ⟨"sha256:aaa", ""⟩,
    ⟨"sha256:aaa ", "sha256:aaa"⟩,
    ⟨" sha256:aaa", "sha256:aaa"⟩
  ]
  model := fun input => deleteDigestAdmitted input.expected_digest input.current_digest

end Identity.SourceWorkspaceAccess

namespace Identity.SchemaMigrationGate

deriving instance Lean.ToJson for Call, Permission

attribute [conformance_function] admitted required txnCommits

end Identity.SchemaMigrationGate
