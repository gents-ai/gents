/-! The devices a shared home's running node admits follow the list the home
stores. The stored list is written first and is what every start configures
the node with; the running node is then handed the list until it holds it.
The interleaving with a stop of the process is `tla/DeviceListSync.tla`. -/

namespace DeviceList

/-- How the running node answered a new device list. -/
inductive SetOutcome where
  | taken
  /-- The node did not answer in time, or the call was dropped: it may hold
  the list or not. -/
  | elapsed
  /-- The node will not take this list. -/
  | refused
  /-- The node is not running. -/
  | stopped
  deriving DecidableEq, Repr

inductive Next where
  | settled
  /-- Hand the node the stored list again, after a delay. -/
  | again
  /-- Take the change back out of the stored list. -/
  | withdraw
  deriving DecidableEq, Repr

/-- Decision: what follows an answer. A change the running node did not take
is taken back while the process that made it still runs; a process that ends
first leaves it stored, and the next start configures the node with it.
External premise: a node that refuses a list keeps the one it held, and a node
handed the list it already holds takes it again, so asking twice is harmless. -/
def afterSet : SetOutcome → Next
  | .taken => .settled
  | .elapsed => .again
  | .refused => .withdraw
  | .stopped => .withdraw

theorem only_an_unanswered_set_is_asked_again (outcome : SetOutcome) :
    afterSet outcome = .again ↔ outcome = .elapsed := by
  cases outcome <;> simp [afterSet]

theorem a_list_the_node_took_is_never_withdrawn (outcome : SetOutcome) :
    afterSet outcome = .settled ↔ outcome = .taken := by
  cases outcome <;> simp [afterSet]

def retryBaseMs : Nat := 250
def retryCeilingMs : Nat := 30000

/-- Decision: the delay before the `attempt`-th repeat doubles from a quarter
of a second and stops growing at thirty seconds. -/
def retryDelayMs (attempt : Nat) : Nat :=
  min (retryBaseMs * 2 ^ attempt) retryCeilingMs

theorem the_delay_never_exceeds_its_ceiling (attempt : Nat) :
    retryDelayMs attempt ≤ retryCeilingMs := Nat.min_le_right _ _

theorem the_first_repeat_waits_the_base : retryDelayMs 0 = retryBaseMs := by decide

end DeviceList
