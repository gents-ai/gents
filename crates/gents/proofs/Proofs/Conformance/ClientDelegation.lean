import Proofs.Store.Identity.ClientDelegation
import Proofs.Clients.RuntimeAccess
import Proofs.Clients.AuthoredOutbox
import Proofs.Conformance.Family

namespace Conformance.ClientDelegation

open Lean Identity.ClientDelegation

structure Input where
  issuerMatches : Bool
  workerMatches : Bool
  deploymentMatches : Bool
  fresh : Bool
  verified : Bool
  deriving ToJson

@[conformance_family]
def authentication : Family Input Bool where
  inputs := [false, true].flatMap fun issuerMatches =>
    [false, true].flatMap fun workerMatches =>
      [false, true].flatMap fun deploymentMatches =>
        [false, true].flatMap fun fresh =>
          [false, true].map fun verified =>
            { issuerMatches, workerMatches, deploymentMatches, fresh, verified }
  model := fun i => authenticates "client" ⟨"runtime", "worker", 1⟩ 10
    { issuer := if i.issuerMatches then "client" else "another-client"
      worker := if i.workerMatches then "worker" else "another-worker"
      deployment := if i.deploymentMatches then 1 else 2
      expires := if i.fresh then 20 else 10
      verified := i.verified }

structure GraphInput where
  remote : Bool
  presented : Bool
  actorMatches : Bool
  deriving ToJson

@[conformance_family]
def clientGraph : Family GraphInput Bool where
  inputs := [false, true].flatMap fun remote =>
    [false, true].flatMap fun presented =>
      [false, true].map fun actorMatches => { remote, presented, actorMatches }
  model := fun i => clientGraphReady i.remote i.presented i.actorMatches

structure AccessDecisionInput where
  before : String
  decision : String
  requestFresh : Bool
  grantRecorded : Bool
  nativeAuthority : Bool
  effectsComplete : Bool
  deriving ToJson

@[conformance_family]
def accessDecision : Family AccessDecisionInput String where
  inputs := ["pending", "approved", "rejected", "revoked"].flatMap fun before =>
    ["approve", "reject", "revoke"].flatMap fun decision =>
      [false, true].flatMap fun requestFresh =>
        [false, true].flatMap fun grantRecorded =>
          [false, true].flatMap fun nativeAuthority =>
            [false, true].map fun effectsComplete =>
              { before, decision, requestFresh, grantRecorded, nativeAuthority, effectsComplete }
  model := fun i =>
    let before := match i.before with
      | "approved" => ClientRuntimeAccess.AccessRequestState.approved
      | "rejected" => .rejected | "revoked" => .revoked | _ => .pending
    let decision := match i.decision with
      | "approve" => ClientRuntimeAccess.AccessDecision.approve
      | "reject" => .reject | _ => .revoke
    ClientRuntimeAccess.requestStateToken <|
      ClientRuntimeAccess.settleRequest before decision i.requestFresh i.grantRecorded
        i.nativeAuthority i.effectsComplete

structure AccessSiblingInput where
  siblingState : String
  targetChanged : Bool
  sameClient : Bool
  differentRequest : Bool
  decision : String
  siblingFresh : Bool
  deriving ToJson

@[conformance_family]
def accessSiblingSettlement : Family AccessSiblingInput String where
  inputs := ["pending", "approved", "rejected", "revoked"].flatMap fun siblingState =>
    [false, true].flatMap fun targetChanged =>
      [false, true].flatMap fun sameClient =>
        [false, true].flatMap fun differentRequest =>
          ["approve", "reject", "revoke"].flatMap fun decision =>
            [false, true].map fun siblingFresh =>
              { siblingState, targetChanged, sameClient, differentRequest, decision, siblingFresh }
  model := fun i =>
    let siblingState := match i.siblingState with
      | "approved" => ClientRuntimeAccess.AccessRequestState.approved
      | "rejected" => .rejected | "revoked" => .revoked | _ => .pending
    let decision := match i.decision with
      | "approve" => ClientRuntimeAccess.AccessDecision.approve
      | "reject" => .reject | _ => .revoke
    ClientRuntimeAccess.requestStateToken <|
      ClientRuntimeAccess.settleSibling siblingState i.targetChanged i.sameClient
        i.differentRequest decision i.siblingFresh

structure AccessSupersedeInput where
  existingState : String
  sameClient : Bool
  differentRequest : Bool
  hasLiveGrant : Bool
  deriving ToJson

@[conformance_family]
def accessSupersedeOnNewRequest : Family AccessSupersedeInput String where
  inputs := ["pending", "approved", "rejected", "revoked"].flatMap fun existingState =>
    [false, true].flatMap fun sameClient =>
      [false, true].flatMap fun differentRequest =>
        [false, true].map fun hasLiveGrant =>
          { existingState, sameClient, differentRequest, hasLiveGrant }
  model := fun i =>
    let existingState := match i.existingState with
      | "approved" => ClientRuntimeAccess.AccessRequestState.approved
      | "rejected" => .rejected | "revoked" => .revoked | _ => .pending
    ClientRuntimeAccess.requestStateToken <|
      ClientRuntimeAccess.supersedeOnNewRequest existingState i.sameClient i.differentRequest
        i.hasLiveGrant

structure AccessListedInput where
  state : String
  fresh : Bool
  grantRecorded : Bool
  deriving ToJson

@[conformance_family]
def accessListedRequest : Family AccessListedInput Bool where
  inputs := ["pending", "approved", "rejected", "revoked"].flatMap fun state =>
    [false, true].flatMap fun fresh =>
      [false, true].map fun grantRecorded => { state, fresh, grantRecorded }
  model := fun i =>
    let state := match i.state with
      | "approved" => ClientRuntimeAccess.AccessRequestState.approved
      | "rejected" => .rejected | "revoked" => .revoked | _ => .pending
    ClientRuntimeAccess.listedRequest state i.fresh i.grantRecorded


/-- A saved answer token, as the client journal writes it. -/
def savedAnswer : Option String → Option ClientRuntimeAccess.AccessRequestState
  | some "pending" => some .pending | some "approved" => some .approved
  | some "rejected" => some .rejected | some "revoked" => some .revoked
  | _ => none

/-- A connection status token, as the observer names it. -/
def connectionStatus : Option String → Option RuntimeConnectionObservation.Status
  | some "connecting" => some .connecting | some "connected" => some .connected
  | some "disconnected" => some .disconnected | some "refused" => some .refused
  | some "noEndpoint" => some .noEndpoint
  | _ => none

def savedAnswers : List (Option String) :=
  [none, some "pending", some "approved", some "rejected", some "revoked"]

def connectionStatuses : List (Option String) :=
  [none, some "connecting", some "connected", some "disconnected", some "refused",
    some "noEndpoint"]

structure AccessRecheckInput where
  hasRequest : Bool
  saved : Option String
  status : Option String
  deriving ToJson

@[conformance_family]
def accessRecheck : Family AccessRecheckInput Bool where
  inputs := [false, true].flatMap fun hasRequest =>
    savedAnswers.flatMap fun saved =>
      connectionStatuses.map fun status => { hasRequest, saved, status }
  model := fun i =>
    ClientRuntimeAccess.recheckDue i.hasRequest (savedAnswer i.saved) (connectionStatus i.status)

def standingToken : ClientRuntimeAccess.Standing → String
  | .waiting => "waiting" | .approved => "approved" | .connected => "connected"
  | .declined => "declined" | .revoked => "revoked" | .refused => "refused"

structure AccessStandingInput where
  saved : Option String
  status : Option String
  deriving ToJson

structure AccessStandingOutput where
  standing : String
  action : String
  deriving ToJson

@[conformance_family]
def accessStanding : Family AccessStandingInput AccessStandingOutput where
  inputs := savedAnswers.flatMap fun saved =>
    connectionStatuses.map fun status => { saved, status }
  model := fun i =>
    let saved := savedAnswer i.saved
    let status := connectionStatus i.status
    { standing := standingToken (ClientRuntimeAccess.standing saved status)
      action := match ClientRuntimeAccess.requestAction saved status with
        | .checkConnection => "checkConnection"
        | .requestAgain => "requestAgain"
        | .none => "none" }


structure OutboxPreparationInput where
  bindingMatches : Bool
  pending : Bool
  retainedExists : Bool
  same : Bool
  deriving ToJson

@[conformance_family]
def outboxPreparation : Family OutboxPreparationInput String where
  inputs := [false, true].flatMap fun bindingMatches =>
    [false, true].flatMap fun pending =>
        [false, true].flatMap fun retainedExists =>
            [false, true].map fun same =>
                { bindingMatches, pending, retainedExists, same }
  model := fun i => ClientAuthoredOutbox.reservationToken <|
    ClientAuthoredOutbox.prepare i.bindingMatches i.pending i.retainedExists i.same

deriving instance ToJson for ClientAuthoredOutbox.SavedSend

structure OutboxSelectionInput where
  pending : List ClientAuthoredOutbox.SavedSend
  takesFiles : Option Bool
  steer : Option String
  deriving ToJson

@[conformance_family]
def outboxSelection : Family OutboxSelectionInput (Option String) where
  inputs :=
    let file (id : String) : ClientAuthoredOutbox.SavedSend := ⟨id, true⟩
    let plain (id : String) : ClientAuthoredOutbox.SavedSend := ⟨id, false⟩
    [[], [plain "first"], [file "first"], [plain "first", plain "second"],
      [file "first", plain "second"], [plain "first", file "second"],
      [file "first", file "second"]].flatMap fun pending =>
    [some false, some true, none].flatMap fun takesFiles =>
    [none, some "first", some "second", some "missing"].map fun steer =>
      { pending, takesFiles, steer }
  model := fun i => ClientAuthoredOutbox.select i.pending i.takesFiles i.steer

structure OutboxSessionInput where
  submission : String
  session : Option String
  deriving ToJson

@[conformance_family]
def outboxSession : Family OutboxSessionInput String where
  inputs := ["first", "second"].flatMap fun submission =>
    [none, some "existing", some ""].map fun session => { submission, session }
  model := fun i => ClientAuthoredOutbox.sessionBinding i.submission i.session

end Conformance.ClientDelegation
