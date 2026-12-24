import Proofs.Store.Identity.Household
import Proofs.Tools.ExternalImport
import Proofs.Conformance.Family

namespace Tools.ExternalImport

deriving instance Lean.ToJson for PathClass, EnvEntryKind, AdmissionDecision,
  CursorStatus, OffsetRelation, PrefixRelation, SyncAction

attribute [conformance_function] decideSessionAdmission decideEnvAdmission decideSync
  statMaySkip externalImportReferenceAllowed linkArchive

end Tools.ExternalImport

namespace Conformance.ArchiveMembership

open Lean Identity.Household

structure Input where
  actor : String
  granted : Bool
  deriving ToJson

structure Output where
  sharedRead : Bool
  privateRead : Bool
  update : Bool
  deriving ToJson

/-- Observe workers, managers and unrelated clients after grant and after
revocation against the same shared and private sessions. -/
@[conformance_family]
def access : Family Input Output where
  inputs := [true, false].flatMap fun granted =>
    ["worker", "manager", "unrelated"].map fun actor => { actor, granted }
  model := fun i =>
    let has := allowed 8 (archiveExample i.granted) i.actor "sessions"
    { sharedRead := has "archive" "read"
      privateRead := has "ordinary" "read"
      update := has "archive" "update" }

end Conformance.ArchiveMembership
