import Proofs.Clients.ClientShell.NotifyLength
import Proofs.Conformance.Family

namespace ClientShell.NotifyLength

attribute [conformance_function] known

deriving instance Lean.ToJson for Kind
deriving instance Lean.ToJson for Known

/-- One event as the watcher asks about it; `ran` in milliseconds. -/
structure Event where
  kind : Kind
  minimum : Nat
  ran : Option Nat
  deriving Lean.ToJson

/-- Every kind, under each minimum the person can pick, for unmeasured turns
and lengths on either side of each minimum and exactly on it. -/
@[conformance_family]
def turns : Conformance.Family Event Bool where
  inputs :=
    [Kind.finished, .failed, .question, .mailbox].flatMap fun kind =>
      [0, 30, 60, 300].flatMap fun minimum =>
        [none, some 0, some 29999, some 30000, some 30001, some 59999, some 60000,
          some 60001, some 299999, some 300000, some 300001].map fun ran =>
            { kind, minimum, ran }
  model := fun event => heldBack event.kind event.minimum event.ran

/-- One session in one view of the fleet, at `time` milliseconds: whether the
view lists it, whether its node reads connected, whether it is at work, and
the request it shows. -/
structure View where
  time : Nat
  present : Bool
  connected : Bool
  atWork : Bool
  request : Nat
  deriving Lean.ToJson

/-- Views of one session in order, from the first the watcher sees; the last
shows its turn ended. -/
structure Trace where
  name : String
  views : List View
  deriving Lean.ToJson

def View.known (prev : View) : Known :=
  ClientShell.NotifyLength.known prev.present prev.connected (prev.present && prev.atWork)

/-- The start held for the session after `view`, given the view before it and
the start held after that. -/
def heldAfter (prev : View) (held : Option Nat) (view : View) : Option Nat :=
  if view.present && view.atWork then startOf prev.known held view.time else none

def lengthAt : View → Option Nat → List View → Option Nat
  | _, _, [] => none
  | prev, held, [last] => ranOf prev.known held prev.time last.time
  | prev, held, view :: later => lengthAt view (heldAfter prev held view) later

/-- How long the session worked by its last view, as the app can tell. -/
def lengthOf : List View → Option Nat
  | [] => none
  | first :: later => lengthAt first none later

private def idle (time : Nat) (request : Nat := 1) : View :=
  { time, present := true, connected := true, atWork := false, request }
private def working (time request : Nat) : View :=
  { time, present := true, connected := true, atWork := true, request }

private def traces : List Trace :=
  [ { name := "a_turn_seen_from_start_to_end"
    , views := [idle 0, working 1000 2, idle 41000 2] }
  , { name := "a_turn_at_work_when_watching_began"
    , views := [working 0 1, idle 5000 1] }
  , { name := "a_session_first_seen_at_work"
    , views := [{ idle 0 with present := false }, working 1000 1, working 2000 1, idle 3000 1] }
  , { name := "a_turn_first_seen_after_a_disconnect"
    , views := [idle 0, { idle 1000 with connected := false }, working 1201000 2,
        idle 1211000 2] }
  , { name := "a_turn_begun_while_connected_seen_on_after_a_disconnect"
    , views := [idle 0, working 1000 2, { working 60000 2 with connected := false },
        working 1200000 3, idle 1210000 3] }
  , { name := "work_running_on_into_a_follow_up"
    , views := [idle 0, working 1000 2, working 601000 3, idle 621000 3] }
  , { name := "a_turn_begun_and_ended_between_two_views"
    , views := [idle 0, idle 20000 2] }
  , { name := "a_turn_begun_and_ended_while_disconnected"
    , views := [{ idle 0 with connected := false }, idle 20000 2] }
  , { name := "a_turn_after_one_seen_ended"
    , views := [idle 0, working 1000 2, idle 11000 2, working 12000 3, idle 52000 3] } ]

/-- How long a session worked by the view showing its turn ended, over traces
through reconnects, follow-ups, sessions first seen at work and turns begun
and ended between views. -/
@[conformance_family]
def lengths : Conformance.Family Trace (Option Nat) where
  inputs := traces
  model := fun trace => lengthOf trace.views

end ClientShell.NotifyLength
