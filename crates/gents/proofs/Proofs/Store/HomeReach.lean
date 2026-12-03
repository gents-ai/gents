/-! Where the account's other devices reach a shared home's device. Each
device's node listens for the others on a port the system picked at the home's
first start, the home keeps that port, and its device list names the device at
the address the others dial. -/

namespace HomeReach

/-- The port a start asks its listener for. -/
inductive Port where
  /-- The port an earlier start bound. -/
  | kept
  /-- One the system picks. -/
  | fresh
  deriving DecidableEq, Repr

/-- Decision: a start listens on the port the home keeps while nothing else
holds it, and otherwise on one the system picks, which the home keeps from
then on. A home whose port another program took opens; it is never refused
for it. External premise: the system picks a port for a listener bound to
port 0 and the node reports the port it bound. -/
def listenPort (kept free : Bool) : Port :=
  if kept && free then .kept else .fresh

theorem a_kept_free_port_is_listened_on_again : listenPort true true = .kept := rfl

theorem a_taken_port_is_never_asked_for (kept : Bool) : listenPort kept false = .fresh := by
  cases kept <;> rfl

theorem a_first_start_takes_a_port_the_system_picks (free : Bool) :
    listenPort false free = .fresh := by
  cases free <;> rfl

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
