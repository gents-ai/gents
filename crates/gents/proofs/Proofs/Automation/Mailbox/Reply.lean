import Proofs.Automation.Mailbox.State

namespace Mailbox

/-- Requester is the mailbox item's immutable recipient, separate from the
authenticated reply signer. Native ACP authorizes the acting signer. An unbound
envelope starts a new client-owned session; a bound envelope retains its
original session scope. -/
structure ReplyEvidence where
  requestDocId : String
  sourceDocId : String
  requesterDid : String
  signerDid : String
  nodeDid : String
  agentDid : String
  sessionId : String
  authenticated : Bool
  replyAuthorized : Bool
  interactive : Bool
  deriving DecidableEq, Repr

structure ReplyEnvelope where
  docId : String
  handling : Handling
  targetNodeDid : String
  agentDid : String
  sessionId : Option String
  deadlineValid : Bool
  questionCurrent : Bool := true
  deriving DecidableEq, Repr

def replyMatches (item : Item) (envelope : ReplyEnvelope) (reply : ReplyEvidence) : Prop :=
  envelope.handling = .startRequest ∧ reply.authenticated = true ∧ reply.interactive = true ∧
  (answerAllowed item.answerScope reply.signerDid reply.requesterDid reply.replyAuthorized = true ∨
    (item.status = .acted ∧ item.resolvedDocId = reply.requestDocId)) ∧
  (envelope.questionCurrent = true ∨
    (item.status = .acted ∧ item.resolvedDocId = reply.requestDocId)) ∧
  (envelope.deadlineValid = true ∨
    (item.status = .acted ∧ item.resolvedDocId = reply.requestDocId)) ∧
  reply.requestDocId ≠ "" ∧ reply.requesterDid ≠ "" ∧ reply.signerDid ≠ "" ∧
  reply.nodeDid = envelope.targetNodeDid ∧
  envelope.agentDid ≠ "" ∧ reply.agentDid = envelope.agentDid ∧
  (envelope.sessionId = none ∨ envelope.sessionId = some reply.sessionId) ∧
  envelope.docId ≠ "" ∧ reply.sourceDocId = envelope.docId ∧ reply.nodeDid ≠ ""

instance (item : Item) (envelope : ReplyEnvelope) (reply : ReplyEvidence) :
    Decidable (replyMatches item envelope reply) := by
  unfold replyMatches
  infer_instance

def claimReply? (item : Item) (envelope : ReplyEnvelope) (reply : ReplyEvidence) : Option Item :=
  if replyMatches item envelope reply then
    match item.status with
    | .open => some { item with status := .acted, resolvedDocId := reply.requestDocId, respondedBy := some reply.signerDid }
    | .acted => if item.resolvedDocId = reply.requestDocId then some item else none
    | .dismissed | .expired => none
  else none

theorem reply_claim_requires_admission (item post : Item) (envelope : ReplyEnvelope)
    (reply : ReplyEvidence)
    (h : claimReply? item envelope reply = some post) :
    replyMatches item envelope reply := by
  unfold claimReply? at h
  split at h
  · assumption
  · simp at h

theorem open_reply_claim_records_receipt (item : Item) (envelope : ReplyEnvelope)
    (reply : ReplyEvidence) (hopen : item.status = .open)
    (hmatch : replyMatches item envelope reply) :
    claimReply? item envelope reply =
      some { item with status := .acted, resolvedDocId := reply.requestDocId, respondedBy := some reply.signerDid } := by
  simp [claimReply?, hmatch, hopen]

theorem requester_only_refuses_another_signer (signer requester : String)
    (h : signer ≠ requester) :
    answerAllowed .requester_only signer requester true = false := by
  simp [answerAllowed, h]

theorem session_replier_requires_native_reply_authority (signer requester : String) :
    answerAllowed .session_repliers signer requester false = false := by
  simp [answerAllowed]

theorem same_reply_claim_is_idempotent (item : Item) (envelope : ReplyEnvelope)
    (reply : ReplyEvidence) (hacted : item.status = .acted)
    (hreceipt : item.resolvedDocId = reply.requestDocId)
    (hmatch : replyMatches item envelope reply) :
    claimReply? item envelope reply = some item := by
  simp [claimReply?, hmatch, hacted, hreceipt]

theorem dismissed_reply_is_rejected (item : Item) (envelope : ReplyEnvelope)
    (reply : ReplyEvidence) (h : item.status = .dismissed ∨ item.status = .expired) :
    claimReply? item envelope reply = none := by
  rcases h with h | h <;> simp [claimReply?, h]

theorem consumed_reply_rejects_another_request (item : Item) (envelope : ReplyEnvelope)
    (reply : ReplyEvidence) (hacted : item.status = .acted)
    (hdifferent : item.resolvedDocId ≠ reply.requestDocId) :
    claimReply? item envelope reply = none := by
  simp [claimReply?, hacted, hdifferent]

theorem reply_claim_preserves_identity (item post : Item) (envelope : ReplyEnvelope)
    (reply : ReplyEvidence)
    (h : claimReply? item envelope reply = some post) :
    post.identity = item.identity := by
  unfold claimReply? at h
  split at h
  · cases hs : item.status <;> simp [hs] at h
    · cases h; rfl
    · rcases h with ⟨_, rfl⟩
      rfl
  · simp at h

/-- Confirmation is the runtime's reply to the answer's send (Lean
`ClientOptimisticSend`): the runtime holds the request. The observation is a
native read of the exact item; filtered-list absence supplies no observation.
The cache belongs to the acting client; an observed item's requester records
session provenance and may name another user or the agent that created the
session. -/
structure AnswerCacheBinding where
  client : String
  node : String
  agent : String
  session : String
  item : String
  sourceItem : String
  confirmed : Bool
  deriving DecidableEq, Repr

structure AnswerCacheObservation where
  requester : String
  node : String
  agent : String
  session : String
  item : String
  kind : Kind
  handling : Handling
  status : Status
  deriving DecidableEq, Repr

def mayRetireAnswerCache (binding : AnswerCacheBinding)
    (observation : Option AnswerCacheObservation) (currentClient : String) : Bool :=
  binding.confirmed && currentClient == binding.client &&
    binding.sourceItem == binding.item &&
    [binding.client, binding.node, binding.agent, binding.session, binding.item].all (· != "") &&
    match observation with
    | none => false
    | some observed =>
        observed.node == binding.node &&
        observed.agent == binding.agent && observed.session == binding.session &&
        observed.item == binding.item && observed.kind == .ask &&
        observed.handling == .startRequest && observed.status.terminal

theorem retirement_requires_confirmation
    (binding : AnswerCacheBinding) (observation : Option AnswerCacheObservation)
    (currentClient : String)
    (h : mayRetireAnswerCache binding observation currentClient = true) :
    binding.confirmed = true := by
  simp only [mayRetireAnswerCache, Bool.and_eq_true] at h
  aesop

theorem missing_item_cannot_retire_answer (binding : AnswerCacheBinding)
    (currentClient : String) :
    mayRetireAnswerCache binding none currentClient = false := by
  simp [mayRetireAnswerCache]


end Mailbox
