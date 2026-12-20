/-! Whether the desktop app stays quiet about a session's turn that finished
without working longer than the person's minimum (`ui/lib/notify/length.ts`,
asked by `ui/lib/notify/watch.ts` for each event before it is told), and how
the app measures how long a session worked.

The person picks the minimum on this device, Off by default; the setting reads
"Only after working longer than". It is a decision about one event, apart from
whether and how the app tells (`ClientShell.NotifyPermission.notifyDue`): an
event held back here is never told, offered or summed up, and is not told later
either.

The app measures a session's stretch of work between views of the fleet. A
session counts as at work while its latest request waits to be claimed or
runs. A follow-up or a wake is queued behind the running request and shown
once that one ends, so the fleet may go from one request at work straight to
the next; the stretch goes on across them.

External premise: while a node reads connected, each view of the fleet
reaches the app soon after the node wrote it, so the time between two views
is about the time between the states they show. A node that is not connected
keeps its rows as they were, and they say nothing of what began meanwhile.
The app itself is not watched: while it is suspended (a computer asleep)
with its connection to the node kept, no view reaches it, and on waking the
view before still reads connected. A turn that began during the sleep and is
first seen at work on waking is measured from the wake, so one that ends soon
after may be held back though it worked longer. -/

namespace ClientShell.NotifyLength

/-- What an event the app tells about is: a session's turn that finished or
failed, a question an agent asked, or a new mailbox item. -/
inductive Kind where
  | finished
  | failed
  | question
  | mailbox
  deriving DecidableEq, Repr

/-- What the view before this one says of when a session's current stretch of
work began. -/
inductive Known where
  /-- it was at work then: the stretch began when the start held for it says,
  whatever request it is on now -/
  | carried
  /-- it was there, not at work, and its node read connected: the stretch
  began after that view -/
  | fromView
  /-- it was not there, or its node did not read connected: its rows may be
  stale, so nothing is known of when the stretch began -/
  | unknown
  deriving DecidableEq, Repr

/-- What the app knows of when a session's stretch of work began, from the
view before. `sessionBefore`: the session was in that view. `connectedBefore`:
its node read connected in it. `atWorkBefore`: the session was at work in it.

A session already at work keeps the start held for it, so work that runs on
into a follow-up or a wake is measured whole. A session first seen at work
after a view in which its node did not read connected, or in which it was not
listed at all (the first view the app watched, or a session syncing in
mid-turn), has no known start. -/
def known (sessionBefore connectedBefore atWorkBefore : Bool) : Known :=
  if atWorkBefore then .carried
  else if sessionBefore && connectedBefore then .fromView
  else .unknown

/-- When a session now seen at work began its stretch, in milliseconds: the
start held for it (`held`), the time of this view (`now`) when it began after
the view before, or none. -/
def startOf (known : Known) (held : Option Nat) (now : Nat) : Option Nat :=
  match known with
  | .carried => held
  | .fromView => some now
  | .unknown => none

/-- How long a session now seen ended worked, in milliseconds, as far as the
app can tell: since the start held for it; at most since the view before
(`before`) when it began and ended between the two views; none when nothing is
known of its start. -/
def ranOf (known : Known) (held : Option Nat) (before now : Nat) : Option Nat :=
  match known with
  | .carried => held.map (now - ·)
  | .fromView => some (now - before)
  | .unknown => none

/-- `minimum`: the setting, in whole seconds; 0 is Off. `ran`: how long the
session worked, in milliseconds, or at most that long (`ranOf`); `none` when
the app cannot tell.

Only a finished turn is held back: a failure or a question needs the person
however soon it came, and a mailbox item is not a turn. A turn whose length is
unknown is told rather than guessed short. A turn of exactly the minimum did
not work longer than it, so it is held back; Off holds nothing back. -/
def heldBack (kind : Kind) (minimum : Nat) (ran : Option Nat) : Bool :=
  match kind, ran with
  | .finished, some ms => decide (0 < minimum ∧ ms ≤ minimum * 1000)
  | _, _ => false

/-- Failures, questions and mailbox items are never held back. -/
theorem only_a_finished_turn_is_held_back (kind : Kind) (minimum : Nat) (ran : Option Nat) :
    heldBack kind minimum ran = true → kind = .finished := by
  cases kind <;> cases ran <;> simp [heldBack]

/-- With the minimum Off, every event is told as before. -/
theorem off_holds_nothing_back (kind : Kind) (ran : Option Nat) :
    heldBack kind 0 ran = false := by
  cases kind <;> cases ran <;> simp [heldBack]

/-- A turn whose length the app cannot tell is told, whatever the minimum. -/
theorem an_unmeasured_turn_is_told (kind : Kind) (minimum : Nat) :
    heldBack kind minimum none = false := by
  cases kind <;> rfl

/-- Held back exactly when the minimum is on and a finished turn worked no
longer than it. -/
theorem held_back_iff (kind : Kind) (minimum : Nat) (ran : Option Nat) :
    heldBack kind minimum ran = true ↔
      kind = .finished ∧ 0 < minimum ∧ ∃ ms, ran = some ms ∧ ms ≤ minimum * 1000 := by
  cases kind <;> cases ran <;> simp [heldBack]

/-- A turn of exactly the minimum did not work longer than it. -/
theorem a_turn_of_exactly_the_minimum_is_held_back (minimum : Nat) (on : 0 < minimum) :
    heldBack .finished minimum (some (minimum * 1000)) = true := by
  simp [heldBack, on]

/-- A turn a moment longer than the minimum is told. -/
theorem a_turn_longer_than_the_minimum_is_told (minimum : Nat) :
    heldBack .finished minimum (some (minimum * 1000 + 1)) = false := by
  simp [heldBack]

/-- Raising the minimum holds back every turn the lower one did. -/
theorem a_longer_minimum_holds_back_no_fewer (kind : Kind) (minimum longer : Nat)
    (ran : Option Nat) (h : minimum ≤ longer) :
    heldBack kind minimum ran = true → heldBack kind longer ran = true := by
  cases kind <;> cases ran <;> simp [heldBack]
  intro on le
  exact ⟨by omega, Nat.le_trans le (Nat.mul_le_mul_right 1000 h)⟩

/-- Work that runs on keeps its start, across requests. -/
theorem work_running_on_keeps_its_start (sessionBefore connectedBefore : Bool) :
    known sessionBefore connectedBefore true = .carried := rfl

/-- A view in which the node did not read connected says nothing of when work
began, so a turn first seen after it is unmeasured. -/
theorem a_stale_view_knows_no_start (sessionBefore : Bool) :
    known sessionBefore false false = .unknown := by
  cases sessionBefore <;> rfl

/-- A session the view before did not list has no known start. -/
theorem a_session_first_seen_has_no_start (connectedBefore : Bool) :
    known false connectedBefore false = .unknown := by
  cases connectedBefore <;> rfl

theorem an_unknown_start_is_unmeasured (held : Option Nat) (before now : Nat) :
    ranOf .unknown held before now = none := rfl

end ClientShell.NotifyLength
