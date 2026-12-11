import Proofs.Store.Identity.ClientDelegation
import Proofs.Store.Identity.DetachedGrantFence
import Proofs.Store.Identity.GrantSets
import Proofs.Store.Identity.EnrollmentGrant
import Proofs.Store.Identity.RuntimeActorAuthority
import Proofs.Store.Identity.SchemaMigrationGate
import Proofs.Store.Identity.SourceWorkspaceAccess
import Proofs.Store.SchemaInstall
import Proofs.Store.Scratch
import Proofs.Store.AccessClassification
import Proofs.Conformance.Family

namespace Identity.GrantSets

deriving instance Lean.ToJson for GrantSet

attribute [conformance_vocabulary] GrantSet.name

attribute [conformance_function] GrantSet.nativeAdmin GrantSet.permissions

end Identity.GrantSets

namespace Identity.EnrollmentGrant

deriving instance Lean.ToJson for ApprovalStep, DecisionStep, Standing, SettlementStep,
  AfterRemoval, RestorationStep

attribute [conformance_function] afterGrant afterStanding nonApprovalDecision
  observeMemberAdministrator settlementStep afterRemoval permissionGrantAdmitted restorationStep

end Identity.EnrollmentGrant

namespace SchemaInstall

deriving instance Lean.ToJson for Live, Decision, ConstraintMismatch, MismatchKind,
  InstallRefusalGuidance

attribute [conformance_function] decide requestAdmitted classifyConstraintMismatch
  constraintMismatchPatchable mismatchGuidance

end SchemaInstall

namespace AccessClassification

deriving instance Lean.ToJson for Classification, Failure, Erasure, StoreWrapper,
  InferenceWrapper, SessionWrapper, P2pWrapper, ServiceWrapper, ToolsWrapper, DesktopCoreWrapper, AutomationWrapper, DesktopBridgeWrapper,
  StoreRetryWrapper, ProtocolRetryWrapper, OwnerProbe, StoreOwnerWrapper, PassthroughWrapper,
  Printer, EvalWrapper, ToolcallsWrapper, DocumentsWrapper

attribute [conformance_function] storeWrapped inferenceWrapped sessionWrapped p2pWrapped
  serviceWrapped toolsWrapped desktopCoreWrapped automationWrapped desktopBridgeWrapped storeRetryWrapped protocolRetryWrapped
  storeOwnerFound passthroughWrapped passthroughPrinted evalWrapped toolcallsWrapped
  documentsWrapped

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

end Identity.SourceWorkspaceAccess

namespace Identity.SchemaMigrationGate

deriving instance Lean.ToJson for Call, Permission

attribute [conformance_function] admitted required

end Identity.SchemaMigrationGate
