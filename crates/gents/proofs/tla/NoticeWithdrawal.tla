---- MODULE NoticeWithdrawal ----
\* lean: none
\* crates: gents-desktop-tauri
\* models: ClientShell.NoticeWithdrawal.withdraws, ClientShell.NoticeWithdrawal.held
\* paths: apps/gents-desktop/src/ui/lib/notify/withdraw.ts, apps/gents-desktop/src/ui/lib/notify/platform.ts, apps/gents-desktop/src/ui/lib/notify/pace.ts
(***************************************************************************)
(* The desktop's main window withdrawing a notification it delivered once  *)
(* everything the notice announces was seen (`ui/lib/notify/withdraw.ts`), *)
(* against posts that take the notice's place in the system's             *)
(* notification centre under the same id. One place here; post n          *)
(* announces things 1..n, so each post is a summary that grows, and takes  *)
(* the place of the one before it. A post may fail.                       *)
(*                                                                          *)
(* Actors and their atomic steps:                                          *)
(*  - PostStart(n): the teller starts post n under the place; its call is  *)
(*    queued for the id (`platform.ts`).                                   *)
(*  - Send: the view hands the id's next call to the shell, once the one   *)
(*    before was answered (the per-id chain). No wait lets a call go       *)
(*    early.                                                               *)
(*  - Arrive(i): a call reaches the shell, which makes it on the centre;   *)
(*    concurrent calls may arrive in any order. A withdrawal is answered   *)
(*    as it is made.                                                       *)
(*  - Apply(i): the centre applies a call: a post is added as pending, or  *)
(*    fails, and is answered; a withdrawal removes the delivered notice    *)
(*    and the pending one under the id.                                    *)
(*  - Deliver: the centre moves the pending notice to its delivered list.  *)
(*  - Settle(n): the ledger hears how post n went, in any order: one the   *)
(*    centre took and newer than any it recorded becomes the place's      *)
(*    entry (Lean `NoticeWithdrawal.held`); a failed one changes nothing.  *)
(*    The ledger then sweeps.                                              *)
(*  - Timeout(n): the teller stops waiting for post n, which the centre    *)
(*    has not answered (`CALL_HOLDS_ID`); the post may still be queued, on *)
(*    its way or later shown. The ledger hears it unanswered: it retires   *)
(*    what the place held and is not held itself (Lean                     *)
(*    `NoticeWithdrawal.held`), then sweeps. The code also moves the place *)
(*    to an id of its own; later posts there are another instance of this *)
(*    spec, so here posts may go on under the same id, which only adds     *)
(*    interleavings. A withdrawal's caller that stops waiting changes      *)
(*    nothing the ledger holds.                                            *)
(*  - See(t): main hears that t was seen, here or in another window, and   *)
(*    sweeps.                                                              *)
(*  - Sweep: while no post under the place is settling, the ledger         *)
(*    withdraws its entry once it `Withdraws` (Lean                        *)
(*    `NoticeWithdrawal.withdraws`, restated) and queues the call.         *)
(*  - Dismiss: the person dismisses the notice in the centre.              *)
(*                                                                          *)
(* External premise (`CentreInOrder`): the centre applies one app's        *)
(* requests in the order the app made them.                                *)
(*                                                                          *)
(* `NeverWithdrawnUnseen`: a withdrawal never removes a notice, delivered  *)
(* or pending, that announces something unseen. `WithdrawnOnceSeen`: while *)
(* every post is answered in time, a notice shown with everything it       *)
(* announces seen is eventually gone; a post left unanswered may leave the *)
(* place's last notice to the person.                                      *)
(*                                                                          *)
(* GREEN `MCNoticeWithdrawal`. RED, one per safeguard, each failing:       *)
(* `SweepWhileSettling` (a place is swept while a post under it settles),  *)
(* `AnyPostKept` (a post that settles after a newer one becomes the        *)
(* entry), `Unchained` (a call goes before the one before it was           *)
(* answered), `DeliveredOnly` (a withdrawal leaves the pending notice),    *)
(* `NoSweepAfterPost` (no sweep once a post settles) and                   *)
(* `UnansweredKept` (an unanswered post counts as failed, so the place     *)
(* keeps its entry, whose withdrawal then waits behind the post and        *)
(* removes it). RED for the premise: `CentreOutOfOrder` (the centre        *)
(* applies the app's calls in any order).                                  *)
(***************************************************************************)
EXTENDS Naturals, Sequences

CONSTANTS
  Posts,                \* how many posts take the place in turn
  SuspendWhileSettling, \* no sweep of a place while a post under it settles
  LatestOnly,           \* only a post newer than the entry replaces it
  Chain,                \* one call per id at a time, each once the last was answered
  CentreInOrder,        \* premise: the centre applies calls in the order made
  RemovePending,        \* a withdrawal also removes the pending notice
  SweepAfterSettle,     \* the ledger sweeps once a post settles
  ForgetUnanswered      \* an unanswered post retires what its place held

PostIds == 1..Posts
Things == 1..Posts
None == 0

Announces(n) == 1..n

VARIABLES
  started,   \* posts the teller started
  settling,  \* posts started whose outcome the ledger has not heard
  took,      \* posts the centre took
  failed,    \* posts the centre refused
  heard,     \* posts whose outcome the ledger heard
  unanswered, \* posts the ledger heard as unanswered
  newest,    \* the newest post the ledger recorded, or None
  ledger,    \* the post the ledger holds for the place, or None
  queue,     \* calls the view made and has not handed on, oldest first
  busy,      \* a call handed on is not answered yet
  wire,      \* calls handed on that have not reached the centre
  inbox,     \* calls the centre has and has not applied, oldest first
  pending,   \* the post the centre holds under the id, not yet delivered
  centre,    \* the post the centre shows under the id, or None
  seen,      \* the things main heard were seen
  dirty,     \* something changed since the last sweep
  bad        \* a withdrawal removed a notice with something unseen

vars == <<started, settling, took, failed, heard, unanswered, newest, ledger, queue, busy, wire,
          inbox, pending, centre, seen, dirty, bad>>

Init ==
  /\ started = {}
  /\ settling = {}
  /\ took = {}
  /\ failed = {}
  /\ heard = {}
  /\ unanswered = {}
  /\ newest = None
  /\ ledger = None
  /\ queue = <<>>
  /\ busy = FALSE
  /\ wire = <<>>
  /\ inbox = <<>>
  /\ pending = None
  /\ centre = None
  /\ seen = {}
  /\ dirty = FALSE
  /\ bad = FALSE

Withdraws(n) == Announces(n) # {} /\ Announces(n) \subseteq seen

Unseen(n) == n # None /\ ~(Announces(n) \subseteq seen)

PostStart(n) ==
  /\ n \notin started
  /\ n = 1 \/ n - 1 \in started
  /\ started' = started \cup {n}
  /\ settling' = settling \cup {n}
  /\ queue' = Append(queue, <<"post", n>>)
  /\ UNCHANGED <<took, failed, heard, unanswered, newest, ledger, busy, wire, inbox, pending, centre,
                 seen, dirty, bad>>

Send ==
  /\ queue # <<>>
  /\ Chain => ~busy
  /\ wire' = Append(wire, Head(queue))
  /\ queue' = Tail(queue)
  /\ busy' = TRUE
  /\ UNCHANGED <<started, settling, took, failed, heard, unanswered, newest, ledger, inbox, pending,
                 centre, seen, dirty, bad>>

Without(s, i) == [j \in 1..(Len(s) - 1) |-> IF j < i THEN s[j] ELSE s[j + 1]]

Arrive(i) ==
  /\ i \in 1..Len(wire)
  /\ wire' = Without(wire, i)
  /\ inbox' = Append(inbox, wire[i])
  /\ busy' = IF wire[i][1] = "withdraw" THEN FALSE ELSE busy
  /\ UNCHANGED <<started, settling, took, failed, heard, unanswered, newest, ledger, queue, pending,
                 centre, seen, dirty, bad>>

Remaining(i) == /\ inbox' = Without(inbox, i)

ApplyPost(i, ok) ==
  /\ i \in 1..Len(inbox)
  /\ CentreInOrder => i = 1
  /\ inbox[i][1] = "post"
  /\ Remaining(i)
  /\ busy' = FALSE
  /\ IF ok
       THEN /\ pending' = inbox[i][2]
            /\ took' = took \cup {inbox[i][2]}
            /\ UNCHANGED failed
       ELSE /\ failed' = failed \cup {inbox[i][2]}
            /\ UNCHANGED <<pending, took>>
  /\ UNCHANGED <<started, settling, heard, unanswered, newest, ledger, queue, wire, centre, seen,
                 dirty, bad>>

ApplyWithdraw(i) ==
  /\ i \in 1..Len(inbox)
  /\ CentreInOrder => i = 1
  /\ inbox[i][1] = "withdraw"
  /\ Remaining(i)
  /\ centre' = None
  /\ pending' = IF RemovePending THEN None ELSE pending
  /\ bad' = (bad \/ Unseen(centre) \/ (RemovePending /\ Unseen(pending)))
  /\ UNCHANGED <<started, settling, took, failed, heard, unanswered, newest, ledger, queue, busy, wire,
                 seen, dirty>>

Deliver ==
  /\ pending # None
  /\ centre' = pending
  /\ pending' = None
  /\ UNCHANGED <<started, settling, took, failed, heard, unanswered, newest, ledger, queue, busy, wire,
                 inbox, seen, dirty, bad>>

Settle(n) ==
  /\ n \in (took \cup failed) \ heard
  /\ heard' = heard \cup {n}
  /\ settling' = settling \ {n}
  /\ IF n \in took /\ (~LatestOnly \/ n > newest)
       THEN /\ ledger' = n
            /\ newest' = IF n > newest THEN n ELSE newest
       ELSE UNCHANGED <<ledger, newest>>
  /\ dirty' = (dirty \/ SweepAfterSettle)
  /\ UNCHANGED <<started, took, failed, unanswered, queue, busy, wire, inbox, pending,
                 centre, seen, bad>>

Timeout(n) ==
  /\ n \in started \ (heard \cup took \cup failed)
  /\ heard' = heard \cup {n}
  /\ unanswered' = unanswered \cup {n}
  /\ settling' = settling \ {n}
  /\ IF ForgetUnanswered /\ n > newest
       THEN /\ ledger' = None
            /\ newest' = n
       ELSE UNCHANGED <<ledger, newest>>
  /\ dirty' = (dirty \/ SweepAfterSettle)
  /\ UNCHANGED <<started, took, failed, queue, busy, wire, inbox, pending, centre, seen,
                 bad>>

See(t) ==
  /\ t \notin seen
  /\ seen' = seen \cup {t}
  /\ dirty' = TRUE
  /\ UNCHANGED <<started, settling, took, failed, heard, unanswered, newest, ledger, queue, busy, wire,
                 inbox, pending, centre, bad>>

Sweep ==
  /\ dirty
  /\ dirty' = FALSE
  /\ IF /\ ledger # None
        /\ SuspendWhileSettling => settling = {}
        /\ Withdraws(ledger)
       THEN /\ ledger' = None
            /\ queue' = Append(queue, <<"withdraw", ledger>>)
       ELSE UNCHANGED <<ledger, queue>>
  /\ UNCHANGED <<started, settling, took, failed, heard, unanswered, newest, busy, wire, inbox, pending,
                 centre, seen, bad>>

Dismiss ==
  /\ centre # None
  /\ centre' = None
  /\ UNCHANGED <<started, settling, took, failed, heard, unanswered, newest, ledger, queue, busy, wire,
                 inbox, pending, seen, dirty, bad>>

PostStartStep == \E n \in PostIds : PostStart(n)
ArriveStep == \E i \in 1..Len(wire) : Arrive(i)
ApplyStep ==
  \E i \in 1..Len(inbox) : ApplyWithdraw(i) \/ \E ok \in BOOLEAN : ApplyPost(i, ok)
SettleStep == \E n \in PostIds : Settle(n)
TimeoutStep == \E n \in PostIds : Timeout(n)
SeeStep == \E t \in Things : See(t)

Next ==
  \/ PostStartStep \/ Send \/ ArriveStep \/ ApplyStep \/ Deliver \/ SettleStep
  \/ TimeoutStep \/ SeeStep \/ Sweep \/ Dismiss

Spec ==
  /\ Init
  /\ [][Next]_vars
  /\ WF_vars(Send)
  /\ WF_vars(ArriveStep)
  /\ WF_vars(ApplyStep)
  /\ WF_vars(Deliver)
  /\ WF_vars(SettleStep)
  /\ WF_vars(Sweep)

Call == ({"post", "withdraw"} \X PostIds)

TypeOK ==
  /\ started \subseteq PostIds
  /\ settling \subseteq started
  /\ took \subseteq started
  /\ failed \subseteq started
  /\ heard \subseteq started
  /\ unanswered \subseteq heard
  /\ newest \in PostIds \cup {None}
  /\ ledger \in PostIds \cup {None}
  /\ queue \in Seq(Call)
  /\ busy \in BOOLEAN
  /\ wire \in Seq(Call)
  /\ inbox \in Seq(Call)
  /\ pending \in PostIds \cup {None}
  /\ centre \in PostIds \cup {None}
  /\ seen \subseteq Things
  /\ dirty \in BOOLEAN
  /\ bad \in BOOLEAN

NeverWithdrawnUnseen == ~bad

WithdrawnOnceSeen ==
  [](unanswered = {}) =>
    \A n \in PostIds : (centre = n /\ Withdraws(n)) ~> centre # n
====
