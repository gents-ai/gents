/-! Whether the desktop marks its menu bar icon because something waits on
the person (`ui/lib/attention.ts`, set by `hooks/menuBarMark.ts`).

The mark is calm: work that just finished is no reason to come back. It
lights while a top-level session failed and that failure has not been on
screen here. Looking clears it: a session on screen is seen
(`SessionShown.keepsSeen`, called from `keepSeen` in `hooks/desktopApp.ts`).
The menu bar menu counts the same waiting sessions (`count`), and the mark is
lit exactly while that count is above zero. -/

namespace Attention

/-- A session's latest work as the desktop names it (`stateOf`). -/
inductive Turn where
  | working
  | waiting
  | failed
  | stopped
  | finished
  deriving DecidableEq, Repr

/-- A session waits on the person when its latest request failed and that
failure has not been on screen here (`unseen`). A worker, a session another
session started, is its starter's business, so every mark has a row the
person sees; an archived session was put away. -/
def sessionWaits (turn : Turn) (worker archived unseen : Bool) : Bool :=
  turn == .failed && !worker && !archived && unseen

structure Session where
  turn : Turn
  worker : Bool
  archived : Bool
  unseen : Bool

def Session.waits (s : Session) : Bool := sessionWaits s.turn s.worker s.archived s.unseen

/-- The mark is lit while any session waits on the person. -/
def lit (sessions : List Session) : Bool :=
  sessions.any Session.waits

private theorem sessions_without_a_waiting_one (sessions : List Session)
    (quiet : ∀ s ∈ sessions, s.waits = false) : lit sessions = false :=
  List.any_eq_false.mpr fun s mem => by simp [quiet s mem]

/-- Sessions that finished, stopped or are still working never light the mark,
however many there are and whether or not they were seen. -/
theorem finished_alone_never_lights (sessions : List Session)
    (none_failed : ∀ s ∈ sessions, s.turn ≠ .failed) :
    lit sessions = false :=
  sessions_without_a_waiting_one sessions fun s mem => by
    simp [Session.waits, sessionWaits, none_failed s mem]

/-- A worker's failure never lights the mark. -/
theorem worker_failure_never_lights (sessions : List Session)
    (workers : ∀ s ∈ sessions, s.worker = true) :
    lit sessions = false :=
  sessions_without_a_waiting_one sessions fun s mem => by
    simp [Session.waits, sessionWaits, workers s mem]

/-- Failures already on screen here never light the mark. -/
theorem seen_failure_is_dark (sessions : List Session)
    (seen : ∀ s ∈ sessions, s.unseen = false) :
    lit sessions = false :=
  sessions_without_a_waiting_one sessions fun s mem => by
    simp [Session.waits, sessionWaits, seen s mem]

/-- A top-level session's failure, not yet on screen here, lights the mark
whatever else there is. -/
theorem an_unseen_failure_lights (sessions : List Session)
    (s : Session) (mem : s ∈ sessions) (failed : s.turn = .failed)
    (own : s.worker = false) (kept : s.archived = false) (unseen : s.unseen = true) :
    lit sessions = true :=
  List.any_eq_true.mpr ⟨s, mem, by simp [Session.waits, sessionWaits, failed, own, kept, unseen]⟩

/-- More sessions never put a lit mark out. -/
theorem lit_is_monotone (sessions more : List Session)
    (on : lit sessions = true) : lit (sessions ++ more) = true := by
  simp only [lit, List.any_append] at on ⊢
  simp [on]

/-- How many things wait on the person, the number the menu bar menu shows
(`attentionCount`). -/
def count (sessions : List Session) : Nat :=
  sessions.countP Session.waits

/-- The menu's row and the icon's mark never disagree: the mark is lit
exactly while the count is above zero, so the native side derives both from
the count alone. -/
theorem lit_iff_count_pos (sessions : List Session) :
    lit sessions = decide (count sessions > 0) := by
  rw [Bool.eq_iff_iff]
  simp only [lit, count, List.any_eq_true, decide_eq_true_eq, gt_iff_lt]
  rw [← List.countP_pos_iff]

/-- Everything that does not wait leaves the count where it was. -/
theorem quiet_rows_leave_the_count (sessions more : List Session)
    (quietSessions : ∀ s ∈ more, s.waits = false) :
    count (sessions ++ more) = count sessions := by
  have : more.countP Session.waits = 0 := List.countP_eq_zero.mpr fun s mem => by
    simp [quietSessions s mem]
  simp [count, List.countP_append, this]

end Attention
