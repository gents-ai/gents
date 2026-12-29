import Proofs.Store.StoreHandoff
import Proofs.Store.Identity.Household
import Proofs.Store.Identity.ClientDelegation
import Proofs.Clients.ClientShell.ObservationOrdering

namespace ClientRuntimeAccess

open Identity.Household Identity.ClientDelegation

/-- The node's answer to a retained access request. -/
inductive AccessRequestState where
  | pending | approved | rejected | revoked
  deriving DecidableEq, Repr

/-- `rejected` is a request the node declined before it ever admitted this
client; `revoked` is access withdrawn after it. Both wait for a new request. -/
inductive Phase where
  | disconnected | requesting | connected | unreachable | rejected | revoked
  deriving DecidableEq, Repr

structure Client where
  did : String
  runtime : Runtime
  phase : Phase := .disconnected
  queued : List String := []
  deriving BEq, DecidableEq, Repr

/-- Runtime access is the Household Node relationship. There are no client
peer, enrollment, replicated route or local-journal grants in this decision. -/
def admitted (state : Identity.Household.State) (client : Client)
    (delegation : Delegation) (now : Nat) (nativeRead : Bool) : Bool :=
  nativeRead && authenticates client.did client.runtime now delegation &&
    allowed 5 state client.did "nodes" client.runtime.node "read"

def administrator (client : Client) : Relation :=
  ⟨"nodes", client.runtime.node, "administrator", .actor client.did⟩

/-- The runtime applies the authenticated approver's ordinary ACP operation.
The client request itself cannot write this relation or borrow the runtime key. -/
def approve (state : Identity.Household.State) (approver : String) (client : Client) :
    Identity.Household.State :=
  apply state (.grantAs approver (administrator client))

def revoke (state : Identity.Household.State) (approver : String) (client : Client) :
    Identity.Household.State :=
  apply state (.revokeAs approver (administrator client))

/-- Asking again is local intent, not an access grant. Retained submissions
keep their identity and order through denial, revocation and a new request. -/
def request (client : Client) : Client := { client with phase := .requesting }

/-- An authenticated response is an observation. Every subsequent runtime
operation still checks current ACP; a connected badge is never authority.
`answer` is the node's answer to the retained request, when the client has one:
an unadmitted client the node declined is `rejected`, not still requesting,
and access withdrawn after it was held stays `revoked`. -/
def observe (state : Identity.Household.State) (client : Client)
    (delegation : Delegation) (now : Nat) (nativeRead reachable : Bool)
    (answer : Option AccessRequestState) : Client :=
  { client with phase :=
      if !reachable then .unreachable
      else if admitted state client delegation now nativeRead then .connected
      else if client.phase == .connected || client.phase == .revoked ||
          answer == some .revoked then .revoked
      else if answer == some .rejected || (client.phase == .rejected && answer == none) then
        .rejected
      else .requesting }

open RuntimeConnectionObservation (Status) in
/-- Whether the client asks the node about its retained request again. It is
level-triggered: the saved answer is checked against the settled connection,
not only when the connection changes, since a waiting client is refused before
and after the node declines it. A recheck is due while the saved answer does
not account for the settled status: no answer or a pending one, or an approval
the node now refuses. A declined or revoked request is settled until the client
asks again; a connection that has not settled says nothing yet. -/
def recheckDue (hasRequest : Bool) (saved : Option AccessRequestState)
    (status : Option Status) : Bool :=
  hasRequest && match status, saved with
    | some .connected, none | some .connected, some .pending => true
    | some .refused, none | some .refused, some .pending
    | some .refused, some .approved => true
    | _, _ => false

/-- What a client shows for its retained request: `connected` outranks every
saved answer, as admission outranks it in `observe`; otherwise the saved
answer speaks, and an approval the node still refuses is `refused`. -/
inductive Standing where
  | waiting | approved | connected | declined | revoked | refused
  deriving DecidableEq, Repr

open RuntimeConnectionObservation (Status) in
def standing (saved : Option AccessRequestState) (status : Option Status) : Standing :=
  match status, saved with
  | some .connected, _ => .connected
  | _, some .rejected => .declined
  | _, some .revoked => .revoked
  | some .refused, some .approved => .refused
  | _, some .approved => .approved
  | _, _ => .waiting

/-- On the Nodes page a retained request can stand in for the connection
row. Checking that node's observer is not asking for access again: a pending
request can coexist with an earlier grant, and a refused connection is not a
rejection of that request. A node with no endpoint has nothing to retry. -/
inductive RequestAction where
  | checkConnection | requestAgain | none
  deriving DecidableEq, Repr

open RuntimeConnectionObservation (Status presentation) in
def requestAction (saved : Option AccessRequestState) (status : Option Status) : RequestAction :=
  match standing saved status, (presentation status).2 with
  | .connected, _ => .none
  | .declined, _ | .revoked, _ | .refused, _ => .requestAgain
  | _, .noEndpoint => .none
  | _, _ => .checkConnection

open RuntimeConnectionObservation (Status) in
theorem pending_checks_the_observer_not_the_request (status : Option Status) :
    requestAction (some .pending) status ≠ .requestAgain ∧
    (requestAction (some .pending) status = .checkConnection ↔
      status ≠ some .connected ∧ status ≠ some .noEndpoint) := by
  rcases status with _ | _ | _ | _ | _ | _ <;> decide

open RuntimeConnectionObservation (Status) in
theorem only_connected_replaces_the_request (saved : Option AccessRequestState)
    (status : Option Status) :
    (standing saved status = .connected ↔ status = some .connected) ∧
    requestAction saved (some .connected) = .none := by
  rcases saved with _ | _ | _ | _ | _ <;> rcases status with _ | _ | _ | _ | _ | _ <;> decide

open RuntimeConnectionObservation (Status) in
theorem approval_needs_a_new_request_only_on_refusal (status : Option Status) :
    (requestAction (some .approved) status = .requestAgain ↔ status = some .refused) ∧
    (requestAction (some .approved) status = .checkConnection ↔
      status ≠ some .connected ∧ status ≠ some .refused ∧ status ≠ some .noEndpoint) := by
  rcases status with _ | _ | _ | _ | _ | _ <;> decide

open RuntimeConnectionObservation (Status) in
theorem a_check_does_not_replace_decline_or_withdrawal (status : Option Status)
    (notReady : status ≠ some .connected) :
    requestAction (some .rejected) status = .requestAgain ∧
    requestAction (some .revoked) status = .requestAgain := by
  rcases status with _ | _ | _ | _ | _ | _ <;> first | decide | contradiction

/-- A Nodes operation occupies its node until completion, not just until
its row disappears. In particular, removal cannot race a new request's
address lookup and then be undone by the request saving the connection.
Only the originating request and action show progress or failure. -/
inductive RowOperation where
  | idle | busy | blocked | failed
  deriving DecidableEq, Repr

def rowOperation (running sameIntent failed : Bool) : RowOperation :=
  if running then if sameIntent then .busy else .blocked
  else if sameIntent && failed then .failed else .idle

theorem operation_excludes_same_node_until_completion (sameIntent failed : Bool) :
    rowOperation true sameIntent failed ≠ .idle ∧
    rowOperation true sameIntent failed ≠ .failed := by
  cases sameIntent <;> simp [rowOperation]

theorem another_intent_never_inherits_progress_or_failure (running failed : Bool) :
    rowOperation running false failed = if running then .blocked else .idle := by
  cases running <;> rfl

theorem matching_failure_is_visible_on_return : rowOperation false true true = .failed := rfl

theorem request_preserves_client_binding (client : Client) :
    (request client).did = client.did ∧
    (request client).runtime = client.runtime ∧
    (request client).queued = client.queued := by simp [request]

theorem observation_preserves_client_binding (state : Identity.Household.State)
    (client : Client) (delegation : Delegation) (now : Nat) (nativeRead reachable : Bool)
    (answer : Option AccessRequestState) :
    (observe state client delegation now nativeRead reachable answer).did = client.did ∧
    (observe state client delegation now nativeRead reachable answer).runtime = client.runtime ∧
    (observe state client delegation now nativeRead reachable answer).queued = client.queued := by
  simp [observe]

theorem requesting_does_not_grant (state : Identity.Household.State) (client : Client)
    (delegation : Delegation) (now : Nat) (nativeRead : Bool) :
    admitted state (request client) delegation now nativeRead = admitted state client delegation now nativeRead := rfl

theorem observation_does_not_grant (state : Identity.Household.State) (client : Client)
    (delegation : Delegation) (now : Nat) (nativeRead reachable : Bool)
    (answer : Option AccessRequestState) :
    admitted state (observe state client delegation now nativeRead reachable answer) delegation
      now nativeRead = admitted state client delegation now nativeRead := rfl

def initial : Identity.Household.State :=
  { objects := [⟨"nodes", "runtime", "owner"⟩,
      ⟨"nodes", "other-runtime", "other-owner"⟩], relations := [], enrolled := [] }

def desktop : Client :=
  { did := "client", runtime := ⟨"runtime", "worker", 1⟩,
    queued := ["chat", "goal"] }

def signed : Delegation := ⟨"client", "worker", 1, 20, true⟩

theorem valid_delegation_is_not_a_grant : admitted initial desktop signed 10 true = false := by
  native_decide

theorem client_cannot_approve_itself :
    admitted (approve initial desktop.did desktop) desktop signed 10 true = false := by native_decide

theorem approval_uses_existing_node_authority :
    admitted (approve initial "owner" desktop) desktop signed 10 true = true := by native_decide

theorem approval_does_not_reach_another_runtime :
    admitted (approve initial "owner" desktop)
      { desktop with runtime := ⟨"other-runtime", "worker", 1⟩ } signed 10 true = false := by
  native_decide

theorem revoked_client_can_ask_but_cannot_restore_its_grant :
    let granted := approve initial "owner" desktop
    let connected := observe granted desktop signed 10 true true (some .approved)
    let withdrawn := revoke granted "owner" desktop
    let refused := observe withdrawn connected signed 10 true true none
    refused.phase = .revoked ∧ refused.queued = desktop.queued ∧
      admitted withdrawn (request refused) signed 10 true = false ∧
      admitted (approve withdrawn "owner" (request refused)) (request refused) signed 10 true = true := by
  native_decide

theorem unreachable_runtime_keeps_queued_intents :
    let pending := observe initial desktop signed 10 true false (some .pending)
    pending.phase = .unreachable ∧ pending.queued = desktop.queued ∧
      (request pending).queued = desktop.queued := by native_decide

inductive AccessDecision where
  | approve | reject | revoke
  deriving BEq, DecidableEq, Repr

inductive RequestAdmission where
  | accepted | refused | expired
  deriving BEq, DecidableEq, Repr

/-- A signed request authenticates its exact caller, runtime and immutable
intent. A settled retained request or an expired retained pending request whose
enrollment grant receipt is already recorded remains observable after its
signing window ends; an ungranted expired retained pending request can no
longer be approved and returns `expired` (retiring it from the retained set) so
the client renews with a fresh signed request. Only a verified, unretained or
ungranted-expired-pending request whose valid window has expired permits
renewal; neither that response nor renewal grants access. -/
def admitRequest (callerMatches nodeMatches signatureVerified retainedExists
    retainedSame retainedPending retainedGranted fresh expired : Bool) : RequestAdmission :=
  if !callerMatches || !nodeMatches || !signatureVerified then .refused
  else if retainedExists then
    if !retainedSame then .refused
    else if retainedPending && !retainedGranted && expired then .expired
    else .accepted
  else if fresh then .accepted
  else if expired then .expired
  else .refused

theorem expired_unretained_request_can_be_renewed :
    admitRequest true true true false false false false false true = .expired := rfl

theorem retained_settled_request_is_observed_after_expiry :
    admitRequest true true true true true false false false true = .accepted := rfl

theorem expired_retained_pending_request_can_be_renewed :
    admitRequest true true true true true true false false true = .expired := rfl

theorem expired_retained_granted_pending_request_stays_observable :
    admitRequest true true true true true true true false true = .accepted := rfl

theorem another_caller_cannot_renew
    (node signature retained same pending granted fresh expired : Bool) :
    admitRequest false node signature retained same pending granted fresh expired = .refused := by
  simp [admitRequest]

theorem changed_retained_intent_cannot_renew (pending granted fresh expired : Bool) :
    admitRequest true true true true false pending granted fresh expired = .refused := by
  cases pending <;> cases granted <;> rfl

/-- The native grant owner records provenance before granting OperatorUser
and Node administration. A decision reports success only after those owners
complete; no request status itself grants authority. Approving a pending
request requires the request's signing window to still be fresh unless its
enrollment grant receipt was already recorded (allowing an interrupted
settlement to finish after expiry); rejected or revoked identities require a
new request, never a replay of the old request. -/
def settleRequest (before : AccessRequestState) (decision : AccessDecision)
    (requestFresh grantRecorded nativeAuthority effectsComplete : Bool) : AccessRequestState :=
  if !nativeAuthority || !effectsComplete then before
  else match before, decision with
    | .pending, .approve => if requestFresh || grantRecorded then .approved else .pending
    | .pending, .reject => .rejected
    | .pending, .revoke => .revoked
    | .approved, .revoke => .revoked
    | state, _ => state

/-- When a node settles a state transition on one request for a client
(`targetChanged = true`), every other pending request for that same client is
denied (`rejected`) so stale retries cannot stay pending behind a settled
decision (matching `DeviceAccess.settledState`). Idempotent replay of an
already-settled decision (`targetChanged = false`) leaves all siblings
untouched; rejecting one request settles only expired siblings. -/
def settleSibling (siblingState : AccessRequestState)
    (targetChanged sameClient differentRequest : Bool) (decision : AccessDecision)
    (siblingFresh : Bool) : AccessRequestState :=
  if !targetChanged || !sameClient || !differentRequest || siblingState != .pending then
    siblingState
  else match decision with
    | .approve | .revoke => .rejected
    | .reject => if siblingFresh then .pending else .rejected

/-- When a client submits a new fresh request, any earlier pending request for
the same client on the same node without a live enrollment grant receipt is
superseded to `rejected`, so retries do not accumulate pending rows. -/
def supersedeOnNewRequest (existingState : AccessRequestState)
    (sameClient differentRequest hasLiveGrant : Bool) : AccessRequestState :=
  if sameClient && differentRequest && existingState == .pending && !hasLiveGrant then .rejected
  else existingState

/-- A pending request whose signing window has elapsed can no longer be
approved unless an enrollment grant receipt is already recorded for it, so
operator listings omit ungranted expired pending requests while keeping settled
requests and partially-approved requests visible for completion or revocation. -/
def listedRequest (state : AccessRequestState) (fresh grantRecorded : Bool) : Bool :=
  state != .pending || fresh || grantRecorded

def requestStateToken : AccessRequestState → String
  | .pending => "pending" | .approved => "approved"
  | .rejected => "rejected" | .revoked => "revoked"

theorem expired_pending_request_cannot_be_approved (nativeAuthority effectsComplete : Bool) :
    settleRequest .pending .approve false false nativeAuthority effectsComplete = .pending := by
  cases nativeAuthority <;> cases effectsComplete <;> rfl

theorem partial_approval_can_finish_after_expiry :
    settleRequest .pending .approve false true true true = .approved := rfl

theorem replay_leaves_siblings_untouched (siblingState : AccessRequestState)
    (sameClient differentRequest : Bool) (decision : AccessDecision) (siblingFresh : Bool) :
    settleSibling siblingState false sameClient differentRequest decision siblingFresh =
      siblingState := by
  simp [settleSibling]

theorem approval_settles_pending_siblings (siblingFresh : Bool) :
    settleSibling .pending true true true .approve siblingFresh = .rejected := rfl

theorem revocation_denies_pending_siblings (siblingFresh : Bool) :
    settleSibling .pending true true true .revoke siblingFresh = .rejected := rfl

theorem decision_leaves_other_clients_untouched (siblingState : AccessRequestState)
    (targetChanged differentRequest : Bool) (decision : AccessDecision) (siblingFresh : Bool) :
    settleSibling siblingState targetChanged false differentRequest decision siblingFresh =
      siblingState := by
  cases targetChanged <;> simp [settleSibling]

theorem new_request_supersedes_ungranted_prior_pending :
    supersedeOnNewRequest .pending true true false = .rejected := rfl

theorem new_request_preserves_granted_prior_pending :
    supersedeOnNewRequest .pending true true true = .pending := rfl

theorem expired_pending_request_is_not_listed :
    listedRequest .pending false false = false := rfl

theorem expired_partial_approval_remains_listed :
    listedRequest .pending false true = true := rfl

theorem replay_cannot_restore_revoked_access (decision : AccessDecision)
    (fresh grantRecorded authority completed : Bool) :
    settleRequest .revoked decision fresh grantRecorded authority completed = .revoked := by
  cases decision <;> simp [settleRequest]

theorem failed_effects_never_report_approval (state : AccessRequestState)
    (decision : AccessDecision) (fresh grantRecorded authority : Bool) :
    settleRequest state decision fresh grantRecorded authority false = state := by
  simp [settleRequest]

open RuntimeConnectionObservation (Status) in
/-- A client waiting on a node it has never connected to asks again while it
is refused, and the node's denial moves it out of waiting. -/
theorem denied_request_leaves_waiting (state : Identity.Household.State)
    (client : Client) (delegation : Delegation) (now : Nat) (nativeRead : Bool)
    (waiting : client.phase = .requesting)
    (refused : admitted state client delegation now nativeRead = false) :
    recheckDue true (some .pending) (some Status.refused) = true ∧
    (observe state client delegation now nativeRead true
      (some (settleRequest .pending .reject true false true true))).phase = .rejected := by
  simp [recheckDue, observe, settleRequest, waiting, refused]

/-- A declined client holds no access: an observation that shows it
declined never found it admitted. -/
theorem rejected_never_admits (state : Identity.Household.State) (client : Client)
    (delegation : Delegation) (now : Nat) (nativeRead reachable : Bool)
    (answer : Option AccessRequestState) :
    (observe state client delegation now nativeRead reachable answer).phase = .rejected →
      admitted state client delegation now nativeRead = false := by
  cases reachable <;> cases h : admitted state client delegation now nativeRead <;>
    simp [observe, h]

theorem connected_iff_reachable_and_admitted (state : Identity.Household.State)
    (client : Client) (delegation : Delegation) (now : Nat) (nativeRead reachable : Bool)
    (answer : Option AccessRequestState) :
    (observe state client delegation now nativeRead reachable answer).phase = .connected ↔
      reachable = true ∧ admitted state client delegation now nativeRead = true := by
  cases reachable <;> cases h : admitted state client delegation now nativeRead <;>
    simp [observe, h]
  split_ifs <;> simp

/-- Withdrawn access and a declined request stay apart: a client that held
access, or was revoked, is never shown declined, and a client that never
connected is never shown revoked because its request was declined. -/
theorem rejected_and_revoked_stay_distinct (state : Identity.Household.State)
    (client : Client) (delegation : Delegation) (now : Nat) (nativeRead reachable : Bool)
    (answer : Option AccessRequestState) :
    ((client.phase = .connected ∨ client.phase = .revoked) →
      (observe state client delegation now nativeRead reachable answer).phase ≠ .rejected) ∧
    (client.phase ≠ .connected → client.phase ≠ .revoked →
      (observe state client delegation now nativeRead reachable (some .rejected)).phase ≠
        .revoked) := by
  constructor
  · intro held
    rcases held with held | held <;> cases reachable <;>
      cases h : admitted state client delegation now nativeRead <;> simp [observe, held, h]
  · intro never notRevoked
    cases reachable <;> cases h : admitted state client delegation now nativeRead <;>
      simp [observe, never, notRevoked, h]

open RuntimeConnectionObservation (Status) in
/-- While the node refuses a client, every retained request it has not
declined or revoked is asked about again: the recheck does not depend on the
connection changing. -/
theorem refused_undecided_request_is_due (saved : Option AccessRequestState)
    (notRejected : saved ≠ some .rejected) (notRevoked : saved ≠ some .revoked) :
    recheckDue true saved (some Status.refused) = true := by
  rcases saved with _ | _ | _ | _ | _ <;> simp_all [recheckDue]

open RuntimeConnectionObservation (Status) in
/-- A connection that has not settled says nothing about the request: no
status yet, connecting, disconnected or without an endpoint is never due. -/
theorem unsettled_connection_is_never_due (hasRequest : Bool)
    (saved : Option AccessRequestState) (status : Option Status)
    (notConnected : status ≠ some .connected) (notRefused : status ≠ some .refused) :
    recheckDue hasRequest saved status = false := by
  rcases status with _ | _ | _ | _ | _ | _ <;> rcases saved with _ | _ | _ | _ | _ <;>
    cases hasRequest <;> simp_all [recheckDue]

open RuntimeConnectionObservation (Status) in
/-- A declined or revoked request is not asked about again until the client
asks again; nor is anything without a retained request. -/
theorem decided_request_is_not_polled (status : Option Status) (hasRequest : Bool) :
    recheckDue hasRequest (some .rejected) status = false ∧
    recheckDue hasRequest (some .revoked) status = false ∧
    recheckDue false (some .pending) status = false := by
  cases hasRequest <;> rcases status with _ | ⟨⟩ <;> simp [recheckDue]

/-- Asking again after a denial is local intent: it waits again, grants
nothing, and a later owner approval admits it. -/
theorem rejected_client_can_ask_again :
    let declined := observe initial desktop signed 10 true true
      (some (settleRequest .pending .reject true false true true))
    declined.phase = .rejected ∧
      (request declined).phase = .requesting ∧
      admitted initial (request declined) signed 10 true = false ∧
      admitted (approve initial "owner" (request declined)) (request declined) signed 10 true =
        true ∧
      (observe (approve initial "owner" (request declined)) (request declined) signed 10 true true
        (some .approved)).phase = .connected := by
  native_decide

open RuntimeConnectionObservation (Status) in
/-- What the client shows agrees with its phase, for every answer: a reachable,
unadmitted client that has neither held access nor been declined is shown
declined exactly when the node declined it, and revoked exactly when the node
revoked it. -/
theorem standing_matches_phase (state : Identity.Household.State)
    (client : Client) (delegation : Delegation) (now : Nat) (nativeRead : Bool)
    (answer : Option AccessRequestState)
    (neverHeld : client.phase ≠ .connected) (notRevoked : client.phase ≠ .revoked)
    (notDeclined : client.phase ≠ .rejected)
    (refused : admitted state client delegation now nativeRead = false) :
    ((observe state client delegation now nativeRead true answer).phase = .rejected ↔
      standing answer (some Status.refused) = .declined) ∧
    ((observe state client delegation now nativeRead true answer).phase = .revoked ↔
      standing answer (some Status.refused) = .revoked) := by
  rcases answer with _ | _ | _ | _ | _ <;>
    simp [observe, standing, neverHeld, notRevoked, notDeclined, refused]

/-- A failed public readiness probe is inconclusive. When the store belongs
to a serving runtime, use the recorded endpoint with the home's Node binding.
The signed endpoint checks that binding before any document access. -/
def useRecorded (recorded ready held : Bool) : Bool :=
  let observation := if held then StoreHandoff.Observation.held .runtime false else .free
  recorded && (ready || StoreHandoff.decide observation == .refuse)

theorem held_store_uses_recorded_endpoint (ready : Bool) :
    useRecorded true ready true = true := by cases ready <;> rfl

end ClientRuntimeAccess
