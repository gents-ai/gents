---- MODULE SeenStoreWindows ----
\* lean: none
\* crates: none
\* paths: apps/gents-desktop/src/ui/lib/sharedStore.ts, apps/gents-desktop/src/ui/app/sessionViews.ts
(***************************************************************************)
(* Desktop windows sharing session seen marks (`sharedStore` +             *)
(* `sessionViews`). Every window keeps its own copy of one localStorage    *)
(* key and saves the whole copy; it hears another window's save only       *)
(* afterwards, as a `storage` event. Session seen marks are set and        *)
(* forgotten, so joining another window's save adopts storage's marks      *)
(* rather than unioning stale marks back.                                  *)
(*                                                                          *)
(* Actors and their atomic steps (a JavaScript task in one window):        *)
(*  - SetMark(w, s, m): window w sets or forgets session s's mark. A       *)
(*    change catches the copy up with what storage holds (unless           *)
(*    `WholeListWrite` is set), applies itself and saves the result.       *)
(*  - Deliver(w): w handles a `storage` event and adopts what storage      *)
(*    holds into its copy.                                                 *)
(* Events queued for a window are one pending flag: each handler reads     *)
(* storage as it is, so the last one decides. Each window makes `Changes`  *)
(* changes, so the windows settle and the events are all handled.          *)
(*                                                                          *)
(* External premise (`CurrentRead`): a localStorage read returns every     *)
(* window's last save.                                                     *)
(*                                                                          *)
(* `MarkStays`: storage holds each session's last mark set or forgotten.   *)
(* `MarksSpread`: every window eventually holds each session's last mark.  *)
(*                                                                          *)
(* GREEN `MCSeenStoreWindows` (under the premise).                         *)
(* RED `MCSeenStoreWindowsWholeListWrite` (a change saves the copy without *)
(* reading storage first, dropping another window's mark).                 *)
(* RED `MCSeenStoreWindowsStaleRead` (`CurrentRead = FALSE`: a stale read  *)
(* drops another window's mark).                                           *)
(***************************************************************************)
EXTENDS Naturals

CONSTANTS
  Windows,
  Sessions,
  Changes,        \* changes each window makes
  CurrentRead,    \* a localStorage read returns every window's last save
  WholeListWrite  \* a change saves the copy without reading storage first

Marks == {"none", "seen"}

Empty == [s \in Sessions |-> "none"]

VARIABLES
  stored,   \* what the key holds
  own,      \* each window's copy
  view,     \* the key as each window last heard or saved it
  pending,  \* a storage event not yet handled, per window
  latest,   \* each session's last mark set or forgotten, in step order
  left      \* changes each window has still to make

vars == <<stored, own, view, pending, latest, left>>

Init ==
  /\ stored = Empty
  /\ own = [w \in Windows |-> Empty]
  /\ view = [w \in Windows |-> Empty]
  /\ pending = [w \in Windows |-> FALSE]
  /\ latest = Empty
  /\ left = [w \in Windows |-> Changes]

Read(w) == IF CurrentRead THEN stored ELSE view[w]

\* What a change starts from.
Fresh(w) == IF WholeListWrite THEN own[w] ELSE Read(w)

\* w saves `value`; every other window hears of it.
Save(w, value) ==
  /\ stored' = value
  /\ own' = [own EXCEPT ![w] = value]
  /\ view' = [view EXCEPT ![w] = value]
  /\ pending' = [o \in Windows |-> IF o = w THEN pending[o] ELSE TRUE]

Keep(w, value) ==
  /\ own' = [own EXCEPT ![w] = value]
  /\ UNCHANGED <<stored, view, pending>>

SetMark(w, s, m) ==
  /\ left[w] > 0
  /\ left' = [left EXCEPT ![w] = @ - 1]
  /\ LET fresh == Fresh(w)
         next == [fresh EXCEPT ![s] = m]
     IN IF next # fresh
          THEN Save(w, next)
          ELSE Keep(w, fresh)
  /\ latest' = [latest EXCEPT ![s] = m]

\* The handler reads storage as the event left it.
Deliver(w) ==
  /\ pending[w]
  /\ own' = [own EXCEPT ![w] = stored]
  /\ view' = [view EXCEPT ![w] = stored]
  /\ pending' = [pending EXCEPT ![w] = FALSE]
  /\ UNCHANGED <<stored, latest, left>>

MarkStep == \E w \in Windows, s \in Sessions, m \in Marks : SetMark(w, s, m)
DeliverStep == \E w \in Windows : Deliver(w)

Next == MarkStep \/ DeliverStep

Spec == Init /\ [][Next]_vars /\ \A w \in Windows : WF_vars(Deliver(w))

TypeOK ==
  /\ stored \in [Sessions -> Marks]
  /\ own \in [Windows -> [Sessions -> Marks]]
  /\ view \in [Windows -> [Sessions -> Marks]]
  /\ pending \in [Windows -> BOOLEAN]
  /\ latest \in [Sessions -> Marks]
  /\ left \in [Windows -> 0..Changes]

MarkStays == stored = latest

MarksSpread ==
  <>[](\A w \in Windows : own[w] = latest)
====
