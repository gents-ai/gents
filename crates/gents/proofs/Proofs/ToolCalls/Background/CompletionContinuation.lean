import Proofs.Inference.InferenceCall.UsageRefusal
import Proofs.Session.SessionQueue.Properties.Executable
import Proofs.Session.AgentSession
import Proofs.Session.Request.State
import Proofs.Session.ToolExecution.State
import Proofs.Session.Transcript.State

/-!
# Background Completion Continuation

The bridge and tool-call models terminalize work, the transcript model appends
messages, and the session model coalesces and claims wake requests. This module
composes those seams into the model-facing background-completion contract:

1. an assistant wait header and pending call are durably published before dispatch;
2. only a terminal parent-visible tool may produce a completion notification;
3. the notification is appended after the reserved assistant row;
4. a coalesced wake is enqueued only after that append exists, whether or not
   the session has a Goal; and
5. when that wake is claimed, the continuation still carries the transcript
   containing both rows in the correct order.

Native background processes and `agent_new`/`agent_message` rows converge
on a terminal `ToolCallState`, so they share this continuation model.
-/

namespace BackgroundCompletion

open ToolExecution

/-- One parent-visible terminal completion and the wake row it owes. -/
structure TerminalCompletion where
  toolState : ToolCallState
  notificationMessageId : Transcript.MessageId
  wake : SessionQueue.QueueEntry
  deriving Repr

/-- Evidence that the terminal completion has become a durable user-role
message in the parent transcript. The exact append shape makes ordering
explicit: later stages can only be constructed from this value. -/
structure NotifiedCompletion where
  completion : TerminalCompletion
  preTranscript : Transcript.TranscriptState
  transcript : Transcript.TranscriptState
  terminal : isTerminal completion.toolState
  /-- Fresh publication retains the executable append equation. Recovery may
  instead observe the exact immutable row in a transcript that has since
  advanced; in that case `freshAppend` is false and `durable` is authoritative. -/
  freshAppend : Bool
  appended : freshAppend = true →
    transcript = preTranscript.appendUserMessage
      completion.notificationMessageId Transcript.MessageKind.ordinary
  durable : ∃ row,
    row ∈ transcript.messages ∧
    row.messageId = completion.notificationMessageId ∧
    row.sessionId = transcript.sessionId ∧
    row.role = Transcript.MessageRole.user ∧
    row.kind = Transcript.MessageKind.ordinary

/-- Append the model-visible notification. Live work cannot enter this stage. -/
def appendNotification?
    (completion : TerminalCompletion)
    (pre : Transcript.TranscriptState) :
    Option NotifiedCompletion :=
  if h_terminal : isTerminal completion.toolState then
    some
      { completion := completion
      , preTranscript := pre
      , transcript :=
          pre.appendUserMessage
            completion.notificationMessageId
            Transcript.MessageKind.ordinary
      , terminal := h_terminal
      , freshAppend := true
      , appended := fun _ => rfl
      , durable := by
          refine ⟨{ messageId := completion.notificationMessageId
                    , sessionId := pre.sessionId
                    , sequence := pre.nextSeq
                    , role := .user
                    , kind := .ordinary }, ?_, rfl, rfl, rfl, rfl⟩
          simp [Transcript.TranscriptState.appendUserMessage]
      }
  else
    none

/-- Evidence that the canonical wake was enqueued after notification
persistence. The queue transition is the executable session semantics, not a
hand-written post-state. -/
structure QueuedCompletion where
  notified : NotifiedCompletion
  preQueue : SessionQueue.SessionQueueState
  queue : SessionQueue.SessionQueueState
  sameSession : preQueue.sessionId = notified.transcript.sessionId
  wakeKey : SessionQueue.QueueKey
  wakeWellFormed :
    notified.completion.wake.source = .backgroundCompletion ∧
    notified.completion.wake.coalesceWellFormed wakeKey
  wakeKeyMissing :
    SessionQueue.containsCoalescedQueueKey
      preQueue.pending
      SessionQueue.QueueSource.backgroundCompletion
      wakeKey = false
  enqueued : SessionQueue.step? preQueue
    (.coalescePending notified.completion.wake) = some queue

/-- Enqueue the first coalesced completion wake for this parent session.
Subsequent terminal completions reuse the session queue's separately-proved
coalescing path while each still gets its own transcript notification.
Goal presence is deliberately not an input. Jack's decision (2026-09-24, wake
ownership): Goals and background wakes are independent, so no Goal,
whatever its status (including paused and complete), suppresses the
background-completion wake. A terminal background completion always appends
its notification and enqueues this coalesced wake. -/
def enqueueWake?
    (notified : NotifiedCompletion)
    (pre : SessionQueue.SessionQueueState) :
    Option QueuedCompletion :=
  let key := notified.completion.wake.queueKey.getD pre.sessionId
  if h_session : pre.sessionId = notified.transcript.sessionId then
    if h_well_formed :
        notified.completion.wake.source = .backgroundCompletion ∧
        notified.completion.wake.coalesceWellFormed key then
      if h_missing :
          SessionQueue.containsCoalescedQueueKey
            pre.pending
            SessionQueue.QueueSource.backgroundCompletion
            key = false then
        match
            h_step :
              SessionQueue.step? pre
                (.coalescePending notified.completion.wake) with
        | none => none
        | some post =>
            some
              { notified := notified
              , preQueue := pre
              , queue := post
              , sameSession := h_session
              , wakeKey := key
              , wakeWellFormed := h_well_formed
              , wakeKeyMissing := h_missing
              , enqueued := h_step
              }
      else
        none
    else
      none
  else
    none

/-- Shared goal coalescing does not authorize the background producer to issue
Goal-owned requests; those retain their authenticated continuation owner. -/
theorem goal_queue_cannot_be_background_wake
    (notified : NotifiedCompletion) (pre : SessionQueue.SessionQueueState)
    (h : notified.completion.wake.source = .goal) : enqueueWake? notified pre = none := by
  cases notified.completion.wake.queueKey <;> simp [enqueueWake?, h]

/-- A claimed continuation retains the notified transcript by construction. -/
structure Continuation where
  queued : QueuedCompletion
  queue : SessionQueue.SessionQueueState
  claimed : SessionQueue.step? queued.queue .claimNext = some queue
  activeWake :
    queue.active = some queued.notified.completion.wake.requestId

/-- Claim the completion wake when it reaches the head of the same-session
queue. Earlier foreground/user work may run first; this action becomes
executable precisely when the completion wake is the claimable head. -/
def claimContinuation? (queued : QueuedCompletion) : Option Continuation :=
  match h_step : SessionQueue.step? queued.queue .claimNext with
  | none => none
  | some post =>
      if h_active :
          post.active = some queued.notified.completion.wake.requestId then
        some
          { queued := queued
          , queue := post
          , claimed := h_step
          , activeWake := h_active
          }
      else
        none

/-- The exact durable row shape the next provider turn must see. -/
def HasNotification (notified : NotifiedCompletion) : Prop :=
  ∃ row,
    row ∈ notified.transcript.messages ∧
    row.messageId = notified.completion.notificationMessageId ∧
    row.sessionId = notified.transcript.sessionId ∧
    row.role = Transcript.MessageRole.user ∧
    row.kind = Transcript.MessageKind.ordinary

theorem notified_completion_has_durable_message
    (notified : NotifiedCompletion) :
    HasNotification notified := by
  exact notified.durable

/-- Acceptance theorem: once a background wake is claimed, its parent-visible
terminal state and durable notification are still available to provider-input
assembly for the continuation turn. -/
theorem claimed_continuation_sees_terminal_notification
    (continuation : Continuation) :
    isTerminal continuation.queued.notified.completion.toolState ∧
    HasNotification continuation.queued.notified ∧
    continuation.queue.active =
      some continuation.queued.notified.completion.wake.requestId :=
  ⟨continuation.queued.notified.terminal,
    notified_completion_has_durable_message continuation.queued.notified,
    continuation.activeWake⟩

/-- End-to-end evidence retained by a claimed background continuation. This
connects the actual notification publication (fresh when applicable), the
same-session coalesced enqueue, and the subsequent queue claim. -/
theorem claimed_continuation_retains_publication_enqueue_claim_chain
    (continuation : Continuation) :
    isTerminal continuation.queued.notified.completion.toolState ∧
      HasNotification continuation.queued.notified ∧
      continuation.queued.preQueue.sessionId =
        continuation.queued.notified.transcript.sessionId ∧
      (continuation.queued.notified.completion.wake.source = .backgroundCompletion ∧
        continuation.queued.notified.completion.wake.coalesceWellFormed
          continuation.queued.wakeKey) ∧
      SessionQueue.containsCoalescedQueueKey
        continuation.queued.preQueue.pending
        SessionQueue.QueueSource.backgroundCompletion
        continuation.queued.wakeKey = false ∧
      SessionQueue.step? continuation.queued.preQueue
        (.coalescePending continuation.queued.notified.completion.wake) =
          some continuation.queued.queue ∧
      SessionQueue.step? continuation.queued.queue .claimNext =
        some continuation.queue ∧
      continuation.queue.active =
        some continuation.queued.notified.completion.wake.requestId ∧
      (continuation.queued.notified.freshAppend = true →
        continuation.queued.notified.transcript =
          continuation.queued.notified.preTranscript.appendUserMessage
            continuation.queued.notified.completion.notificationMessageId
            Transcript.MessageKind.ordinary) := by
  exact ⟨continuation.queued.notified.terminal,
    continuation.queued.notified.durable,
    continuation.queued.sameSession,
    continuation.queued.wakeWellFormed,
    continuation.queued.wakeKeyMissing,
    continuation.queued.enqueued,
    continuation.claimed,
    continuation.activeWake,
    continuation.queued.notified.appended⟩

/-! ## Executable canonical acceptance witness -/

def canonicalTranscript : Transcript.TranscriptState :=
  { sessionId := 900
  , nextSeq := 3
  , messages := []
  , toolCalls := []
  , inFlight := ∅
  }

/-- The model-visible wait call is persisted before execution blocks. This is
the durable form of the assistant sequence reservation: an independently
appended completion notification must observe `nextSeq = 4`, not reuse the
assistant row's sequence 3. -/
def canonicalWaitTurn : Transcript.AssistantTurn :=
  { sessionId := canonicalTranscript.sessionId
  , sequence := canonicalTranscript.nextSeq
  , callIds := [51]
  }

def canonicalWaitReservedTranscript : Transcript.TranscriptState :=
  let published := canonicalTranscript.publishAcceptedAssistant 40 canonicalWaitTurn
  published.dispatchToolCall 51

def canonicalWake : SessionQueue.QueueEntry :=
  { requestId := 901
  , createdAt := 10
  , source := .backgroundCompletion
  , policy := .coalesce
  , queueKey := some 900
  , queuedAfter := some 899
  , origin := .scheduled
  }

def canonicalQueue : SessionQueue.SessionQueueState :=
  { scope := ⟨1, 900, none⟩
  , active := none
  , pending := []
  , terminal := ∅
  }

def canonicalCompletion : TerminalCompletion :=
  { toolState := .completed
  , notificationMessageId := 41
  , wake := canonicalWake
  }

/-- Executable four-stage acceptance result used by generated conformance
cases. Any guard drift in terminality, transcript append, wake metadata,
coalescing, or claim agent flips this value. -/
def canonicalContinuationAccepted : Bool :=
  match appendNotification? canonicalCompletion canonicalWaitReservedTranscript with
  | none => false
  | some notified =>
      match enqueueWake? notified canonicalQueue with
      | none => false
      | some queued =>
          match claimContinuation? queued with
          | none => false
          | some continuation =>
              decide
                (continuation.queue.active = some canonicalWake.requestId ∧
                 notified.transcript.messages.length =
                   canonicalTranscript.messages.length + 2 ∧
                 notified.transcript.messages.map
                   (fun row => (row.sequence, row.role)) =
                   [(3, .assistant), (4, .user)])

theorem canonical_completion_appends_then_enqueues_then_continues :
    canonicalContinuationAccepted = true := by
  native_decide

/-- Regression for the live wait/completion race: the assistant wait row and
the background notification have distinct durable sequences, the assistant
row remains assistant-role, and it precedes the user-role notification. -/
def canonicalWaitOrderingAccepted : Bool :=
  match appendNotification?
      canonicalCompletion canonicalWaitReservedTranscript with
  | none => false
  | some notified =>
      decide
        (notified.transcript.messages.map
          (fun row => (row.sequence, row.role)) =
          [(3, .assistant), (4, .user)])

theorem canonical_wait_call_precedes_completion_notification :
    canonicalWaitOrderingAccepted = true := by
  native_decide

/-! ## Bounded failed-wake redrive

Completion notifications remain durable when the scheduled continuation that
was supposed to consume them fails.  The daemon may therefore create one
fresh continuation attempt, but only for the canonical coalesced background
queue shape and only while the persisted retry budget remains open.  This is a
separate capability from the interactive client retry modeled by
`SessionRecovery`: a generic scheduled request is not retryable merely because
it was scheduled.
-/

/-- Publication fields observed or written by the existing RequestSpec owner.
Physical document IDs, signatures and typed inputs remain adapter boundaries;
execution clocks are assigned at claim, never invented by retry publication. -/
structure WakeRequest where
  state : RequestState
  origin : ExecutionOrigin
  admission : AdmissionState
  retryCount : Nat
  maxRetries : Nat
  depth : Nat
  parentRequestId : Option RequestId
  deadline : Option Time

structure FailedWake where
  requestId : RequestId
  ctx : WakeRequest
  source : SessionQueue.QueueSource
  policy : SessionQueue.QueuePolicy
  queueKey : Option SessionId
  sessionExists : Bool := true
  sessionOpen : Bool := true
  isSessionHead : Bool := true
  hasUnacknowledgedNotifications : Bool := true
  parentFailed : Bool := false
  explicitlyResumed : Bool := false

/-- Local lifecycle/budget/queue/session eligibility. Publication additionally
requires the authoritative transaction gate in redriveWakeFromRows?. -/
def CanRedriveWake (wake : FailedWake) : Prop :=
  wake.ctx.state = .failed ∧
    wake.ctx.admission = .released ∧
    wake.ctx.origin = .scheduled ∧
    wake.ctx.retryCount < wake.ctx.maxRetries ∧
    wake.source = .backgroundCompletion ∧
    wake.policy = .coalesce ∧
    wake.queueKey.isSome ∧
    wake.sessionExists = true ∧
    wake.sessionOpen = true ∧
    wake.isSessionHead = true ∧
    wake.hasUnacknowledgedNotifications = true ∧
    (wake.parentFailed = false ∨ wake.explicitlyResumed = true)

instance (wake : FailedWake) : Decidable (CanRedriveWake wake) := by
  unfold CanRedriveWake
  infer_instance

def redrivenWakeContext (wake : FailedWake) : WakeRequest :=
  { wake.ctx with
    state := .pending
    origin := .scheduled
    admission := .released
    retryCount := wake.ctx.retryCount + 1
    parentRequestId := some wake.requestId
    deadline := none }

def redriveWake? (wake : FailedWake) : Option WakeRequest :=
  if _h : CanRedriveWake wake then
    some (redrivenWakeContext wake)
  else
    none

/-- One publication transaction's result, not another durable request/session.
The parent WakeRequest projection is decoded from the exact physical row below.
The DB adapter must read rows and publish all three outputs atomically; this
executable composition does not prove native isolation or signature verification. -/
def redriveWakeFromRows?
    (session : AgentSession.Document)
    (rows : List AgentSession.RequestFact) (parentDoc : Nat) (wake : FailedWake)
    (successor : AgentSession.RequestFact) (preview : String) (now : Time) :
    Option (WakeRequest × AgentSession.Document × List AgentSession.RequestFact) := do
  let parent ← AgentSession.latest rows session.scope.node session.scope.session none
  let next ← redriveWake? wake
  let nextRows := rows ++ [successor]
  if parent.observed.docId = parentDoc ∧ parent.observed.requestId = wake.requestId ∧
      parent.observed.state = wake.ctx.state ∧ parent.scope = session.scope ∧
      parent.agent = session.agent ∧ wake.queueKey = some session.scope.session ∧
      successor.scope = session.scope ∧ successor.agent = session.agent ∧
      successor.observed.state = .pending ∧
      rows.all (fun row => row.observed.docId != successor.observed.docId &&
        row.observed.requestId != successor.observed.requestId) ∧
      AgentSession.newer successor parent ∧
      AgentSession.latest nextRows session.scope.node session.scope.session none = some successor then
    some (next, AgentSession.advance session nextRows successor preview now, nextRows)
  else none

/-- Every successful transaction publishes the same successor as both the
canonical request head and the session's exact observed identity/state. This is
an invariant of the executable publication result, not a proof of DB isolation. -/
theorem redrive_publication_has_one_successor
    (session : AgentSession.Document)
    (rows : List AgentSession.RequestFact) (parentDoc : Nat) (wake : FailedWake)
    (successor : AgentSession.RequestFact) (preview : String) (now : Time)
    (post : WakeRequest × AgentSession.Document × List AgentSession.RequestFact)
    (h : redriveWakeFromRows? session rows parentDoc wake successor preview now = some post) :
    post.2.2 = rows ++ [successor] ∧
    AgentSession.latest post.2.2 session.scope.node session.scope.session none = some successor ∧
    post.2.1.observation.bind (·.latest) = some successor.observed ∧
    successor.observed.state = .pending := by
  cases hp : AgentSession.latest rows session.scope.node session.scope.session none <;>
    cases hn : redriveWake? wake <;>
    simp [redriveWakeFromRows?, hp, hn] at h
  obtain ⟨guard, rfl⟩ := h
  obtain ⟨_, _, _, _, _, _, hs, hb, hstate, _, _, hhead⟩ := guard
  have hscoped := AgentSession.latest_exact_of_session_winner
    (rows ++ [successor]) session.scope.node session.scope.session successor hhead
  simp only [hs] at hscoped
  simp [AgentSession.advance, hs, hb, hhead, hscoped, hstate]

/-- Cached presentation is deliberately absent from every redrive gate. It is
updated from the same successor rows as part of successful publication. -/
theorem redrive_selection_ignores_cached_head
    (session : AgentSession.Document)
    (rows : List AgentSession.RequestFact) (parentDoc : Nat) (wake : FailedWake)
    (successor : AgentSession.RequestFact) (preview : String) (now : Time)
    (observation : Option AgentSession.Observation) :
    (redriveWakeFromRows? { session with observation } rows parentDoc wake successor preview now).isSome =
    (redriveWakeFromRows? session rows parentDoc wake successor preview now).isSome := by
  cases hp : AgentSession.latest rows session.scope.node session.scope.session none <;>
    cases hn : redriveWake? wake <;>
    simp [redriveWakeFromRows?, hp, hn]
  split <;> simp_all

theorem redriveWake?_bounded
    {wake : FailedWake}
    {post : WakeRequest}
    (h_redrive : redriveWake? wake = some post) :
    post.state = .pending ∧
      post.origin = .scheduled ∧
      post.retryCount = wake.ctx.retryCount + 1 ∧
      post.retryCount ≤ post.maxRetries ∧
      post.depth = wake.ctx.depth ∧
      post.parentRequestId = some wake.requestId ∧ post.deadline = none := by
  simp [redriveWake?] at h_redrive
  rcases h_redrive with ⟨h_can, rfl⟩
  rcases h_can with ⟨_, _, _, h_budget, _, _, _, _, _, _, _, _⟩
  simp [redrivenWakeContext, Nat.succ_le_of_lt h_budget]

def failedWakeFixture
    (state : RequestState := .failed)
    (origin : ExecutionOrigin := .scheduled)
    (retryCount : Nat := 0)
    (maxRetries : Nat := 3)
    (source : SessionQueue.QueueSource := .backgroundCompletion)
    (policy : SessionQueue.QueuePolicy := .coalesce)
    (queueKey : Option SessionId := some 900) : FailedWake :=
  { requestId := 901
  , ctx :=
      { state := state
      , origin := origin
      , admission := .released
      , deadline := some 1
      , depth := 2
      , parentRequestId := some 899
      , retryCount := retryCount
      , maxRetries := maxRetries
      }
  , source := source
  , policy := policy
  , queueKey := queueKey
  }

def canonicalFailedWakeRedriveAccepted : Bool :=
  match redriveWake? (failedWakeFixture (retryCount := 1)) with
  | none => false
  | some post =>
      decide
        (post.state = .pending ∧
         post.origin = .scheduled ∧
         post.retryCount = 2 ∧
         post.maxRetries = 3 ∧ post.depth = 2 ∧
         post.parentRequestId = some 901 ∧ post.deadline = none)

theorem canonical_failed_wake_redrive_is_bounded :
    canonicalFailedWakeRedriveAccepted = true := by
  native_decide

def wakeRetryBaseSeconds : Nat := 5
def wakeRetryMaxSeconds : Nat := 60

def wakeRetryDelaySeconds (retryCount : Nat) : Nat :=
  min wakeRetryMaxSeconds (wakeRetryBaseSeconds * 2 ^ retryCount)

theorem wake_retry_delay_positive (retryCount : Nat) :
    0 < wakeRetryDelaySeconds retryCount := by
  have hpow : 0 < 2 ^ retryCount :=
    Nat.pow_pos_iff.mpr (Or.inl (by decide))
  simp [wakeRetryDelaySeconds, wakeRetryMaxSeconds, wakeRetryBaseSeconds, hpow]

theorem wake_retry_delay_bounded (retryCount : Nat) :
    wakeRetryDelaySeconds retryCount ≤ wakeRetryMaxSeconds := by
  simp [wakeRetryDelaySeconds]

def canonicalWakeRetryDelayAccepted : Bool :=
  decide
    (wakeRetryDelaySeconds 0 = 5 ∧
     wakeRetryDelaySeconds 1 = 10 ∧
     wakeRetryDelaySeconds 4 = 60 ∧
     wakeRetryDelaySeconds 20 = 60)

theorem canonical_wake_retry_backoff_is_bounded :
    canonicalWakeRetryDelayAccepted = true := by
  native_decide

/-! ## Aged wake admission

The watcher preserves FIFO until a background-completion wake reaches the
aging threshold.  Once aged, it precedes ordinary descendant work at the
bounded agent-executor queue.  This is the runtime's weak-fairness
assumption made executable: an ongoing descendant storm may fill the finite
queue ahead of a wake, but new descendants cannot continue overtaking it.
-/

def completionWakeAgingThresholdSeconds : Nat := 30

structure AdmissionCandidate where
  requestId : RequestId
  ageSeconds : Nat
  source : SessionQueue.QueueSource
  deriving DecidableEq, Repr

def AdmissionCandidate.isAgedCompletionWake
    (candidate : AdmissionCandidate) : Bool :=
  candidate.source = .backgroundCompletion &&
    completionWakeAgingThresholdSeconds ≤ candidate.ageSeconds

def admissionPriority (candidate : AdmissionCandidate) : Nat :=
  if candidate.isAgedCompletionWake then 0 else 1

def servesBefore
    (left right : AdmissionCandidate) : Bool :=
  admissionPriority left < admissionPriority right

theorem aged_completion_wake_precedes_descendant
    (wake descendant : AdmissionCandidate)
    (h_wake_source : wake.source = .backgroundCompletion)
    (h_wake_age : completionWakeAgingThresholdSeconds ≤ wake.ageSeconds)
    (h_descendant_source : descendant.source ≠ .backgroundCompletion) :
    servesBefore wake descendant = true := by
  simp [servesBefore, admissionPriority,
    AdmissionCandidate.isAgedCompletionWake, h_wake_source, h_wake_age,
    h_descendant_source]

theorem fresh_completion_wake_preserves_fifo_priority
    (wake : AdmissionCandidate)
    (h_wake_source : wake.source = .backgroundCompletion)
    (h_wake_age : wake.ageSeconds < completionWakeAgingThresholdSeconds) :
    admissionPriority wake = 1 := by
  simp [admissionPriority, AdmissionCandidate.isAgedCompletionWake,
    h_wake_source, Nat.not_le.mpr h_wake_age]

def agedWakeFixture : AdmissionCandidate :=
  { requestId := 901
  , ageSeconds := completionWakeAgingThresholdSeconds
  , source := .backgroundCompletion
  }

def descendantFixture : AdmissionCandidate :=
  { requestId := 902
  , ageSeconds := 0
  , source := .user
  }

def freshWakeFixture : AdmissionCandidate :=
  { requestId := 903
  , ageSeconds := completionWakeAgingThresholdSeconds - 1
  , source := .backgroundCompletion
  }

theorem canonical_aged_wake_admission_accepted :
    servesBefore agedWakeFixture descendantFixture = true := by
  native_decide

theorem canonical_fresh_wake_does_not_bypass_fifo :
    servesBefore freshWakeFixture descendantFixture = false := by
  native_decide

/-! ## Attempt snapshots and acknowledgement

Each notification message is durably bound to the wake request created or
reused by the atomic enqueue transaction.  Claim snapshots the transcript's
last sequence in the same transaction that changes the wake from pending to
claimed.  A later notification is therefore owned by a successor epoch and
cannot enter the active attempt's provider input.  Successful terminalization
acknowledges exactly the attempted bindings; failure retains them for redrive.
-/

structure NotificationBinding where
  messageId : Transcript.MessageId
  sequence : Nat
  wakeRequestId : RequestId
  deriving DecidableEq, Repr

structure WakeAttemptSnapshot where
  wakeRequestId : RequestId
  throughSequence : Nat
  bindings : List NotificationBinding
  deriving DecidableEq, Repr

def WakeAttemptSnapshot.attemptedBindings
    (snapshot : WakeAttemptSnapshot) : List NotificationBinding :=
  snapshot.bindings.filter fun binding =>
    binding.wakeRequestId = snapshot.wakeRequestId &&
      binding.sequence ≤ snapshot.throughSequence

def WakeAttemptSnapshot.acknowledgedBindings
    (snapshot : WakeAttemptSnapshot) (terminalState : RequestState) : List NotificationBinding :=
  if terminalState = .completed then snapshot.attemptedBindings else []

theorem successor_binding_after_cutoff_not_attempted
    (snapshot : WakeAttemptSnapshot)
    (binding : NotificationBinding)
    (h_after : snapshot.throughSequence < binding.sequence) :
    binding ∉ snapshot.attemptedBindings := by
  simp [WakeAttemptSnapshot.attemptedBindings, Nat.not_le.mpr h_after]

theorem completed_attempt_acknowledges_exact_snapshot
    (snapshot : WakeAttemptSnapshot) (terminalState : RequestState)
    (h_completed : terminalState = .completed) :
    snapshot.acknowledgedBindings terminalState = snapshot.attemptedBindings := by
  simp [WakeAttemptSnapshot.acknowledgedBindings, h_completed]

theorem failed_attempt_acknowledges_nothing
    (snapshot : WakeAttemptSnapshot) (terminalState : RequestState)
    (h_failed : terminalState = .failed) :
    snapshot.acknowledgedBindings terminalState = [] := by
  simp [WakeAttemptSnapshot.acknowledgedBindings, h_failed]

def attemptedBindingFixture : NotificationBinding :=
  { messageId := 41, sequence := 4, wakeRequestId := 901 }

def successorBindingFixture : NotificationBinding :=
  { messageId := 42, sequence := 6, wakeRequestId := 902 }

def canonicalSnapshotFixture : WakeAttemptSnapshot :=
  { wakeRequestId := 901
  , throughSequence := 5
  , bindings := [attemptedBindingFixture, successorBindingFixture]
  }

theorem canonical_completed_snapshot_acknowledges_owned_notification :
    canonicalSnapshotFixture.acknowledgedBindings .completed = [attemptedBindingFixture] := by
  native_decide

theorem canonical_successor_notification_excluded_from_active_snapshot :
    successorBindingFixture ∉ canonicalSnapshotFixture.attemptedBindings := by
  native_decide

theorem canonical_failed_snapshot_retains_unacknowledged_notification :
    canonicalSnapshotFixture.acknowledgedBindings .failed = [] ∧
      canonicalSnapshotFixture.attemptedBindings = [attemptedBindingFixture] := by
  native_decide

/-! ## Crash-boundary recovery

Acknowledgement is not a second mutable protocol step.  It is a projection of
the durable claim snapshot and the authoritative request terminal state.  This
closes the three reachable crash boundaries in the delivery protocol: before
claim there is no attempted snapshot to acknowledge; an unfinished claimed
attempt remains owned until the existing lease/recovery owner terminalizes it; and a
crash while a reader projects acknowledgement cannot create a partially
acknowledged state.  Canonical request completion and terminal-output selection
commit together; there is no response-only state that can repair an unfinished
request to completed.
-/

inductive DeliveryCrashPoint where
  | beforeClaim
  | duringInference
  | duringAcknowledgement
  deriving DecidableEq, Repr

structure WakeRecoveryProjection where
  requestState : RequestState
  attemptedBindings : List NotificationBinding
  acknowledgedBindings : List NotificationBinding
  retryEligible : Bool
  deriving DecidableEq, Repr

structure WakeRecoveryInput where
  requestState : RequestState
  claimSnapshot : Option WakeAttemptSnapshot
  deriving DecidableEq, Repr

def attemptedFromSnapshot : Option WakeAttemptSnapshot → List NotificationBinding
  | none => []
  | some snapshot => snapshot.attemptedBindings

/-- Request lifecycle is authoritative. A claim snapshot neither completes nor
fails unfinished work; the existing lease/recovery owner must first commit a
terminal outcome. Canonical output never repairs request lifecycle here:
successful completion already committed its exact terminal selection with the
request owner. This projection does not itself authorize retries:
`redriveWakeFromRows?` still applies authoritative head, physical parent,
ownership and budget gates to an actually failed request. -/
def recoverWakeDelivery (input : WakeRecoveryInput) : WakeRecoveryProjection :=
  let attempted := attemptedFromSnapshot input.claimSnapshot
  { requestState := input.requestState
  , attemptedBindings := attempted
  , acknowledgedBindings := if input.requestState = .completed then attempted else []
  , retryEligible := input.requestState == .failed && input.claimSnapshot.isSome
  }

theorem recovery_preserves_request (input : WakeRecoveryInput) :
    (recoverWakeDelivery input).requestState = input.requestState := by
  rfl

theorem live_claim_acknowledges_nothing_and_cannot_redrive
    (input : WakeRecoveryInput)
    (h : input.requestState = .claimed ∨ input.requestState = .processing) :
    (recoverWakeDelivery input).acknowledgedBindings = [] ∧
      (recoverWakeDelivery input).retryEligible = false := by
  rcases h with h | h <;> simp [recoverWakeDelivery, h]

theorem recovery_does_not_retry_cancelled_wake (input : WakeRecoveryInput)
    (h : input.requestState = .interrupted ∨ input.requestState = .superseded ∨
      input.requestState = .dead) :
    (recoverWakeDelivery input).retryEligible = false := by
  rcases h with h | h | h <;> simp [recoverWakeDelivery, h, isTerminal]

def deliveryCrashInput : DeliveryCrashPoint → WakeRecoveryInput
  | .beforeClaim =>
      { requestState := .pending
      , claimSnapshot := none
      }
  | .duringInference =>
      { requestState := .processing
      , claimSnapshot := some canonicalSnapshotFixture
      }
  | .duringAcknowledgement =>
      { requestState := .completed
      , claimSnapshot := some canonicalSnapshotFixture
      }

def recoverDeliveryCrash (point : DeliveryCrashPoint) : WakeRecoveryProjection :=
  recoverWakeDelivery (deliveryCrashInput point)

def deliveryCrashRecoveryAccepted : DeliveryCrashPoint → Bool
  | .beforeClaim =>
      decide
        (recoverDeliveryCrash .beforeClaim =
          { requestState := .pending
          , attemptedBindings := []
          , acknowledgedBindings := []
          , retryEligible := false
          })
  | .duringInference =>
      let recovered := recoverDeliveryCrash .duringInference
      decide
        (recovered.requestState = .processing ∧
         recovered.attemptedBindings = [attemptedBindingFixture] ∧
         recovered.acknowledgedBindings = [] ∧
         recovered.retryEligible = false)
  | .duringAcknowledgement =>
      let recovered := recoverDeliveryCrash .duringAcknowledgement
      decide
        (recovered.requestState = .completed ∧
         recovered.acknowledgedBindings = recovered.attemptedBindings ∧
         recovered.retryEligible = false)

theorem restart_before_claim_preserves_pending_delivery :
    deliveryCrashRecoveryAccepted .beforeClaim = true := by
  native_decide

theorem live_inference_retains_snapshot_without_redrive :
    deliveryCrashRecoveryAccepted .duringInference = true := by
  native_decide

theorem acknowledgement_projection_has_no_partial_crash_state :
    deliveryCrashRecoveryAccepted .duringAcknowledgement = true := by
  native_decide

/-! ## Completion wake eligibility & claim disposition

A terminal background tool does not unconditionally enqueue or execute a wake
turn. If its session no longer exists or is closed/archived, if the completion
was already consumed, or if its parent request ended in `failed`, `dead`, or
`interrupted` without a later explicit resume (and, for failed wakes, without
remaining retry budget), the completion settles durably without waking the
session. A wake queued while the parent was still processing undergoes the same
check at claim time so a later parent failure or notification consumption
retires the pending wake instead of starting an inference turn.
-/

inductive WakeSkipReason where
  | parentFailed
  | parentInterrupted
  | parentEndedWithAnswer
  | alreadyConsumed
  | sessionMissing
  | sessionClosedOrArchived
  deriving DecidableEq, Repr

inductive CompletionWakeDisposition where
  | wake
  | settleWithoutWake (reason : WakeSkipReason)
  deriving DecidableEq, Repr

def CompletionWakeDisposition.skipReason : CompletionWakeDisposition → Option WakeSkipReason
  | .wake => none
  | .settleWithoutWake reason => some reason

/-- Authoritative wake eligibility decision when a background completion is
delivered inside the atomic notification transaction. A failed wake parent that
still holds retry budget (`parentRedrivable`) stays eligible so pending or
newly arriving completions are not dropped before redrive. -/
def completionWakeDisposition
    (parentState : RequestState)
    (sessionExists : Bool)
    (sessionOpen : Bool)
    (parentHasLaterActiveOrCompletedTurn : Bool)
    (parentRedrivable : Bool)
    (parentEndsWithAnswer : Bool)
    (completionAlreadyConsumed : Bool) : CompletionWakeDisposition :=
  if !sessionExists then
    .settleWithoutWake .sessionMissing
  else if !sessionOpen then
    .settleWithoutWake .sessionClosedOrArchived
  else if completionAlreadyConsumed then
    .settleWithoutWake .alreadyConsumed
  else if parentState == .interrupted && !parentHasLaterActiveOrCompletedTurn then
    .settleWithoutWake .parentInterrupted
  else if (parentState == .failed || parentState == .dead) &&
      !parentHasLaterActiveOrCompletedTurn && !parentRedrivable then
    .settleWithoutWake .parentFailed
  else if parentState == .completed && parentEndsWithAnswer then
    .settleWithoutWake .parentEndedWithAnswer
  else
    .wake

def completionWakeSkipReason
    (parentState : RequestState)
    (sessionExists : Bool)
    (sessionOpen : Bool)
    (parentHasLaterActiveOrCompletedTurn : Bool)
    (parentRedrivable : Bool)
    (parentEndsWithAnswer : Bool)
    (completionAlreadyConsumed : Bool) : Option WakeSkipReason :=
  (completionWakeDisposition parentState sessionExists sessionOpen
    parentHasLaterActiveOrCompletedTurn parentRedrivable parentEndsWithAnswer
    completionAlreadyConsumed).skipReason

/-- Authoritative wake eligibility decision at claim time for a pending
background-completion wake (including wakes queued while the parent was still
processing before failing/interrupting, or whose notifications were already
consumed by a completed turn before claim). -/
def claimWakeDisposition
    (parentState : RequestState)
    (sessionExists : Bool)
    (sessionOpen : Bool)
    (parentHasLaterActiveOrCompletedTurn : Bool)
    (parentRedrivable : Bool)
    (parentEndsWithAnswer : Bool)
    (hasUnacknowledgedNotifications : Bool) : CompletionWakeDisposition :=
  completionWakeDisposition parentState sessionExists sessionOpen
    parentHasLaterActiveOrCompletedTurn parentRedrivable parentEndsWithAnswer
    (!hasUnacknowledgedNotifications)

def claimWakeSkipReason
    (parentState : RequestState)
    (sessionExists : Bool)
    (sessionOpen : Bool)
    (parentHasLaterActiveOrCompletedTurn : Bool)
    (parentRedrivable : Bool)
    (parentEndsWithAnswer : Bool)
    (hasUnacknowledgedNotifications : Bool) : Option WakeSkipReason :=
  (claimWakeDisposition parentState sessionExists sessionOpen
    parentHasLaterActiveOrCompletedTurn parentRedrivable parentEndsWithAnswer
    hasUnacknowledgedNotifications).skipReason

theorem failed_parent_settles_without_wake
    (parentState : RequestState)
    (h_failed : parentState = .failed ∨ parentState = .dead) :
    completionWakeDisposition parentState true true false false false false =
      .settleWithoutWake .parentFailed := by
  rcases h_failed with rfl | rfl <;> rfl

theorem redrivable_failed_parent_still_wakes :
    completionWakeDisposition .failed true true false true false false = .wake := by
  rfl

theorem claim_redrivable_failed_parent_still_wakes :
    claimWakeDisposition .failed true true false true false true = .wake := by
  rfl

theorem interrupted_parent_settles_without_wake
    (parentRedrivable : Bool) :
    completionWakeDisposition .interrupted true true false parentRedrivable false false =
      .settleWithoutWake .parentInterrupted := by
  cases parentRedrivable <;> rfl

theorem explicit_resume_re_enables_wake
    (parentState : RequestState) (parentRedrivable : Bool) :
    completionWakeDisposition parentState true true true parentRedrivable false false =
      .wake := by
  cases parentState <;> cases parentRedrivable <;> rfl

theorem missing_session_never_wakes
    (parentState : RequestState)
    (sessionOpen parentHasLaterActiveOrCompletedTurn parentRedrivable parentEndsWithAnswer
      completionAlreadyConsumed : Bool) :
    completionWakeDisposition parentState false sessionOpen
      parentHasLaterActiveOrCompletedTurn parentRedrivable parentEndsWithAnswer
      completionAlreadyConsumed =
      .settleWithoutWake .sessionMissing := by
  rfl

theorem closed_session_never_wakes
    (parentState : RequestState)
    (parentHasLaterActiveOrCompletedTurn parentRedrivable parentEndsWithAnswer
      completionAlreadyConsumed : Bool) :
    completionWakeDisposition parentState true false
      parentHasLaterActiveOrCompletedTurn parentRedrivable parentEndsWithAnswer
      completionAlreadyConsumed =
      .settleWithoutWake .sessionClosedOrArchived := by
  rfl

theorem consumed_completion_never_wakes
    (parentState : RequestState)
    (parentHasLaterActiveOrCompletedTurn parentRedrivable parentEndsWithAnswer : Bool) :
    completionWakeDisposition parentState true true
      parentHasLaterActiveOrCompletedTurn parentRedrivable parentEndsWithAnswer true =
      .settleWithoutWake .alreadyConsumed := by
  rfl

theorem claim_failed_parent_settles_without_wake
    (parentState : RequestState)
    (h_failed : parentState = .failed ∨ parentState = .dead) :
    claimWakeDisposition parentState true true false false false true =
      .settleWithoutWake .parentFailed := by
  rcases h_failed with rfl | rfl <;> rfl

theorem claim_consumed_completion_settles_without_wake
    (parentState : RequestState)
    (parentHasLaterActiveOrCompletedTurn parentRedrivable parentEndsWithAnswer : Bool) :
    claimWakeDisposition parentState true true
      parentHasLaterActiveOrCompletedTurn parentRedrivable parentEndsWithAnswer false =
      .settleWithoutWake .alreadyConsumed := by
  rfl

/-- A completed parent whose request carries `ends_with_answer` never wakes the
session for a later background completion. -/
theorem completed_parent_ending_with_answer_never_wakes
    (sessionExists sessionOpen parentHasLaterActiveOrCompletedTurn
      parentRedrivable completionAlreadyConsumed : Bool) :
    completionWakeDisposition .completed sessionExists sessionOpen
      parentHasLaterActiveOrCompletedTurn parentRedrivable true
      completionAlreadyConsumed =
    (if !sessionExists then .settleWithoutWake .sessionMissing
     else if !sessionOpen then .settleWithoutWake .sessionClosedOrArchived
     else if completionAlreadyConsumed then .settleWithoutWake .alreadyConsumed
     else .settleWithoutWake .parentEndedWithAnswer) := by
  cases sessionExists <;> cases sessionOpen <;> cases completionAlreadyConsumed <;> rfl

/-- Without `ends_with_answer` the completed-parent decision is the one from
before the flag existed. -/
theorem completed_parent_without_flag_keeps_prior_decision
    (sessionExists sessionOpen parentHasLaterActiveOrCompletedTurn
      parentRedrivable completionAlreadyConsumed : Bool) :
    completionWakeDisposition .completed sessionExists sessionOpen
      parentHasLaterActiveOrCompletedTurn parentRedrivable false
      completionAlreadyConsumed =
    (if !sessionExists then .settleWithoutWake .sessionMissing
     else if !sessionOpen then .settleWithoutWake .sessionClosedOrArchived
     else if completionAlreadyConsumed then .settleWithoutWake .alreadyConsumed
     else .wake) := by
  cases sessionExists <;> cases sessionOpen <;> cases completionAlreadyConsumed <;> rfl

inductive RedriveDecision where
  | ineligible
  | coalesced
  | deferred
  | redriven
  deriving DecidableEq, Repr

/-- A failed wake as the redrive sweep reads it: its session, retry budget,
the seconds since its persisted terminal time, whether a pending wake with the
same queue key already stands in for it, and its session/notification/parent
eligibility facts. -/
structure WakeSweepRow where
  sessionId : SessionId := 1
  retryCount : Nat
  maxRetries : Nat
  elapsedSeconds : Nat
  pendingSibling : Bool
  sessionExists : Bool := true
  sessionOpen : Bool := true
  isSessionHead : Bool := true
  hasUnacknowledgedNotifications : Bool := true
  parentFailed : Bool := false
  explicitlyResumed : Bool := false
  usageLimitStanding : Bool := false
  deriving DecidableEq, Repr

def WakeSweepRow.failedWake (row : WakeSweepRow) : FailedWake :=
  { requestId := 1
    ctx := { state := .failed, origin := .scheduled, admission := .released
             retryCount := row.retryCount, maxRetries := row.maxRetries, depth := 0
             parentRequestId := none, deadline := none }
    source := .backgroundCompletion, policy := .coalesce, queueKey := some row.sessionId
    sessionExists := row.sessionExists
    sessionOpen := row.sessionOpen
    isSessionHead := row.isSessionHead
    hasUnacknowledgedNotifications := row.hasUnacknowledgedNotifications
    parentFailed := row.parentFailed
    explicitlyResumed := row.explicitlyResumed }

/-- Finite-domain redrive decision table shared with TLA+ and Rust.
A standing provider usage limit (`InferenceCall.UsageRefusal.stands`) defers
automated redrive without burning retry budget until the limit resets or a
later completion clears it. -/
def redriveCandidateEligible
    (budgetOpen : Bool)
    (sessionExists : Bool)
    (sessionOpen : Bool)
    (isSessionHead : Bool)
    (hasUnacknowledgedNotifications : Bool)
    (parentFailed : Bool)
    (explicitlyResumed : Bool)
    (pendingSibling : Bool)
    (backoffDue : Bool)
    (usageLimitStanding : Bool) : RedriveDecision :=
  if !budgetOpen || !sessionExists || !sessionOpen || !isSessionHead ||
      !hasUnacknowledgedNotifications || (parentFailed && !explicitlyResumed) then
    .ineligible
  else if pendingSibling then
    .coalesced
  else if usageLimitStanding || !backoffDue then
    .deferred
  else
    .redriven

/-- The sweep checks full eligibility (budget, open existing session, session
head, unacknowledged notifications, parent not failed unless resumed), then a
standing same-key wake, then a standing provider usage limit or persisted
backoff measured from the terminal time; only a due eligible wake with no
standing provider usage limit is redriven. -/
def redriveSweepDecision (row : WakeSweepRow) : RedriveDecision :=
  if ¬ CanRedriveWake row.failedWake then .ineligible
  else if row.pendingSibling then .coalesced
  else if row.usageLimitStanding || row.elapsedSeconds < wakeRetryDelaySeconds row.retryCount then .deferred
  else .redriven

theorem redriveSweepDecision_eq_candidate_eligible (row : WakeSweepRow) :
    redriveSweepDecision row =
      redriveCandidateEligible
        (decide (row.retryCount < row.maxRetries))
        row.sessionExists
        row.sessionOpen
        row.isSessionHead
        row.hasUnacknowledgedNotifications
        row.parentFailed
        row.explicitlyResumed
        row.pendingSibling
        (decide (wakeRetryDelaySeconds row.retryCount ≤ row.elapsedSeconds))
        row.usageLimitStanding := by
  rcases row with ⟨sid, rc, mr, es, ps, se, so, ih, hu, pf, er, ul⟩
  have hcan :
      CanRedriveWake
        ({ sessionId := sid, retryCount := rc, maxRetries := mr, elapsedSeconds := es
         , pendingSibling := ps, sessionExists := se, sessionOpen := so, isSessionHead := ih
         , hasUnacknowledgedNotifications := hu, parentFailed := pf, explicitlyResumed := er
         , usageLimitStanding := ul } : WakeSweepRow).failedWake ↔
      (rc < mr ∧ se = true ∧ so = true ∧ ih = true ∧ hu = true ∧ (pf = false ∨ er = true)) := by
    simp [CanRedriveWake, WakeSweepRow.failedWake]
  have hgate :
      (!decide (rc < mr) || !se || !so || !ih || !hu || (pf && !er)) =
      !decide (rc < mr ∧ se = true ∧ so = true ∧ ih = true ∧ hu = true ∧ (pf = false ∨ er = true)) := by
    by_cases hrc : rc < mr <;> cases se <;> cases so <;> cases ih <;> cases hu <;> cases pf <;> cases er <;> simp [hrc]
  unfold redriveSweepDecision redriveCandidateEligible
  rw [hgate]
  by_cases hcond : rc < mr ∧ se = true ∧ so = true ∧ ih = true ∧ hu = true ∧ (pf = false ∨ er = true)
  · have hcanTrue : CanRedriveWake
        ({ sessionId := sid, retryCount := rc, maxRetries := mr, elapsedSeconds := es
         , pendingSibling := ps, sessionExists := se, sessionOpen := so, isSessionHead := ih
         , hasUnacknowledgedNotifications := hu, parentFailed := pf, explicitlyResumed := er
         , usageLimitStanding := ul } : WakeSweepRow).failedWake := hcan.mpr hcond
    rw [if_neg (not_not.mpr hcanTrue), decide_eq_true hcond]
    cases ps <;> cases ul <;> by_cases hdue : es < wakeRetryDelaySeconds rc <;>
      simp [hdue, Nat.not_lt, Nat.not_le]
  · have hcanFalse : ¬ CanRedriveWake
        ({ sessionId := sid, retryCount := rc, maxRetries := mr, elapsedSeconds := es
         , pendingSibling := ps, sessionExists := se, sessionOpen := so, isSessionHead := ih
         , hasUnacknowledgedNotifications := hu, parentFailed := pf, explicitlyResumed := er
         , usageLimitStanding := ul } : WakeSweepRow).failedWake := fun h => hcond (hcan.mp h)
    simp [hcanFalse, decide_eq_false hcond]

def dedupBySession (seen : List SessionId) : List WakeSweepRow → List WakeSweepRow
  | [] => []
  | row :: rest =>
      if row.sessionId ∈ seen then
        dedupBySession seen rest
      else
        row :: dedupBySession (row.sessionId :: seen) rest

/-- Filters ineligible/coalesced/deferred rows and deduplicates per session
BEFORE applying the batch limit, so an arbitrary prefix of stale ineligible
failed wakes can never starve a newer due wake. -/
def selectRedriveBatch (limit : Nat) (rows : List WakeSweepRow) : List WakeSweepRow :=
  (dedupBySession [] (rows.filter fun row => redriveSweepDecision row == .redriven)).take limit

theorem redrive_refuses_missing_session
    (row : WakeSweepRow) (h : row.sessionExists = false) :
    redriveSweepDecision row = .ineligible := by
  simp [redriveSweepDecision, CanRedriveWake, WakeSweepRow.failedWake, h]

theorem redrive_refuses_closed_session
    (row : WakeSweepRow) (h : row.sessionOpen = false) :
    redriveSweepDecision row = .ineligible := by
  simp [redriveSweepDecision, CanRedriveWake, WakeSweepRow.failedWake, h]

theorem redrive_refuses_consumed_completions
    (row : WakeSweepRow) (h : row.hasUnacknowledgedNotifications = false) :
    redriveSweepDecision row = .ineligible := by
  simp [redriveSweepDecision, CanRedriveWake, WakeSweepRow.failedWake, h]

theorem redrive_refuses_non_head_or_failed_parent
    (row : WakeSweepRow)
    (h : row.isSessionHead = false ∨ (row.parentFailed = true ∧ row.explicitlyResumed = false)) :
    redriveSweepDecision row = .ineligible := by
  rcases h with h | ⟨hf, hr⟩
  · simp [redriveSweepDecision, CanRedriveWake, WakeSweepRow.failedWake, h]
  · simp [redriveSweepDecision, CanRedriveWake, WakeSweepRow.failedWake, hf, hr]

theorem ineligible_prefix_never_starves_due_wake
    (limit : Nat) (h_limit : 0 < limit)
    (prefixRows : List WakeSweepRow) (due : WakeSweepRow)
    (h_prefix : ∀ r ∈ prefixRows, redriveSweepDecision r ≠ .redriven)
    (h_due : redriveSweepDecision due = .redriven) :
    selectRedriveBatch limit (prefixRows ++ [due]) = [due] := by
  have hfilter_prefix :
      (prefixRows.filter fun row => redriveSweepDecision row == .redriven) = [] := by
    rw [List.filter_eq_nil_iff]
    intro r hr
    simp [h_prefix r hr]
  cases limit with
  | zero => exact absurd h_limit (by decide)
  | succ k =>
      simp [selectRedriveBatch, List.filter_append, hfilter_prefix, h_due, dedupBySession]

theorem selectRedriveBatch_dedups_same_session
    (limit : Nat) (h_limit : 0 < limit) (first second : WakeSweepRow)
    (h_same : second.sessionId = first.sessionId)
    (h_first : redriveSweepDecision first = .redriven)
    (h_second : redriveSweepDecision second = .redriven) :
    selectRedriveBatch limit [first, second] = [first] := by
  cases limit with
  | zero => exact absurd h_limit (by decide)
  | succ k =>
      simp [selectRedriveBatch, h_first, h_second, dedupBySession, h_same]

theorem failed_background_wake_without_pending_sibling_obeys_persisted_backoff :
    redriveSweepDecision { retryCount := 4, maxRetries := 6, elapsedSeconds := 0, pendingSibling := false } = .deferred := by
  decide

theorem a_due_wake_is_redriven :
    redriveSweepDecision { retryCount := 4, maxRetries := 6, elapsedSeconds := wakeRetryDelaySeconds 4, pendingSibling := false } = .redriven := by
  decide

theorem standing_usage_limit_defers_redrive
    (row : WakeSweepRow)
    (h_can : CanRedriveWake row.failedWake)
    (h_no_sibling : row.pendingSibling = false)
    (h_limit : row.usageLimitStanding = true) :
    redriveSweepDecision row = .deferred := by
  simp [redriveSweepDecision, h_can, h_no_sibling, h_limit]

theorem standing_usage_limit_never_redrives
    (row : WakeSweepRow) (h_limit : row.usageLimitStanding = true) :
    redriveSweepDecision row ≠ .redriven := by
  unfold redriveSweepDecision
  split
  · simp
  · split
    · simp
    · simp [h_limit]

/-- A standing provider usage refusal (`InferenceCall.UsageRefusal.stands`)
defers background wake redrive without burning retry budget until the reported
reset passes or a later completion clears the limit. -/
theorem standing_usage_refusal_defers_redrive_until_reset
    (row : WakeSweepRow) (now reset queuedAt : Time)
    (h_can : CanRedriveWake row.failedWake)
    (h_no_sibling : row.pendingSibling = false)
    (h_before_reset : now < reset) :
    redriveSweepDecision
      { row with usageLimitStanding :=
          InferenceCall.UsageRefusal.stands now ⟨queuedAt, some reset⟩ none } = .deferred := by
  have hstands : InferenceCall.UsageRefusal.stands now ⟨queuedAt, some reset⟩ none = true := by
    simp [InferenceCall.UsageRefusal.stands, h_before_reset]
  have hcan' : CanRedriveWake
      ({ row with usageLimitStanding :=
          InferenceCall.UsageRefusal.stands now ⟨queuedAt, some reset⟩ none }).failedWake := h_can
  exact standing_usage_limit_defers_redrive _ hcan' h_no_sibling hstands

theorem passed_usage_limit_reset_unblocks_redrive
    (row : WakeSweepRow) (now reset queuedAt : Time) (lastCompletion : Option Time)
    (h_can : CanRedriveWake row.failedWake)
    (h_no_sibling : row.pendingSibling = false)
    (h_due : wakeRetryDelaySeconds row.retryCount ≤ row.elapsedSeconds)
    (h_passed : reset ≤ now) :
    redriveSweepDecision
      { row with usageLimitStanding :=
          InferenceCall.UsageRefusal.stands now ⟨queuedAt, some reset⟩ lastCompletion } = .redriven := by
  have hclear := InferenceCall.UsageRefusal.a_passed_reset_clears now reset queuedAt lastCompletion h_passed
  have hcan' : CanRedriveWake
      ({ row with usageLimitStanding :=
          InferenceCall.UsageRefusal.stands now ⟨queuedAt, some reset⟩ lastCompletion }).failedWake := h_can
  unfold redriveSweepDecision
  rw [if_neg (not_not.mpr hcan')]
  simp [h_no_sibling, hclear, Nat.not_lt.mpr h_due]

theorem later_completion_clears_usage_limit_deferral
    (row : WakeSweepRow) (now completed : Time) (refusal : InferenceCall.UsageRefusal.Refusal)
    (h_can : CanRedriveWake row.failedWake)
    (h_no_sibling : row.pendingSibling = false)
    (h_due : wakeRetryDelaySeconds row.retryCount ≤ row.elapsedSeconds)
    (h_after : refusal.queuedAt < completed) :
    redriveSweepDecision
      { row with usageLimitStanding :=
          InferenceCall.UsageRefusal.stands now refusal (some completed) } = .redriven := by
  have hclear := InferenceCall.UsageRefusal.a_later_completion_clears now refusal completed h_after
  have hcan' : CanRedriveWake
      ({ row with usageLimitStanding :=
          InferenceCall.UsageRefusal.stands now refusal (some completed) }).failedWake := h_can
  unfold redriveSweepDecision
  rw [if_neg (not_not.mpr hcan')]
  simp [h_no_sibling, hclear, Nat.not_lt.mpr h_due]

end BackgroundCompletion
