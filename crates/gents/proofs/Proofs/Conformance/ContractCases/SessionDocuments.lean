import Proofs.Session.AgentSession
import Proofs.Session.SessionFork
import Proofs.Session.SessionRecovery
import Proofs.Conformance.Family
import Proofs.Conformance.Functions.Session
import Proofs.Conformance.ContractCases.RequestInput
import Proofs.Conformance.ContractCases.SessionRecovery

namespace Conformance.SessionDocuments
open AgentSession

def scope : Scope := ⟨1, 10, some 2⟩
def session : Document :=
  { scope := scope
    agent:= 3
    createdAt := 1
    tags := ["review", "session-test"]
    provenance := some
      { task := some 4
        parentRequestDoc := some 6
        startedBy := some ⟨5, 6, some 7⟩
        fork := some ⟨7, 2⟩ } }
example : starterIndex session = some (5, 6) := by decide
example : startedBy session = some ⟨5, 6, some 7⟩ := by decide
example : ensure? (some session) { session with provenance := none } = some session := by decide
example : starterIndex { session with provenance := none } = none := by decide

def starterReceipt : CreationReceipt :=
  { scope := scope, sessionDoc := 8, agent := 3, openingRequestDoc := 9,
    causalKind := 1, causeBinding := 2,
    starter := some ⟨⟨5, 6, some 7⟩, 11⟩ }
example : verifiedStarter starterReceipt 8 ⟨5, 6, some 7⟩ 11 (5, 6) true = some ⟨5, 6, some 7⟩ := by decide
example : verifiedStarter starterReceipt 9 ⟨5, 6, some 7⟩ 11 (5, 6) true = none := by decide
example : verifiedStarter starterReceipt 8 ⟨5, 6, some 7⟩ 11 (5, 7) true = none := by decide
example : verifiedStarter starterReceipt 8 ⟨5, 7, some 7⟩ 11 (5, 7) true = none := by decide
example : verifiedStarter starterReceipt 8 ⟨5, 6, some 7⟩ 12 (5, 6) true = none := by decide
example : verifiedStarter starterReceipt 8 ⟨5, 6, some 7⟩ 11 (5, 6) false = none := by decide
example : observedStarter (some (5, 6)) (some starterReceipt) 8 (some ⟨5, 6, some 7⟩) (some 11) true = some ⟨5, 6, some 7⟩ := by decide
example : observedStarter (some (5, 6)) (some starterReceipt) 8 none (some 12) true = none := by decide
example : observedStarter none (some starterReceipt) 8 (some ⟨5, 6, some 7⟩) (some 11) true = none := by decide

def admissionRequested : Document :=
  { session with
    title := some ⟨"task", .task⟩
    provenance := some {
      task := some 4
      parentRequestDoc := some 11
      startedBy := some ⟨5, 6, some 7⟩
      openingRequestDoc := some 9 } }

def admissionInput : AdmissionInput :=
  { requested := admissionRequested, actor := 2, sessionDoc := 8, agentDoc := 30,
    requestDoc := 9, receipt := some starterReceipt, authorized := true, commit := true }

def unattendedRequested : Document :=
  { admissionRequested with
    title := requestTitle (some "task")
    provenance := some { task := some 4, openingRequestDoc := some 9 } }

def admissionExisting : AgentSession.AdmissionState :=
  { session := some session, sessionOwner := some 2, sessionDoc := some 8,
    sessionParent := some 30, sessionWorker := some 3, receipt := some starterReceipt }

/-- A Client's new session carries the request's scope, Agent and creation time
and nothing else: no provenance, receipt, title or tags. -/
def clientRequested : Document := { scope := scope, agent := 3, createdAt := 1 }

def clientInput : AdmissionInput :=
  { requested := clientRequested, actor := 2, sessionDoc := 8, agentDoc := 30,
    requestDoc := 9, receipt := none, authorized := true, commit := true }

def clientExisting : AgentSession.AdmissionState := admitRequest {} clientInput

/-- A session is created under its Agent, so an interrupted publication lacks
only the working Agent. -/
def clientIncomplete : AgentSession.AdmissionState :=
  { session := some clientRequested, sessionOwner := some 2, sessionDoc := some 8,
    sessionParent := some 30 }

def nextClientInput : AdmissionInput := { clientInput with requestDoc := 12 }

def admissionCases : List (String × AgentSession.AdmissionState × AdmissionInput) :=
  [ ("client_creation", {}, clientInput)
  , ("agent_unattended_creation", {}, { admissionInput with actor := 3, requested := unattendedRequested })
  , ("grant_denied_rolls_back", {}, { clientInput with authorized := false })
  , ("commit_failure_rolls_back", {}, { clientInput with commit := false })
  , ("reuse_preserves_session", clientExisting, nextClientInput)
  , ("changed_agent_rejected", clientExisting,
      { nextClientInput with requested := { clientRequested with agent := 99 } })
  , ("incomplete_session_rejected", clientIncomplete, clientInput)
  , ("reserved_grant_denied_leaves_reservation", {},
      { clientInput with reserved := true, authorized := false })
  , ("reserved_commit_failure_leaves_reservation", {},
      { clientInput with reserved := true, commit := false })
  , ("reserved_session_is_reused", {}, { clientInput with reserved := true }) ]

example : (admitRequest {} admissionInput).requestParent = some 8 := by decide
example : (admitRequest {} admissionInput).requestWorker = some 3 := by decide
example : (admitRequest {} { admissionInput with actor := 3 }).sessionOwner = some 3 := by decide
example : (admitRequest {} { admissionInput with actor := 3 }).requestWorker = none := by decide
example : (admitRequest admissionExisting admissionInput).session = some session := by decide
example : (admitRequest admissionExisting admissionInput).receipt = some starterReceipt := by decide
/-- An Agent creating a session for another Agent owns it and grants that Agent
`working_agent` on the session and the request. -/
example : (admitRequest {} { admissionInput with actor := 7 }).sessionOwner = some 7 ∧
    (admitRequest {} { admissionInput with actor := 7 }).sessionWorker = some 3 ∧
    (admitRequest {} { admissionInput with actor := 7 }).requestWorker = some 3 := by decide
example : admitRequest { admissionExisting with sessionDoc := none } admissionInput =
    { admissionExisting with sessionDoc := none } := by decide
example : admitRequest {} { clientInput with reserved := true } = clientExisting := by decide

def request (id time : Nat) : RequestFact :=
  { purpose := .normal, scope, agent:= 3, createdAt := time, observed := ⟨id + 100, id, .failed⟩ }
def old := request 1 2
def newerRequest := request 2 2

/-- #3604: the predecessor finished in the same second its successor was
admitted, and the successor's random id sorts lower. -/
def finishedPredecessor : RequestFact :=
  { request 9 7 with observed := ⟨109, 9, .completed⟩, terminalizedAt := some 7100 }
def sameSecondClaim : RequestFact :=
  { request 4 7 with observed := ⟨104, 4, .claimed⟩ }
def sameSecondCompletion : RequestFact :=
  { request 4 7 with observed := ⟨104, 4, .completed⟩, terminalizedAt := some 7600 }
def sameSecondRefusal : RequestFact :=
  { request 12 7 with observed := ⟨112, 12, .failed⟩, terminalizedAt := some 7900 }
example : latest [finishedPredecessor, sameSecondClaim] 1 10 none = some sameSecondClaim := by decide
example : latest [sameSecondCompletion, finishedPredecessor] 1 10 none = some sameSecondCompletion := by decide
example : latest [sameSecondRefusal, sameSecondClaim] 1 10 none = some sameSecondClaim := by decide
example : (advance session [finishedPredecessor, sameSecondClaim] sameSecondClaim "next" 8).observation.bind (·.latest) =
    some sameSecondClaim.observed := by decide

def titleRequest := { request 3 99 with purpose := .titleAudit }
def accessReviewRequest := { request 4 99 with purpose := .accessReview }
example : latest [old, titleRequest] scope.node scope.session none = some old := by decide
example : latest [old, accessReviewRequest] scope.node scope.session (some scope.requester) = some old := by decide
example : advance session [old, titleRequest] titleRequest "title" 100 = session := by decide
example : observedRequest [titleRequest] titleRequest.observed = none := by decide

example : latest [newerRequest, old] 1 10 none = some newerRequest := by decide
example : latest [old, newerRequest] 1 10 none = some newerRequest := by decide
example : latest [old] 1 10 (some none) = none := by decide
example : latest [old] 9 10 none = none := by decide
example : latest [old] 1 9 none = none := by decide

def indexed := advance session [old, newerRequest] newerRequest "new" 3
example : (advance indexed [old, newerRequest] old "old" 4) = indexed := by decide
example : refresh indexed [old, newerRequest] old.observed 4 = indexed := by decide
example : refresh indexed [old, newerRequest] { newerRequest.observed with docId := 999 } 4 = indexed := by decide
example : (rename indexed (some ⟨"renamed", .user⟩) 1).observation = indexed.observation := by decide
example : observedRequest [old] newerRequest.observed = none := by decide

def completedRequest := { newerRequest with observed := { newerRequest.observed with state := .completed } }
def processingEvent := { newerRequest with observed := { newerRequest.observed with state := .processing } }
example : (refresh indexed [completedRequest] processingEvent.observed 4).observation.bind (·.latest) =
    some completedRequest.observed := by decide
example : refresh indexed [] newerRequest.observed 4 = indexed := by decide
example : refresh indexed [{ completedRequest with scope := { scope with requester := some 99 } }]
    newerRequest.observed 4 = indexed := by decide
example : refresh indexed [{ completedRequest with agent:= 99 }]
    newerRequest.observed 4 = indexed := by decide

def retryState : SessionState :=
  { sessionId := 10
    agentDid := 3
    requestIds := {1}
    latest := 1
    ctx := fun _ =>
      { state := .failed
        origin := .interactive
        admission := .released
        deadline := none
        currentTime := 3
        retryCount := 0
        maxRetries := 3 } }

example : (SessionState.retryFromRows? retryState indexed [old] 101 1 3).isSome = true := by native_decide
example : SessionState.retryFromRows? retryState indexed [old, newerRequest] 101 1 3 = none := by
  rfl
/-- A reissue names its parent by node and request id (`RequestRef`) and takes
the physical parent from the one row that lookup finds, refusing an ambiguous
lookup, so a caller cannot name another physical document for the parent; the
model refuses one. -/
theorem retry_refuses_another_physical_parent :
    SessionState.retryFromRows? retryState indexed [old] 999 1 3 = none := by rfl

def olderExistingCandidate := request 3 0
example : SessionState.retryFromRows? retryState indexed [old, olderExistingCandidate] 101 1 3 = none := by rfl

def scopedSuccessor := request 3 3
def foreignRequester := { request 4 4 with scope := { scope with requester := some 99 } }
def absentScopeSession := { session with scope := { scope with requester := none } }
def absentScopeRequest := { scopedSuccessor with scope := absentScopeSession.scope }
example : (advance indexed [old, newerRequest, scopedSuccessor, foreignRequester]
    scopedSuccessor "candidate" 4).observation.bind (·.latest) = some scopedSuccessor.observed := by decide
example : (advance absentScopeSession [absentScopeRequest, foreignRequester]
    absentScopeRequest "candidate" 4).observation.bind (·.latest) = some absentScopeRequest.observed := by decide

open SessionFork
open CanonicalOutput

/-- A stored source header carries no native request id: `AgentMessage` has no
column for it and `PERSIST_NATIVE_REQUEST_ID` keeps every writer from storing
it in `publication`. -/
def sourceMessage (id sequence : Nat) : MessageEnvelope :=
  { header :=
      { id
      , session := scope.session
      , request := some 101
      , origin := none
      , refs := [⟨100 + id, 0⟩]
      , outcome := .complete
      , role := .assistant
      , publication := .requestExecution 7 }
  , key := "origin-" ++ toString id
  , sequence
  , nativeId := some "native-provider-id"
  , nativeRequestId := none
  , blocks := [.text ⟨⟨100 + id, 0⟩, .full⟩]
  , createdAt := 5 }
def history : History :=
  { messages := [sourceMessage 1 0]
    compactions := [⟨4, scope.session, 1, 0⟩]
    closures := [⟨101, scope.session, 101⟩] }
/-- A source whose first message, at sequence 0, is a user turn, so a fork at
its first user turn cuts before every message. -/
def userTurnHistory : History :=
  { messages := [{ sourceMessage 1 0 with
      header := { (sourceMessage 1 0).header with role := .user } }]
    compactions := []
    closures := [⟨101, scope.session, 101⟩] }
def child : Scope := { scope with session := 20 }
def remap (id : Nat) := id + 1000
def childKeyPrefix := "child:"
def childKey (key : String) := childKeyPrefix ++ key
def sourceAuthorization : SessionFork.SourceAuthorization :=
  ⟨scope, history.messages.map (·.header.id), history.compactions.map (·.id),
    history.closures.map (·.id), []⟩
def wrongAgentAuthorization : SessionFork.SourceAuthorization :=
  ⟨{ scope with node := 99 }, history.messages.map (·.header.id),
    history.compactions.map (·.id), history.closures.map (·.id), []⟩

def copied := copyPrefix history child remap childKey 1
example : publish history scope child remap childKey 1 sourceAuthorization true true = some copied := by decide
example : copied.messages.map (·.header.refs) = [[⟨101, 0⟩]] := by decide
example : copied.messages.map (·.header.origin) = [some 1] := by decide
example : copied.messages.map (·.header.request) = [none] := by decide
example : copied.messages.map (·.blocks) = history.messages.map (·.blocks) := by decide
example : copied.messages.map (·.nativeId) = history.messages.map (·.nativeId) := by decide
example : copied.messages.map (·.nativeRequestId) = history.messages.map (·.nativeRequestId) := by decide
example : copied.messages.map (·.key) = ["child:origin-1"] := by decide
example : copied.compactions = [⟨1004, child.session, 1, 0⟩] := by decide
example : (retentionDependencies copied).originMessages = [1] := by decide
example : copied.closures = [⟨1101, child.session, 101⟩] := by decide
example : (retentionDependencies copied).closingRecords = [1101] := by decide
example : readsTranscript child.session copied child.session = true := by decide
example : readsTranscript scope.session copied child.session = false := by decide
example : publish { history with closures := [] } scope child remap childKey 1
    { sourceAuthorization with closureDocuments := [] } true true = none := by decide

def grandchild : Scope := { scope with session := 30 }
def regrant (id : Nat) := id + 2000
def nestedAuthorization : SessionFork.SourceAuthorization :=
  ⟨child, copied.messages.map (·.header.id), copied.compactions.map (·.id),
    copied.closures.map (·.id), []⟩
example : (publish copied child grandchild regrant childKey 1 nestedAuthorization true true).map
    (·.closures) = some [⟨3101, grandchild.session, 101⟩] := by decide
/-- A fork's child takes the fork caller's requester, and the fork refuses a
caller whose requester is not the source session's (`ForkParams` has no field
naming a requester for the child), so a child with another requester has no
production form; the model refuses it. -/
theorem fork_to_another_requester_is_refused :
    publish history scope { child with requester := none } remap childKey 1
      sourceAuthorization true true = none := by decide
example : publish history scope child remap childKey 1 sourceAuthorization false true = none := by decide
/-- `fork_in_txn` reads the whole source (requests, headers, compactions and
the segments each header resolves) inside the fork's one signed transaction,
and `commit_fork` rebuilds that transaction on a confirmed conflict, so a fork
never observes a source mixing two generations; the model refuses one. -/
theorem fork_of_incoherent_source_is_refused :
    publish history scope child remap childKey 1 sourceAuthorization true false = none := by decide
example : publish history scope child remap childKey 1 wrongAgentAuthorization true true = none := by decide
example : publish history scope { child with node := 99 } remap childKey 1 sourceAuthorization true true = none := by decide
example : (copyPrefix history child remap childKey 0) = ⟨[], [], [], []⟩ := by decide
example : publish { history with compactions := [⟨4, scope.session, 2, 0⟩] }
    scope child remap childKey 1 sourceAuthorization true true = none := by decide
/-- A fork's cut is the sequence of a source user turn or one past the last
stored message, and the compaction save owner stores only a cursor naming a
stored message (`Compaction.Cursor.namesStoredMessage`), so no source holds a
cursor beyond its messages; the model refuses a fork of one. -/
theorem fork_of_cursor_beyond_source_is_refused :
    publish { history with compactions := [⟨4, scope.session, 1, 99⟩] }
      scope child remap childKey 100 sourceAuthorization true true = none := by decide

def duplicateSequenceHistory : History :=
  { messages := [sourceMessage 1 0, sourceMessage 2 0], compactions := [] }
/-- `AgentMessage` has a unique index on `(node_did, session_id, sequence)`,
so the store holds no source with two messages at one sequence
(`single_header_transaction_matches_bulk_coordinate_validation` evidences the
refusal); the model refuses such a source. -/
theorem fork_of_duplicate_message_sequence_is_refused : publish duplicateSequenceHistory scope child remap childKey 1
    (SessionFork.SourceAuthorization.mk scope
      (duplicateSequenceHistory.messages.map (·.header.id))
      (duplicateSequenceHistory.compactions.map (·.id))
      (duplicateSequenceHistory.closures.map (·.id)) [])
    true true = none := by decide
example : publish history scope child (fun _ => 1000) childKey 1 sourceAuthorization true true = none := by decide

open ContractCases (pixel note)

def attachingMessage (id sequence : Nat) (attached : List Enrollment.AttachmentReference) :
    MessageEnvelope :=
  { sourceMessage id sequence with
    header := { (sourceMessage id sequence).header with role := .user }
    nativeId := none
    blocks := (sourceMessage id sequence).blocks ++ attached.map fun file =>
      .media { kind := .document, data := .url file.url } }

/-- The first message names one file twice and the second names it again; only the
last message names the other file. -/
def attachedFilesHistory : History :=
  { messages := [attachingMessage 1 0 [pixel, pixel], attachingMessage 2 1 [pixel],
      attachingMessage 3 2 [note]]
    compactions := []
    closures := [1, 2, 3].map fun id => ⟨100 + id, scope.session, 100 + id⟩
    files := [⟨201, scope.session, pixel.digest⟩, ⟨202, scope.session, note.digest⟩] }

/-- A message names a file its session does not hold. -/
def missingFileHistory : History :=
  { attachedFilesHistory with files := [⟨202, scope.session, note.digest⟩] }

example : attachedFilesHistory.messages.all validNativeShape = true := by native_decide
example : (copyPrefix attachedFilesHistory child remap childKey 2).files =
    [⟨1201, child.session, pixel.digest⟩] := by native_decide
example : selfContained (copyPrefix attachedFilesHistory child remap childKey 2)
    child.session = true := by native_decide
example : selfContained (copyPrefix missingFileHistory child remap childKey 2)
    child.session = false := by native_decide

def editUser (id sequence : Nat) : MessageEnvelope :=
  { sourceMessage id sequence with
    header := { (sourceMessage id sequence).header with role := .user } }

def editHistory : History :=
  { messages := [editUser 1 0, sourceMessage 2 1,
      { editUser 3 2 with blocks := [.toolResult 3 "call" none []] }, editUser 4 3]
    compactions := [] }

structure EditAnchorCase where
  name : String
  source : History
  key : String

def threeUserHistory : History :=
  { messages := [editUser 1 1, editUser 2 2, editUser 3 3]
    compactions := [] }

def contextHistory : History :=
  { messages := [editUser 1 1, { editUser 2 2 with key := "authored:9:context" }, editUser 3 3]
    compactions := [] }

example : editCut contextHistory "authored:9:context" = none := by decide
example : (retainedMessages contextHistory 3).map (·.key) = ["origin-1"] := by decide

def editAnchorCases : List EditAnchorCase :=
  [ ⟨"three_user_turns", threeUserHistory, "origin-3"⟩
  , ⟨"first_user_turn", editHistory, "origin-1"⟩
  , ⟨"later_user_turn", editHistory, "origin-4"⟩
  , ⟨"assistant_message", editHistory, "origin-2"⟩
  , ⟨"tool_result_only", editHistory, "origin-3"⟩
  , ⟨"missing_message", editHistory, "missing"⟩
  , ⟨"prefix_is_not_identity", editHistory, "origin-"⟩
  , ⟨"ambiguous_key", { editHistory with messages :=
        editHistory.messages ++ [{ editUser 5 4 with key := "origin-1" }] }, "origin-1"⟩
  , ⟨"empty_user_message", { editHistory with messages :=
        [{ editUser 1 0 with blocks := [] }] }, "origin-1"⟩
  , ⟨"runtime_context_row", contextHistory, "authored:9:context"⟩
  , ⟨"user_turn_after_runtime_context", contextHistory, "origin-3"⟩ ]

example : editCut editHistory "origin-1" = some 0 := by decide
example : editCut editHistory "origin-4" = some 3 := by decide
example : editCut editHistory "origin-3" = none := by decide

structure EditForkCase where
  name : String
  requested : EditForkBinding
  retained : ExistingEditFork

def editForkBinding : EditForkBinding := ⟨7, scope, child, "origin-4"⟩

def editForkCases : List EditForkCase :=
  [ ⟨"new_destination", editForkBinding, .missing⟩
  , ⟨"lost_reply_reuses_child", editForkBinding, .bound editForkBinding⟩
  , ⟨"preexisting_unbound_child", editForkBinding, .unbound⟩
  , ⟨"changed_native_client", { editForkBinding with client := 99 }, .bound editForkBinding⟩
  , ⟨"changed_anchor", { editForkBinding with messageKey := "origin-1" },
      .bound editForkBinding⟩
  , ⟨"changed_source", { editForkBinding with parent := { scope with session := 99 } },
      .bound editForkBinding⟩
  , ⟨"changed_child", { editForkBinding with child := { child with session := 99 } },
      .bound editForkBinding⟩
  , ⟨"foreign_requester", { editForkBinding with child := { child with requester := none } },
      .missing⟩
  , ⟨"foreign_node", { editForkBinding with child := { child with node := 99 } }, .missing⟩
  , ⟨"same_source_and_child", { editForkBinding with child := scope }, .missing⟩
  , ⟨"empty_anchor", { editForkBinding with messageKey := "" }, .missing⟩ ]

deriving instance Lean.ToJson for Scope

structure RowWire where
  purpose : String
  scope : Scope
  agent : Nat
  createdAt : Nat
  docId : Nat
  requestId : Nat
  state : RequestState
  terminalizedAt : Option Nat
  deriving Lean.ToJson

def RowWire.ofModel (r : RequestFact) : RowWire :=
  { purpose := r.purpose.toWire, scope := r.scope, agent := r.agent, createdAt := r.createdAt
    docId := r.observed.docId, requestId := r.observed.requestId, state := r.observed.state
    terminalizedAt := r.terminalizedAt }

def RowWire.toModel (r : RowWire) : RequestFact :=
  { purpose := if r.purpose == RequestPurpose.titleAudit.toWire then .titleAudit
      else if r.purpose == RequestPurpose.accessReview.toWire then .accessReview else .normal
    scope := r.scope, agent := r.agent, createdAt := r.createdAt
    observed := ⟨r.docId, r.requestId, r.state⟩, terminalizedAt := r.terminalizedAt }

structure RetryInput where
  name : String
  rows : List RowWire
  parentDoc : Nat
  failedId : Nat
  newId : Nat
  deriving Lean.ToJson

structure RetryRequestWire where
  requestId : Nat
  state : RequestState
  origin : ExecutionOrigin
  retryCount : Nat
  retryParent : Option Nat
  deriving Lean.ToJson

structure RetryStateWire where
  sessionId : Nat
  agent : Nat
  latest : Nat
  requests : List RetryRequestWire
  deriving Lean.ToJson

/-- The stored request rows of the failed parent and its successor. -/
def RetryStateWire.ofModel (failedId newId : Nat) (s : SessionState) : RetryStateWire :=
  { sessionId := s.sessionId, agent := s.agentDid, latest := s.latest
    requests := ([failedId, newId].filter fun id => decide (id ∈ s.requestIds)).map fun id =>
      let r := s.ctx id
      { requestId := id, state := r.state, origin := r.origin, retryCount := r.retryCount
        retryParent := if id = newId then some failedId else none } }

def sameSecondEarlierTerminal : RequestFact :=
  { request 2 2 with observed := ⟨102, 2, .completed⟩, terminalizedAt := some 2100 }
def sameSecondFailedAfterPredecessor : RequestFact :=
  { old with terminalizedAt := some 2600 }
def sameSecondLiveSmallerId : RequestFact :=
  { request 0 2 with observed := ⟨100, 0, .claimed⟩ }

example : SessionState.retryFromRows? retryState indexed [old, sameSecondLiveSmallerId] 101 1 3 = none := by
  rfl
example : (SessionState.retryFromRows? retryState indexed
    [sameSecondEarlierTerminal, sameSecondFailedAfterPredecessor] 101 1 3).isSome = true := by
  native_decide

/-- A retry rechecks the session's stored request rows: the parent must be the
session's newest row and the successor's id unused; the successor is stored
pending, linked to its parent with the next retry count, and becomes the
session's newest row. The session is `indexed` and the retry state
`retryState`. -/
@[conformance_family]
def retry : Family RetryInput (Option RetryStateWire) where
  inputs :=
    [ ("exact_parent", [old]), ("newer_authoritative_row", [old, newerRequest])
    , ("existing_candidate_missing_from_auxiliary_projection", [old, olderExistingCandidate])
    , ("same_second_live_blocks_retry", [old, sameSecondLiveSmallerId])
    , ("same_second_earlier_terminal_allows_retry",
        [sameSecondEarlierTerminal, sameSecondFailedAfterPredecessor])
    ].map fun (name, rows) =>
      { name, rows := rows.map RowWire.ofModel, parentDoc := old.observed.docId
        failedId := 1, newId := 3 }
  model := fun i =>
    (SessionState.retryFromRows? retryState indexed (i.rows.map RowWire.toModel) i.parentDoc
      i.failedId i.newId).map (RetryStateWire.ofModel i.failedId i.newId)

end Conformance.SessionDocuments
