import Proofs.Clients.ClientShell.NoticeWithdrawal
import Proofs.Conformance.Family

namespace ClientShell.NoticeWithdrawal

attribute [conformance_function] sessionSeen

deriving instance Lean.ToJson for Outcome

/-- A session request a notice announces, as its mark stands at the sweep. -/
structure SessionLook where
  marked : Bool
  same : Bool
  done : Bool
  moved : Bool
  after : Bool
  deriving Lean.ToJson

/-- One notice posted: the place it was posted under, how the system
answered it, and what it announces. -/
structure Post where
  place : Nat
  outcome : Outcome
  sessions : List SessionLook
  deriving Lean.ToJson

/-- Notices posted in order, each settled before the next, numbered by
position. -/
structure Ledger where
  name : String
  posts : List Post
  deriving Lean.ToJson

def Post.seen (post : Post) : List Bool :=
  post.sessions.map (fun s => sessionSeen s.marked s.same s.done s.moved s.after)

private def seen : SessionLook :=
  { marked := true, same := true, done := true, moved := true, after := false }
private def running : SessionLook := { seen with done := false }
private def unmarked : SessionLook := { seen with marked := false }
private def fromBefore : SessionLook := { seen with same := false, moved := false }
private def movedOn : SessionLook := { seen with same := false }
private def starterSeenBefore : SessionLook := { seen with moved := false, after := true }
private def starterSeenAfter : SessionLook := { seen with same := false, after := true }

private def finished (place : Nat) (sessions : List SessionLook) : Post :=
  { place, outcome := .taken, sessions }

private def ledgers : List Ledger :=
  [ { name := "an_empty_ledger_withdraws_nothing", posts := [] }
  , { name := "a_seen_session_is_withdrawn", posts := [finished 0 [seen]] }
  , { name := "a_summary_with_one_unseen_stays"
    , posts := [finished 0 [seen, running, seen]] }
  , { name := "a_summary_all_seen_is_withdrawn"
    , posts := [finished 0 [seen, movedOn, seen]] }
  , { name := "a_starter_seen_before_the_post_stays"
    , posts := [finished 0 [starterSeenBefore]] }
  , { name := "a_starter_seen_after_the_post_is_withdrawn"
    , posts := [finished 0 [starterSeenAfter]] }
  , { name := "a_mark_from_before_stays", posts := [finished 0 [fromBefore]] }
  , { name := "a_replaced_place_answers_only_for_its_own_post"
    , posts := [finished 0 [seen], finished 0 [unmarked]] }
  , { name := "a_failed_post_keeps_the_notice_before_it"
    , posts := [finished 0 [seen], { finished 0 [unmarked] with outcome := .failed }] }
  , { name := "an_unanswered_post_retires_its_place_and_is_never_withdrawn"
    , posts := [finished 0 [seen], { finished 0 [seen] with outcome := .unanswered }] }
  , { name := "a_notice_about_nothing_stays", posts := [finished 2 []] }
  , { name := "a_mix_withdraws_what_was_seen"
    , posts :=
        [ finished 0 [unmarked]
        , finished 1 [movedOn]
        , { place := 2, outcome := .taken, sessions := [movedOn, running] }
        , { finished 3 [seen] with outcome := .failed }
        , { finished 4 [seen] with outcome := .unanswered }
        , finished 0 [seen, seen] ] } ]

/-- The notices a sweep withdraws once each ledger's looks are in, over
ledgers mixing seen and unseen sessions, places taken over, and posts that
failed or went unanswered. -/
@[conformance_family]
def sweeps : Conformance.Family Ledger (List Nat) where
  inputs := ledgers
  model := fun ledger =>
    swept (held ((List.range ledger.posts.length).zip ledger.posts |>.map
      fun (n, post) => (n, post.place, post.outcome, post.seen)))

end ClientShell.NoticeWithdrawal
