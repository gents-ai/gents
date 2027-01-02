---- MODULE ProcessGroupEnd ----
\* lean: ClientShell.CommandGroup.letGo, ClientShell.CommandGroup.admits
\* crates: gents-cli
(***************************************************************************)
(* The shell ending a command's process group (`Group`, `shell/bang.rs`)   *)
(* while its processes fork.                                               *)
(*                                                                          *)
(* Actors and their atomic steps, from the code and macOS:                 *)
(*  - A member of the group: starts a fork (`Fork`), and the child joins   *)
(*    what a signal can reach only when the fork completes (`Born`). A     *)
(*    member a signal reached starts no fork, completes the one it is in,  *)
(*    then dies (`Die`). The leader may exit by itself (`Exit`). With      *)
(*    `Sleeps`, it may once enter uninterruptible sleep (`Sleep`), where   *)
(*    it neither forks nor dies until it wakes (`Wake`), if ever.          *)
(*  - The run: `kill_whole` walks the group as two steps, the list of      *)
(*    members (`Walk`) and the delivery to those still live (`Deliver`),   *)
(*    until `Quiet` walks in a row reach nobody; 0 is a single walk. It    *)
(*    reaps the leader (`Reap`) once it has let the group go. Once reaped  *)
(*    with no member left, the id may become another process's group       *)
(*    (`Take`).                                                            *)
(*  - With `Closing`, `Groups::end_all` hangs the group up (`HangUp`),     *)
(*    which the leader heeds as an `Exit` and a member may ignore, then,   *)
(*    once its grace passes, kills: it reads the recorded id (`Close`) and *)
(*    signals it (`CloseWalk`, `CloseDeliver`), holding the lock           *)
(*    throughout. The run waits for its leader to exit, then lets the      *)
(*    group go under the same lock (`Release`): after the hang-up only     *)
(*    once no member lives, and once `end_all` kills, ending the group     *)
(*    whole first: `letGo` decides, and `admits` whether a group recorded  *)
(*    late is ended.                                                       *)
(*  - With `Stopping`, the run was stopped and has sent its interrupt,     *)
(*    which the leader heeds as an `Exit` or ignores, as any member may.   *)
(*    The stop's grace runs until it is spent (`Spend`). A leader still    *)
(*    running then has its group ended whole, and the run asks to let it   *)
(*    go as one that was never stopped; one that exited before is let go   *)
(*    by `Release`, which holds the group while a member lives and ends it *)
(*    whole once the grace is spent.                                       *)
(*  - A run forgets its group under the lock, also where the forget ends   *)
(*    its walks (`Deliver`).                                               *)
(*  - With neither, the run ends the group whole from the start, as a      *)
(*    status run does, and a stop whose grace is spent on a running        *)
(*    leader. A `!` command that ends by itself while no close runs is not *)
(*    ended: its run forgets the group and what it left keeps running,     *)
(*    which no configuration models.                                       *)
(*  - `end_all` gives up on a run that still holds its group once its      *)
(*    bound passes (`GiveUp`). The run then drops the group, which signals *)
(*    it once and forgets it (`DropGroup`), and the child (`DropChild`),   *)
(*    after which its leader is reaped whenever it exits. The run declares *)
(*    them so that the group is dropped first.                             *)
(*  - With `Spawning`, the group's spawn may still be out when `end_all`   *)
(*    begins: its processes run, unrecorded, so `end_all` reaches none of  *)
(*    them until the run records it (`Record`, under the lock). A run      *)
(*    recording once `end_all` has begun signals the group there, ends it  *)
(*    whole, then asks to let it go (`Release`) as any run does. `end_all` *)
(*    returns, and the shell exits (`Quit`), only once no spawn is out and *)
(*    the group is let go.                                                 *)
(*                                                                          *)
(* `NothingLeft`: once the run has let go a group it, a stop or `end_all`  *)
(* set out to end, and was not given up on, no fork is under way and every *)
(* live process has been reached by a kill.                                *)
(* `OnlyOwnGroup`: no signal goes to the id after it became a stranger's.  *)
(* `Ends`: the run lets the group go.                                      *)
(* `QuitAfterEnd`: the shell exits only once the group was let go.         *)
(*                                                                          *)
(* The finite process set is the bound on forks; the code bounds the walks *)
(* by time (`KILL_BOUND`). Four premises: only the leader exits by itself  *)
(* (a chain of members that each fork and exit between two walks outruns   *)
(* any number of walks); only the leader may outlive its kill; `end_all`'s *)
(* bound outlasts the spawn and the kill of a leader that does not; and    *)
(* the look for a live member is one step with `Release` (the code looks   *)
(* twice and outside the lock, then decides again under the close as it is *)
(* then: a group with no live member gains none). A late run's signal      *)
(* under the lock is one step, and it asks to let go once its leader has   *)
(* exited.                                                                 *)
(*                                                                          *)
(* The signals are not told apart, so the model cannot show an interrupt   *)
(* racing the hang-up: it kills the leader alone of a group whose job      *)
(* ignores it. Nor can it show a spawn that outlasts `end_all`'s bounds,   *)
(* whose group is signalled only if the process still lives when it        *)
(* returns; a leader recorded late that sleeps through its kill (those     *)
(* configurations set no `Sleeps`); or a second command's spawn, which the *)
(* code counts.                                                            *)
(*                                                                          *)
(* GREEN `MCProcessGroupEnd`, `MCProcessGroupEndClosing`,                 *)
(* `MCProcessGroupEndSpawning`, `MCProcessGroupEndStopping` and            *)
(* `MCProcessGroupEndStoppingClosing`. RED, one safeguard removed each:    *)
(* `ForgetsStopped` (a run lets a stopped group go on seeing its leader    *)
(* exit), `NeverSpends` (the stop's grace is never spent, so what ignores  *)
(* the interrupt is waited for), `NeverGivesUp` (`end_all` never gives up  *)
(* on a run whose leader sleeps through its kill),                         *)
(* `KeepsLate` (a run records a group after `end_all` killed and waits for *)
(* its leader like any other), `QuitsEarly` (`end_all` returns while the   *)
(* spawn is out), `OneKill`, `FirstQuiet` (stop at the first walk         *)
(* that reaches nobody: a member reached earlier completes its fork and    *)
(* dies between list and delivery), `ReapFirst` (the leader reaped on      *)
(* exit, as a child's `wait` does), `NoHandoff` (a run lets a killed group *)
(* go on seeing its leader exit), `ForgetsHungUp` (a run lets a hung-up    *)
(* group go on seeing its leader exit), `Unlocked` (`end_all` signals the  *)
(* ids it read after letting the lock go) and `ChildFirst` (a run given up *)
(* on drops its child before its group).                                   *)
(***************************************************************************)
EXTENDS Naturals, LeanDecision_ClientShell_CommandGroup

CONSTANTS
  Quiet,      \* walks in a row that reach nobody before `kill_whole` stops
  ReapFirst,  \* the leader is reaped on exit, before the group is let go
  Closing,    \* `end_all` ends the group while the run waits for its leader
  Holds,      \* a run keeps a hung-up group while a member lives
  Handoff,    \* a run letting a group go while `end_all` kills ends it whole
  Locked,     \* `end_all` signals under the lock the run lets go under
  Sleeps,     \* the leader may enter uninterruptible sleep, outliving its kill
  ChildFirst, \* a run given up on drops its child before its group
  Spawning,   \* the group's spawn may be out, so unrecorded, as closing begins
  EndsLate,   \* a run recording its group after `end_all` began ends it whole
  Awaits,     \* `end_all` does not return while a spawn is out
  Stopping,   \* the run was stopped, and its grace runs
  Spends,     \* the stop's grace is spent in the end
  GivesUp     \* `end_all` gives up on a run once its bound passes

Procs == 1..3
Leader == 1
NoChild == 0

VARIABLES
  life,     \* "none" | "birth" | "live" | "gone"
  child,    \* the process each one is forking
  reached,  \* a fatal signal was delivered to it
  reaped,   \* the leader was reaped
  taken,    \* the group id is a stranger's
  hit,      \* the stranger was signalled
  whole,    \* the run is ending the group whole
  walking,  \* between a walk's list and its delivery
  listed,   \* the members the walk listed
  quiet,    \* walks in a row that reached nobody
  done,     \* the run let the group go
  closer,   \* "idle" | "hung" | "read" | "listed" | "sent"
  closing,  \* `end_all` kills
  closed,   \* the members `end_all`'s signal listed
  sleep,    \* "not yet" | "asleep" | "woken": the leader's uninterruptible sleep
  gaveUp,   \* `end_all` gave up on the run
  dropped,  \* the run dropped the child, leaving its reap
  recorded, \* the group's id is recorded
  asks,     \* the run ends the group whole, then asks to let it go
  quit,     \* `end_all` returned and the shell exited
  stop      \* "no" | "pending" | "spent": a stop of the command, and its grace

procs == <<life, child>>
walk == <<walking, listed, quiet>>
close == <<closer, closing, closed>>
ends == <<sleep, gaveUp, dropped>>
spawn == <<recorded, asks, quit>>
vars == <<procs, reached, reaped, taken, hit, whole, walk, done, close, ends, spawn, stop>>

Init ==
  /\ life = [p \in Procs |-> IF p = Leader THEN "live" ELSE "none"]
  /\ child = [p \in Procs |-> NoChild]
  /\ reached = [p \in Procs |-> FALSE]
  /\ reaped = FALSE /\ taken = FALSE /\ hit = FALSE
  /\ whole = (~Closing /\ ~Stopping)
  /\ stop = IF Stopping THEN "pending" ELSE "no"
  /\ walking = FALSE /\ listed = {} /\ quiet = 0
  /\ done = FALSE
  /\ closer = "idle" /\ closing = FALSE /\ closed = {}
  /\ sleep = "not yet" /\ gaveUp = FALSE /\ dropped = FALSE
  /\ recorded = ~Spawning /\ asks = FALSE /\ quit = FALSE

Asleep(p) == p = Leader /\ sleep = "asleep"
Running(p) == life[p] = "live" /\ child[p] = NoChild /\ ~Asleep(p)
Live == {p \in Procs : life[p] = "live"}
Delivered(to) == [p \in Procs |-> reached[p] \/ p \in to \cap Live]
\* How far the close has gone, as the shell records it.
Stage == IF closing THEN "killing" ELSE IF closer = "idle" THEN "no" ELSE "hung_up"

Fork(p) ==
  /\ Running(p) /\ ~reached[p]
  /\ \E c \in Procs :
       /\ life[c] = "none"
       /\ \A d \in Procs : life[d] = "none" => c <= d
       /\ child' = [child EXCEPT ![p] = c]
       /\ life' = [life EXCEPT ![c] = "birth"]
  /\ UNCHANGED <<reached, reaped, taken, hit, whole, walk, done, close, ends, spawn, stop>>

Born(p) ==
  /\ child[p] # NoChild
  /\ life' = [life EXCEPT ![child[p]] = "live"]
  /\ child' = [child EXCEPT ![p] = NoChild]
  /\ UNCHANGED <<reached, reaped, taken, hit, whole, walk, done, close, ends, spawn, stop>>

Die(p) ==
  /\ Running(p) /\ reached[p]
  /\ life' = [life EXCEPT ![p] = "gone"]
  /\ UNCHANGED <<child, reached, reaped, taken, hit, whole, walk, done, close, ends, spawn, stop>>

Exit ==
  /\ Running(Leader) /\ ~reached[Leader]
  /\ life' = [life EXCEPT ![Leader] = "gone"]
  /\ UNCHANGED <<child, reached, reaped, taken, hit, whole, walk, done, close, ends, spawn, stop>>

Record ==
  /\ ~recorded
  /\ Locked => closer \notin {"read", "listed"}
  /\ recorded' = TRUE
  /\ asks' = (EndsLate /\ ~admits(Stage))
  /\ whole' = (whole \/ asks')
  /\ reached' = IF asks' THEN Delivered(Live) ELSE reached
  /\ UNCHANGED <<procs, reaped, taken, hit, walk, done, close, ends, quit, stop>>

Walk ==
  /\ whole /\ ~walking /\ ~done /\ ~dropped
  /\ walking' = TRUE
  /\ listed' = Live
  /\ UNCHANGED <<procs, reached, reaped, taken, hit, whole, quiet, done, close, ends, spawn, stop>>

Deliver ==
  /\ walking
  /\ LET nobody == IF listed \cap Live = {} THEN quiet + 1 ELSE 0
         over == nobody >= Quiet
     IN /\ (Locked /\ over /\ ~asks) => closer \notin {"read", "listed"}
        /\ quiet' = IF over /\ asks THEN 0 ELSE IF nobody > 2 THEN 2 ELSE nobody
        /\ done' = (over /\ ~asks)
        /\ whole' = (whole /\ ~(over /\ asks))
        /\ asks' = (asks /\ ~over)
  /\ reached' = Delivered(listed)
  /\ hit' = (hit \/ taken)
  /\ walking' = FALSE
  /\ listed' = {}
  /\ UNCHANGED <<procs, reaped, taken, close, ends, recorded, quit, stop>>

Release ==
  /\ recorded /\ ~whole /\ ~done /\ ~dropped /\ life[Leader] = "gone"
  /\ Locked => closer \notin {"read", "listed"}
  /\ LET decided == letGo(Stage, stop, Live # {})
         \* A run without `Holds` or `Handoff` forgets where it was not to.
         made == IF (decided = "held" /\ ~Holds) \/ (decided = "kill" /\ ~Handoff)
                 THEN "forgotten" ELSE decided
     IN /\ made # "held"
        /\ whole' = (made = "kill")
        /\ done' = (made = "forgotten")
  /\ UNCHANGED <<procs, reached, reaped, taken, hit, walk, close, ends, spawn, stop>>

HangUp ==
  /\ Closing /\ closer = "idle" /\ ~done
  /\ closer' = "hung"
  /\ UNCHANGED <<procs, reached, reaped, taken, hit, whole, walk, done, closing, closed, ends, spawn, stop>>

Close ==
  /\ closer = "hung" /\ ~done
  /\ closer' = "read"
  /\ closing' = TRUE
  /\ UNCHANGED <<procs, reached, reaped, taken, hit, whole, walk, done, closed, ends, spawn, stop>>

CloseWalk ==
  /\ closer = "read"
  /\ closer' = "listed"
  /\ closed' = IF recorded THEN Live ELSE {}
  /\ UNCHANGED <<procs, reached, reaped, taken, hit, whole, walk, done, closing, ends, spawn, stop>>

CloseDeliver ==
  /\ closer = "listed"
  /\ closer' = "sent"
  /\ reached' = Delivered(closed)
  /\ hit' = (hit \/ taken)
  /\ closed' = {}
  /\ UNCHANGED <<procs, reaped, taken, whole, walk, done, closing, ends, spawn, stop>>

Reap ==
  /\ recorded /\ life[Leader] = "gone" /\ ~reaped
  /\ ReapFirst \/ done \/ dropped
  /\ reaped' = TRUE
  /\ UNCHANGED <<procs, reached, taken, hit, whole, walk, done, close, ends, spawn, stop>>

Take ==
  /\ reaped /\ ~taken
  /\ \A p \in Procs : life[p] \notin {"birth", "live"}
  /\ taken' = TRUE
  /\ UNCHANGED <<procs, reached, reaped, hit, whole, walk, done, close, ends, spawn, stop>>

Sleep ==
  /\ Sleeps /\ Running(Leader) /\ sleep = "not yet"
  /\ sleep' = "asleep"
  /\ UNCHANGED <<procs, reached, reaped, taken, hit, whole, walk, done, close, gaveUp, dropped, spawn, stop>>

Wake ==
  /\ sleep = "asleep"
  /\ sleep' = "woken"
  /\ UNCHANGED <<procs, reached, reaped, taken, hit, whole, walk, done, close, gaveUp, dropped, spawn, stop>>

Spend ==
  /\ Spends /\ stop = "pending" /\ recorded /\ ~whole /\ ~done /\ ~dropped
  /\ IF life[Leader] = "live"
     THEN stop' = "no" /\ whole' = TRUE /\ asks' = TRUE
     ELSE stop' = "spent" /\ UNCHANGED <<whole, asks>>
  /\ UNCHANGED <<procs, reached, reaped, taken, hit, walk, done, close, ends, recorded, quit>>

GiveUp ==
  /\ GivesUp /\ closer = "sent" /\ sleep = "asleep" /\ ~done /\ ~gaveUp
  /\ gaveUp' = TRUE
  /\ UNCHANGED <<procs, reached, reaped, taken, hit, whole, walk, done, close, sleep, dropped, spawn, stop>>

DropChild ==
  /\ ChildFirst /\ gaveUp /\ ~done /\ ~dropped
  /\ dropped' = TRUE
  /\ UNCHANGED <<procs, reached, reaped, taken, hit, whole, walk, done, close, sleep, gaveUp, spawn, stop>>

DropGroup ==
  /\ gaveUp /\ ~done /\ ~walking /\ (ChildFirst => dropped)
  /\ reached' = Delivered(Live)
  /\ hit' = (hit \/ taken)
  /\ done' = TRUE
  /\ dropped' = TRUE
  /\ UNCHANGED <<procs, reaped, taken, whole, walk, close, sleep, gaveUp, spawn, stop>>

Quit ==
  /\ closer = "sent" /\ ~quit
  /\ Awaits => recorded
  /\ recorded => done
  /\ quit' = TRUE
  /\ UNCHANGED <<procs, reached, reaped, taken, hit, whole, walk, done, close, ends, recorded, asks, stop>>

Next ==
  \/ \E p \in Procs : Fork(p) \/ Born(p) \/ Die(p)
  \/ Exit \/ Walk \/ Deliver \/ Release \/ Reap \/ Take
  \/ HangUp \/ Close \/ CloseWalk \/ CloseDeliver
  \/ Sleep \/ Wake \/ GiveUp \/ DropChild \/ DropGroup
  \/ Record \/ Quit \/ Spend

Fairness ==
  /\ WF_vars(Record)
  /\ WF_vars(Walk)
  /\ WF_vars(Deliver)
  /\ WF_vars(Release)
  /\ WF_vars(HangUp)
  /\ WF_vars(Close)
  /\ WF_vars(CloseWalk)
  /\ WF_vars(CloseDeliver)
  /\ WF_vars(Spend)
  /\ WF_vars(GiveUp)
  /\ WF_vars(DropChild)
  \* The run notices that it was given up on between two of its kills.
  /\ SF_vars(DropGroup)
  /\ \A p \in Procs : WF_vars(Born(p)) /\ WF_vars(Die(p))

Spec == Init /\ [][Next]_vars /\ Fairness

TypeOK ==
  /\ life \in [Procs -> {"none", "birth", "live", "gone"}]
  /\ child \in [Procs -> Procs \cup {NoChild}]
  /\ reached \in [Procs -> BOOLEAN]
  /\ reaped \in BOOLEAN /\ taken \in BOOLEAN /\ hit \in BOOLEAN
  /\ whole \in BOOLEAN /\ walking \in BOOLEAN /\ listed \subseteq Procs
  /\ quiet \in 0..2 /\ done \in BOOLEAN
  /\ closer \in {"idle", "hung", "read", "listed", "sent"}
  /\ closing \in BOOLEAN /\ closed \subseteq Procs
  /\ sleep \in {"not yet", "asleep", "woken"}
  /\ gaveUp \in BOOLEAN /\ dropped \in BOOLEAN
  /\ recorded \in BOOLEAN /\ asks \in BOOLEAN /\ quit \in BOOLEAN
  /\ stop \in {"no", "pending", "spent"}

NothingLeft ==
  done /\ ~dropped /\ (Closing /\ ~Stopping => closer # "idle")
    => \A p \in Procs : life[p] # "birth" /\ (life[p] = "live" => reached[p])

OnlyOwnGroup == ~hit

QuitAfterEnd == quit => done

Ends == <>done
====
