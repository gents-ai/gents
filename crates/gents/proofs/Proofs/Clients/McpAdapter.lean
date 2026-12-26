/-! The MCP adapter: a remote MCP client drives one runtime through an enrolled
Gents client of its own. ACP decides what that client may do; this model decides
only what the adapter adds: who reaches the client's key, how long a call holds,
what a close does, and what an event cursor promises. -/

namespace McpAdapter

/-- The bearer token a call presents, against the one the adapter holds. -/
inductive Token where
  | absent
  | wrong
  | held
  deriving DecidableEq, Repr

inductive Admission where
  | refuse
  | dispatch
  deriving DecidableEq, Repr

/-- The adapter signs with its own client key, so holding the token is what
lets a caller use that key: any call without it is refused before it is read. -/
def admit : Token → Admission
  | .held => .dispatch
  | .absent | .wrong => .refuse

theorem only_the_held_token_reaches_the_client_key (token : Token)
    (h : admit token = .dispatch) : token = .held := by
  cases token <;> simp_all [admit]

/-- What a held wait does with one observation of its turn. -/
inductive WaitStep where
  | reply
  | hold
  | progress
  deriving DecidableEq, Repr

/-- `ended` is the turn's own terminal state, read before the budget, so a turn
that ended as the budget ran out is answered with its reply. A wait names its
turn by request id. A terminal request stays terminal, so a wait resumed after
`progress` observes the same end. -/
def waitStep (ended budgetLeft : Bool) : WaitStep :=
  if ended then .reply else if budgetLeft then .hold else .progress

theorem an_ended_turn_is_always_answered (budgetLeft : Bool) :
    waitStep true budgetLeft = .reply := rfl

theorem a_wait_never_holds_past_its_budget (ended : Bool) :
    waitStep ended false ≠ .hold := by
  cases ended <;> simp [waitStep]

/-- What closing a session does, in this order. A client cannot set the
session's stop latch, which belongs to the runtime. -/
structure Close where
  interrupt : Bool
  archive : Bool
  deriving DecidableEq, Repr

def closing (turnActive archive : Bool) : Close :=
  { interrupt := turnActive, archive }

theorem a_close_leaves_no_active_turn_uninterrupted (archive : Bool) :
    (closing true archive).interrupt = true := rfl

theorem a_close_archives_only_on_request (turnActive : Bool) :
    (closing turnActive false).archive = false := rfl

/-- The adapter's event log: numbers `oldest` to `next - 1` are retained. -/
structure Log where
  oldest : Nat
  next : Nat
  deriving DecidableEq, Repr

def Log.wellFormed (log : Log) : Prop := log.oldest ≤ log.next

/-- One more event, dropping the oldest past `capacity`. -/
def Log.append (log : Log) (capacity : Nat) : Log :=
  { oldest := max log.oldest (log.next + 1 - capacity), next := log.next + 1 }

inductive Resume where
  | since
  | restart
  deriving DecidableEq, Repr

/-- A cursor is the next event number its reader expects, in one log.
`sameLog` is false for a cursor another adapter process gave out. -/
def resume (sameLog : Bool) (cursor : Nat) (log : Log) : Resume :=
  if sameLog && decide (log.oldest ≤ cursor) && decide (cursor ≤ log.next)
  then .since else .restart

/-- A resumed reader misses nothing: every event it has not read is retained. -/
theorem a_resumed_cursor_misses_no_event (sameLog : Bool) (cursor event : Nat) (log : Log)
    (h : resume sameLog cursor log = .since) (unread : cursor ≤ event) :
    log.oldest ≤ event := by
  simp [resume] at h
  omega

theorem another_logs_cursor_restarts (cursor : Nat) (log : Log) :
    resume false cursor log = .restart := by
  simp [resume]

theorem append_keeps_the_log_well_formed (log : Log) (capacity : Nat)
    (positive : 0 < capacity) (h : log.wellFormed) :
    (log.append capacity).wellFormed := by
  simp only [Log.wellFormed, Log.append] at *
  omega

theorem append_bounds_the_log (log : Log) (capacity : Nat) :
    (log.append capacity).next - (log.append capacity).oldest ≤ capacity := by
  simp only [Log.append]
  omega

/-- What the adapter last saw of a request: one still waiting for its claim has
no turn yet, and another request may replace it before or during its turn. -/
inductive Turn where
  | none
  | active
  | ended
  | superseded
  deriving DecidableEq, Repr

inductive Event where
  | started
  | ended
  deriving DecidableEq, Repr

/-- The event between two observations of one request; `before` is `none` for a
request not seen before. Each request is followed on its own, so another one
queued or running in its session never hides its end. A turn that began and
ended between two observations is reported as ended. -/
def change (before after : Turn) : Option Event :=
  match after with
  | .none => Option.none
  | .active => if before = .active then Option.none else some .started
  | .ended => if before = .ended then Option.none else some .ended
  | .superseded => if before = .active then some .ended else Option.none

theorem an_unseen_end_is_reported (before : Turn) (unseen : before ≠ .ended) :
    change before .ended = some .ended := by
  cases before <;> simp_all [change]

theorem a_started_turn_reports_its_end (after : Turn)
    (over : after = .ended ∨ after = .superseded) :
    change .active after = some .ended := by
  cases over <;> simp_all [change]

theorem a_request_replaced_before_its_turn_reports_nothing :
    change .none .superseded = Option.none := rfl

theorem an_observation_is_reported_once (turn : Turn) : change turn turn = Option.none := by
  cases turn <;> rfl

end McpAdapter
