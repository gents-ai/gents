/-! Where the account's other devices reach a shared home's device. Each
device's node listens for the others on a port the system picked at the home's
first start, or the one a joining device's request named, the home keeps that port, and its device list names the device at
the address the others dial. -/

namespace HomeReach

/-- The port a start asks its listener for. -/
inductive Port where
  /-- The port an earlier start bound, or the one a joining device's request
  named. -/
  | kept
  /-- One the system picks. -/
  | fresh
  /-- The port an earlier start bound, which another program holds: the start
  waits for it and takes no other. -/
  | awaited
  deriving DecidableEq, Repr

/-- Decision: a start listens on the port the home keeps while nothing else
holds it. A device the account's other devices dial at its listed address,
the active device of a home that lists a backup, keeps that port when another
program holds it (owner's decision of 2026-12-03): its backups keep dialing
the listed address and nothing tells them of another, so the start waits for
the port, the open ends with the port named once the wait is over
(`waitDelayMs`), and the home lists the device where it did. A device nobody
dials there, in a home that lists no backup or a backup, which dials the
active device itself, takes a port the system picks, which the home keeps
from then on; it is never refused for its port. External premise: the system
picks a port for a listener bound to port 0 and the node reports the port it
bound. -/
def listenPort (kept free dialed : Bool) : Port :=
  if !kept then .fresh
  else if free then .kept
  else if dialed then .awaited
  else .fresh

theorem a_kept_free_port_is_listened_on_again (dialed : Bool) :
    listenPort true true dialed = .kept := by
  cases dialed <;> rfl

theorem a_dialed_device_never_takes_another_port (free : Bool) :
    listenPort true free true ≠ .fresh := by
  cases free <;> simp [listenPort]

theorem a_taken_port_nobody_dials_is_never_asked_for (kept : Bool) :
    listenPort kept false false = .fresh := by
  cases kept <;> rfl

theorem a_first_start_takes_a_port_the_system_picks (free dialed : Bool) :
    listenPort false free dialed = .fresh := by
  cases free <;> cases dialed <;> rfl

theorem only_a_held_port_others_dial_is_awaited (kept free dialed : Bool) :
    listenPort kept free dialed = .awaited ↔ kept = true ∧ free = false ∧ dialed = true := by
  cases kept <;> cases free <;> cases dialed <;> simp [listenPort]

/-- Decision: a start whose listener could not bind the port it asked for,
because another program held it, starts once more on a port the system picks
when it asked for the kept port and nobody dials the device there. The refused
bind is the observation that the port is not free (`listenPort` with
`free := false`), made by the bind itself: a device nobody dials asks for its
kept port without looking first, since a look leaves the port free for any
program to take before the node binds it (#4978). A dialed device looks and
waits for its port before it starts (`waitDelayMs`), and a bind refused after
that ends the open with the listener named; its next open waits again. A start
that asked for a port the system picks is not started again. External premise:
a listener bound to port 0 is refused only when the system has no port to
give. -/
def restartsFresh (asked : Port) (dialed : Bool) : Bool :=
  asked == .kept && !dialed

theorem a_refused_kept_port_restarts_as_a_held_one_is_decided (dialed : Bool) :
    restartsFresh .kept dialed = true ↔ listenPort true false dialed = .fresh := by
  cases dialed <;> simp [restartsFresh, listenPort]

theorem a_dialed_device_never_restarts_on_another_port (asked : Port) :
    restartsFresh asked true = false := by
  cases asked <;> rfl

/-- The restart asks for a port the system picks, which is never restarted:
an open starts its node at most twice. -/
theorem a_restart_is_not_restarted (dialed : Bool) :
    restartsFresh .fresh dialed = false := rfl

def waitBaseMs : Nat := 250
def waitRepeats : Nat := 4

/-- Decision: an open looks at an awaited port again after a delay that
doubles from a quarter of a second, four times, and then ends; the next open
waits again. An open therefore waits under four seconds for the port. -/
def waitDelayMs (attempt : Nat) : Option Nat :=
  if attempt < waitRepeats then some (waitBaseMs * 2 ^ attempt) else none

theorem the_wait_ends (attempt : Nat) (h : waitRepeats ≤ attempt) :
    waitDelayMs attempt = none := by
  simp [waitDelayMs, Nat.not_lt.mpr h]

theorem an_open_waits_under_four_seconds :
    ((List.range waitRepeats).filterMap waitDelayMs).sum = 3750 := by decide

/-- What a home keeps of where its device is reached: the listener its node
bound last, and the address its device list names this device at. Addresses
are abstract naturals. -/
structure Kept where
  listen : Option Nat
  listed : Nat
  deriving DecidableEq, Repr

/-- Decision: once its node runs, a home keeps the listener the node bound
and lists its device at the address the host stated for it, and at the bound
listener when the host stated none. The stated address is the owner's word
that a forwarder carries it to the listener; nothing derives it. -/
def follow (stated : Option Nat) (bound : Nat) (_ : Kept) : Kept :=
  { listen := some bound, listed := stated.getD bound }

theorem a_stated_address_is_the_listed_one (stated bound : Nat) (kept : Kept) :
    (follow (some stated) bound kept).listed = stated := rfl

theorem without_a_stated_address_the_listener_is_listed (bound : Nat) (kept : Kept) :
    (follow none bound kept).listed = bound := rfl

theorem the_bound_listener_is_kept (stated : Option Nat) (bound : Nat) (kept : Kept) :
    (follow stated bound kept).listen = some bound := rfl

/-- A home that already keeps what its node bound is not rewritten. -/
theorem following_again_changes_nothing (stated : Option Nat) (bound : Nat) (kept : Kept) :
    follow stated bound (follow stated bound kept) = follow stated bound kept := rfl

/-- The kind of host an address names. -/
inductive Host where
  | loopback
  | unspecified
  | other
  deriving DecidableEq, Repr

/-- Who can dial an address, by its form alone. -/
inductive Reach where
  /-- Only programs on this machine. -/
  | thisMachine
  /-- Nobody: it names no host. -/
  | nobody
  /-- Other machines, where the network carries them there. -/
  | otherMachines
  deriving DecidableEq, Repr

/-- What a home reports of the address it lists its device at. External
premise: nothing tells a device whether another machine's connection to its
listed address arrives, so only the address's form is reported. -/
def reach : Host → Reach
  | .loopback => .thisMachine
  | .unspecified => .nobody
  | .other => .otherMachines

theorem only_a_named_host_reaches_other_machines (host : Host) :
    reach host = .otherMachines ↔ host = .other := by
  cases host <;> simp [reach]

end HomeReach
