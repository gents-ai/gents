import Proofs.Shared.CanonicalOutput.State
import Proofs.Shared.RenderedCapture

namespace CompletionRetry

inductive FailureClass
  | transport
  /-- A successful provider response with no visible output and an explicit
  stop/finish reason is a sampling failure, independent of transport and
  parse-error budgets. -/
  | emptySample
  /-- A successful provider response with no visible output and no stop/finish
  reason on the wire (transient overload or silent truncation). Retries with
  growing backoff bounded to the request deadline rather than a small fixed
  retry count. -/
  | emptyWithoutFinish
  /-- A provider response ended at the model's output limit before producing
  visible output. The next turn gets a model-facing instruction instead of
  retrying the same request unchanged. -/
  | outputLimit
  | parseBadRequest
  /-- The provider rejected replayed reasoning: a Claude thinking signature
  that no longer binds its prefix or cannot be verified, or Responses
  encrypted content it cannot decrypt. Resending the identical body fails
  identically, so this class never resamples. -/
  | reasoningRejected
  /-- The provider rejected the request because its input exceeds the
  model's context window. Resending the identical body fails identically, so
  this class never backs off or resamples; one forced reduction of the
  provider input, budgeted from the provider's own limit, may make it fit. -/
  | contextOverflow
  /-- The provider refused this account's quota while the account rotation
  (`AccountRotation.attempt`) holds another eligible account. The next attempt
  goes to that account at once: no backoff, no transport budget. -/
  | accountLimited
  /-- Pre-send rendered-request capture hit a transient store error (commit
  timeout, query timeout, contention). Retries on its own bounded store-wait
  budget with growing backoff so a single slow commit does not spend the
  provider's short transport ladder or kill a long-running request, and
  terminates honestly on exhaustion rather than parking as backend
  unavailability. -/
  | captureStoreTransient
  | permanent
  deriving DecidableEq, Repr

/-- Typed origin at the provider-input boundary. Local request construction is
deterministic; a retry cannot change the same malformed native body. This does
not classify arbitrary provider-reported failures, whose status/payload need
their existing separate interpretation. -/
inductive FailureOrigin
  | localRequestBuild
  | retryableTransport
  /-- Pre-send rendered-request capture failed on a transient store error
  before any provider send. -/
  | captureStoreTransient
  /-- A malformed or truncated provider-delivered stream is not a malformed
  local request. This origin applies whether or not a preview item arrived. -/
  | providerStreamMalformed
  | providerReasoningRejected
  | providerAccountLimited
  deriving DecidableEq, Repr

def FailureOrigin.class : FailureOrigin → FailureClass
  | .localRequestBuild => .permanent
  | .retryableTransport => .transport
  | .captureStoreTransient => .captureStoreTransient
  | .providerStreamMalformed => .transport
  | .providerReasoningRejected => .reasoningRejected
  | .providerAccountLimited => .accountLimited

/-- Classify a pre-send rendered-request capture failure into its completion
failure origin. Transient store timeouts before any provider send route through
the dedicated store-transient lane; decode, build and integrity failures are
permanent. -/
def captureFailureOrigin : RenderedCapture.CaptureFailureKind → FailureOrigin
  | .decodeBody => .localRequestBuild
  | .buildFact => .localRequestBuild
  | .persistIntegrity => .localRequestBuild
  | .persistTransientStore => .captureStoreTransient

/-- A capture refusal that failed on the store leaves the request parked on the
store instead of failing the turn. -/
def captureRefusalParks : RenderedCapture.CaptureFailureKind → Bool
  | .persistTransientStore => true
  | _ => false

/-- How a run that spent its retry budget on a failure of this class ends.
Only an unanswered provider parks the request as backend unavailability; a
capture refusal never issued the provider call, so the request fails on the
capture's own account. -/
inductive ExhaustedVerdict where
  | backendUnavailable
  | terminalFailure
  deriving DecidableEq, Repr

/-- `isCapture` holds when the failure was a rendered-request capture refusal. -/
def exhaustedVerdict (failure_class : FailureClass) (is_capture : Bool) : ExhaustedVerdict :=
  if is_capture then .terminalFailure
  else match failure_class with
  | .transport => .backendUnavailable
  | _ => .terminalFailure

/-- Why a completed provider stream produced no visible output.
`withoutFinishMetadata` means the stream carried no explicit stop/finish reason
on the wire (transient provider overload or silent truncation);
`withStopFinish` means the provider explicitly reported a normal stop
(`stop`, `end_turn`, `response.completed`) with empty content;
`atOutputLimit` means the provider ended at its output limit. -/
inductive EmptyCompletionKind where
  | withoutFinishMetadata
  | withStopFinish
  | atOutputLimit
  deriving DecidableEq, Repr

/-- Retry lane for an empty completion: missing finish metadata routes through
the deadline-bounded growing backoff lane, while an explicit stop finish uses
the empty-sample resample lane. -/
def EmptyCompletionKind.failureClass : EmptyCompletionKind → FailureClass
  | .withoutFinishMetadata => .emptyWithoutFinish
  | .withStopFinish => .emptySample
  | .atOutputLimit => .outputLimit

/-- Terminal disposition when retries for an empty completion are exhausted:
missing finish metadata ends as transient backend unavailability rather than
permanent `NoVisibleOutput`. -/
inductive EmptyTerminalDisposition where
  | backendUnavailable
  | noVisibleOutput
  | outputLimit
  deriving DecidableEq, Repr

def EmptyCompletionKind.terminalDisposition : EmptyCompletionKind → EmptyTerminalDisposition
  | .withoutFinishMetadata => .backendUnavailable
  | .withStopFinish => .noVisibleOutput
  | .atOutputLimit => .outputLimit

/-- Default growing backoff ladder (in seconds) for pre-send capture transient
store errors: 8 retries spanning 157 s of backoff plus attempt time, capped at
30 s per wait so recovery resumes promptly once store overload clears. -/
def defaultStoreTransientBackoff : List Nat := [2, 5, 10, 20, 30, 30, 30, 30]

/-- Maximum wait (in seconds) for any single store-transient backoff step. -/
def defaultStoreTransientBackoffCeilingSecs : Nat := 30

structure Budget where
  transportRetries : Nat
  resampleRetries : Nat
  emptyRetries : Nat := 1
  allowRepair : Bool
  /-- Other eligible accounts when the attempt was issued; one rotation each. -/
  accountHops : Nat := 0
  /-- Bounded retries for pre-send capture transient store errors, independent
  of the provider transport ladder. Scoped per completion; an accepted turn
  restores it (`CompletionLoop.run`). -/
  storeTransientRetries : Nat := defaultStoreTransientBackoff.length
  /-- Longest transport wait the policy holds before a retry, and the single
  threshold between a provider throttle and the provider's usage limit. The
  policy's own backoff never exceeds it (configured steps are validated against
  it and default steps are clamped to it), so a wake beyond it is the provider's
  rate-limit wait: the completion fails as usage-limited, resetting at that wake,
  before any budget or deadline is consulted, instead of holding the request
  until a distant retry time. `none` leaves the wait bounded only by the
  deadline. -/
  maxWait : Option Time := none
  deriving DecidableEq, Repr

/-- Retry policy begins before publication. Accepted phases are absorbing
publication-side observations, not provider-attempt phases. -/
inductive Phase
  | issuing
  | streaming
  | retractRequired (failure : FailureClass) (error : String) (wake : Time)
  | retracted (failure : FailureClass) (error : String) (wake : Time)
  | backingOff (wake : Time)
  | repairing
  /-- The one forced provider-input reduction after a context overflow. -/
  | compacting
  | accepted (header : Nat)
  | acceptedToolFailed (header : Nat)
  /-- The output-limit instruction is being sent to the model for the next
  provider turn; the same completion cannot be retried unchanged again. -/
  | guiding
  | exhausted
  | failedPermanent
  deriving DecidableEq, Repr

structure State where
  request : CanonicalOutput.DocId
  scope : Nat
  turn : Nat
  phase : Phase
  budget : Budget
  transportUsed : Nat
  resampleUsed : Nat
  emptyUsed : Nat := 0
  emptyWithoutFinishUsed : Nat := 0
  repairUsed : Bool
  /-- The forced overflow reduction is a one-shot capability per completion. -/
  compactUsed : Bool := false
  accountUsed : Nat := 0
  storeTransientUsed : Nat := 0
  lastParseError : Option String
  now : Time
  deadline : Option Time
  attempt : Nat
  /-- Monotone projection of usage already accounted by the InferenceCall owner.
  This retry policy preserves it across retraction and acceptance; it is not a
  second usage ledger and does not prove charge completeness or idempotency. -/
  usageCharged : Nat
  deriving DecidableEq, Repr

def fitsDeadline (wake : Time) (deadline : Option Time) : Prop :=
  match deadline with
  | none => True
  | some d => wake ≤ d

instance (wake : Time) (deadline : Option Time) : Decidable (fitsDeadline wake deadline) := by
  unfold fitsDeadline
  cases deadline <;> infer_instance

/-- Under a request deadline, empty completions without finish metadata retry
until the wake passes the deadline rather than stopping at a fixed retry count.
When no deadline is set, the transport retry count still bounds retries. -/
def emptyWithoutFinishAdmitted (wake : Time) (used limit : Nat) (deadline : Option Time) : Prop :=
  match deadline with
  | some d => wake ≤ d
  | none => used < limit

instance (wake : Time) (used limit : Nat) (deadline : Option Time) :
    Decidable (emptyWithoutFinishAdmitted wake used limit deadline) := by
  unfold emptyWithoutFinishAdmitted
  cases deadline <;> infer_instance

def withinMaxWait (now wake : Time) (maxWait : Option Time) : Prop :=
  match maxWait with
  | none => True
  | some cap => wake ≤ now + cap

instance (now wake : Time) (maxWait : Option Time) :
    Decidable (withinMaxWait now wake maxWait) := by
  unfold withinMaxWait
  cases maxWait <;> infer_instance

def State.accepted (s : State) : Prop :=
  (∃ header, s.phase = .accepted header) ∨
    (∃ header, s.phase = .acceptedToolFailed header)

def State.terminal (s : State) : Prop :=
  s.accepted ∨ s.phase = .exhausted ∨ s.phase = .failedPermanent

end CompletionRetry
