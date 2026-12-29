/-! When the desktop withdraws a notification it delivered, because everything
it announced has been seen (`ui/lib/notify/withdraw.ts`, fed by
`ui/lib/notify/pace.ts` and `ui/lib/notify/watch.ts`; the macOS shell removes
it in `bridge/notifications.rs`).

The main window keeps a ledger of the notices it delivered for the fleet, each
with what it announces: a session's request that finished or failed. A notice
is withdrawn once everything in its latest post has been seen, and never
re-posted with what is left, since posting again presents the banner again. A
notice that took another's place answers only for its own post. What an event
announces that is already seen when it is told is not told at all, so nothing
is posted only to be withdrawn at once.

A session is seen through its seen mark, which any window keeps while the
session is on screen (`SessionShown.keepsSeen`). A worker's failure is
announced under the session that started it, which shows it; that session's
mark counts only once it moved after the post.

External premise: the system's notification centre applies one app's
requests in the order the app made them, so a withdrawal made before a post
under the same id never removes that post.

External premise: a look in another window reaches the main window as a
`storage` event (`tla/SeenStoreWindows.tla`); without it a notice stays until
the main window itself reads the change. -/

namespace ClientShell.NoticeWithdrawal

/-- Whether the session request a notice announced has been seen. `marked`:
the session has a seen mark. `same`: the mark is on the announced request.
`done`: the mark says that request had ended when it was on screen. `moved`:
the mark is on a different request than when the notice was posted, so the
session was on screen after it. `after`: the notice announces the request
through another session that shows it (a worker's failure, under the session
that started it), whose mark on its own request may be from before the
failure; only a mark that moved after the post shows it.

A session seen only while the request still ran has not shown its end; a mark
left from before the post shows nothing of it. When the event is told there is
no post yet (`moved` false), so it is told unless its mark is already on its
own request and done, and one announced through another session is always
told. -/
def sessionSeen (marked same done moved after : Bool) : Bool :=
  marked && (if same && !after then done else moved)

/-- A notice is withdrawn once everything it announces has been seen. A notice
that announces nothing stays. -/
def withdraws (seen : List Bool) : Bool :=
  !seen.isEmpty && seen.all id

/-- How the system answered a post: it took it, refused it, or did not answer
in time, after which it may still show it or not. -/
inductive Outcome where
  | taken
  | failed
  | unanswered
  deriving DecidableEq, Repr

/-- What the ledger holds once `posts` settled in order, each a notice, its
place, how the system answered it, and what it announces as seen or not. A
post the system took retires what its place held, whether that was taken
before the post started or after; a post that failed leaves its place as it
was, so the notice the place still shows stays in the ledger. A post the
system did not answer in time may yet be shown in its place, so it retires
what its place held without being held itself: a withdrawal under the place
could remove it, and what it announces is not known to be seen. -/
def held : List (Nat × Nat × Outcome × List Bool) → List (Nat × List Bool)
  | [] => []
  | (notice, place, outcome, seen) :: later =>
    if outcome != .taken ||
        later.any (fun post => post.2.2.1 != .failed && post.2.1 == place)
    then held later
    else (notice, seen) :: held later

/-- The notices a sweep withdraws from the ledger. -/
def swept (delivered : List (Nat × List Bool)) : List Nat :=
  (delivered.filter (withdraws ·.2)).map (·.1)

/-- The notices a sweep leaves in the ledger. -/
def kept (delivered : List (Nat × List Bool)) : List (Nat × List Bool) :=
  delivered.filter (!withdraws ·.2)

theorem withdrawn_exactly_when_all_seen (seen : List Bool) :
    withdraws seen = true ↔ seen ≠ [] ∧ ∀ s ∈ seen, s = true := by
  cases seen <;> simp [withdraws]

/-- One thing not yet seen keeps the whole notice, however much else it names
was seen. -/
theorem never_withdrawn_while_one_is_unseen (seen : List Bool) (unseen : false ∈ seen) :
    withdraws seen = false := by
  cases h : withdraws seen
  · rfl
  · have := ((withdrawn_exactly_when_all_seen seen).mp h).2 false unseen
    contradiction

theorem a_notice_about_nothing_stays : withdraws [] = false := rfl

/-- A sweep removes what it withdraws, so a later sweep never withdraws it
again. -/
theorem nothing_is_withdrawn_twice (delivered : List (Nat × List Bool)) :
    swept (kept delivered) = [] := by
  simp [swept, kept, List.filter_filter]

/-- Every notice a sweep keeps names something unseen, or nothing at all. -/
theorem every_kept_notice_has_one_unseen (delivered : List (Nat × List Bool))
    (entry : Nat × List Bool) (mem : entry ∈ kept delivered) :
    entry.2 = [] ∨ false ∈ entry.2 := by
  simp only [kept, List.mem_filter, Bool.not_eq_true'] at mem
  have := mem.2
  rcases entry with ⟨_, seen⟩
  cases seen with
  | nil => exact .inl rfl
  | cons s rest =>
    right
    have notAll : (s :: rest).all id = false := by simpa [withdraws] using this
    obtain ⟨x, mx, hx⟩ := List.all_eq_false.mp notAll
    cases x
    · exact mx
    · simp at hx

/-- The ledger names only notices that were posted. -/
theorem held_names_only_posted (posts : List (Nat × Nat × Outcome × List Bool))
    (entry : Nat × List Bool) (mem : entry ∈ held posts) :
    entry.1 ∈ posts.map (·.1) := by
  induction posts with
  | nil => simp [held] at mem
  | cons post later ih =>
    rcases post with ⟨notice, place, outcome, seen⟩
    simp only [held] at mem
    split at mem
    · exact List.mem_cons_of_mem _ (ih mem)
    · rcases List.mem_cons.mp mem with rfl | rest
      · exact List.mem_cons_self _ _
      · exact List.mem_cons_of_mem _ (ih rest)

/-- A notice that a later post replaced, or may have replaced, leaves the
ledger, so no sweep withdraws the notice that took its place on its behalf. -/
theorem a_replaced_post_is_never_withdrawn (notice place : Nat) (outcome : Outcome)
    (seen : List Bool) (later : List (Nat × Nat × Outcome × List Bool))
    (replaced : later.any (fun post => post.2.2.1 != .failed && post.2.1 == place) = true)
    (distinct : notice ∉ later.map (·.1)) :
    notice ∉ swept (held ((notice, place, outcome, seen) :: later)) := by
  intro mem
  simp only [swept, held, replaced, Bool.or_true, if_true, List.mem_map,
    List.mem_filter] at mem
  obtain ⟨entry, ⟨inHeld, _⟩, rfl⟩ := mem
  exact distinct (held_names_only_posted later entry inHeld)

/-- A post the system did not answer in time is never withdrawn: nothing says
what it shows is seen. -/
theorem an_unanswered_post_is_never_withdrawn (notice place : Nat) (seen : List Bool)
    (later : List (Nat × Nat × Outcome × List Bool))
    (distinct : notice ∉ later.map (·.1)) :
    notice ∉ swept (held ((notice, place, .unanswered, seen) :: later)) := by
  intro mem
  simp only [swept, held, List.mem_map, List.mem_filter] at mem
  obtain ⟨entry, ⟨inHeld, _⟩, rfl⟩ := mem
  exact distinct (held_names_only_posted later entry (by simpa using inHeld))

/-- A post that failed leaves the notice its place showed in the ledger: while
every later post under the place failed, the earlier notice is still held, and
is withdrawn once all it announces is seen. -/
theorem a_failed_post_keeps_what_its_place_held (notice place : Nat) (seen : List Bool)
    (later : List (Nat × Nat × Outcome × List Bool))
    (allFailed : later.any (fun post => post.2.2.1 != .failed && post.2.1 == place) = false) :
    (notice, seen) ∈ held ((notice, place, .taken, seen) :: later) := by
  simp [held, allFailed]

/-- A session with no seen mark has not been seen. -/
theorem an_unmarked_session_is_unseen (same done moved after : Bool) :
    sessionSeen false same done moved after = false := rfl

/-- A mark on another request that has not moved since the post is from
before it, and shows nothing of the announced request. -/
theorem a_mark_from_before_is_unseen (marked done after : Bool) :
    sessionSeen marked false done false after = false := by
  cases marked <;> cases after <;> rfl

/-- A session on screen only while the announced request still ran has not
shown how it ended. -/
theorem seen_only_while_it_ran_is_unseen (marked moved : Bool) :
    sessionSeen marked true false moved false = false := by
  cases marked <;> rfl

/-- A notice announced through another session is told whatever that
session's mark says, and stays until the mark moves after the post: a starter
seen before its worker failed has not shown the failure. -/
theorem a_mark_that_has_not_moved_never_shows_what_came_after
    (marked same done : Bool) :
    sessionSeen marked same done false true = false := by
  cases marked <;> cases same <;> rfl

end ClientShell.NoticeWithdrawal
