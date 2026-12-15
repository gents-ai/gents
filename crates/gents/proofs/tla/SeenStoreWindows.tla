---- MODULE SeenStoreWindows ----
\* lean: none
\* crates: none
\* models: SeenMerge.openedJoin
\* paths: apps/gents-desktop/src/ui/lib/sharedStore.ts, apps/gents-desktop/src/ui/app/mailboxSeen.ts, apps/gents-desktop/src/ui/app/sessionViews.ts
(***************************************************************************)
(* Desktop windows sharing what this device has seen (`sharedStore`): the *)
(* mailbox items opened (`mailboxSeen`) and each session's seen mark       *)
(* (`sessionViews`). Every window keeps its own copy of one localStorage   *)
(* key and saves the whole copy; it hears another window's save only       *)
(* afterwards, as a `storage` event. One key here carries both parts: the  *)
(* opened items, which only grow (`SeenMerge.openedJoin`, without its      *)
(* cap), and the marks, which are set and forgotten.                       *)
(*                                                                          *)
(* Actors and their atomic steps (a JavaScript task in one window):        *)
(*  - Open(w, k): window w opens item k; SetMark(w, s, m) sets or forgets  *)
(*    session s's mark. A change catches the copy up with what storage     *)
(*    holds (the join), applies itself and saves the result; one that      *)
(*    changes nothing saves only what the copy holds and storage lacks.    *)
(*  - Deliver(w): w handles a `storage` event: it joins what storage holds *)
(*    into its copy and saves it back if storage lacked part of it.        *)
(* Events queued for a window are one pending flag: each handler reads     *)
(* storage as it is, so the last one decides. Each window makes `Changes`  *)
(* changes, so the windows settle and the events are all handled.          *)
(*                                                                          *)
(* External premise (`CurrentRead`): a localStorage read returns every     *)
(* window's last save. Unverified for WebKit, whose webviews may each keep *)
(* a copy updated with the event; without it a window reads storage as of *)
(* the last save it heard or made (`view`).                               *)
(*                                                                          *)
(* `OpenedStays`: an item opened in any window is opened in storage.       *)
(* `MarkStays`: storage holds each session's last mark set or forgotten.   *)
(* `OpenedSpreads`: every item opened is eventually opened in storage and  *)
(* in every window, for good.                                              *)
(*                                                                          *)
(* GREEN `MCSeenStoreWindows` (the stores, under the premise) and          *)
(* `MCSeenStoreWindowsStaleRead` (without it: the opened items still       *)
(* spread; a mark can be lost). RED: `WholeListWrite` (a change saves the  *)
(* copy without reading storage first), `ReplaceOnDeliver` (a save heard   *)
(* replaces the copy's items) and `NoWriteBack` (a copy never saves back   *)
(* what storage lacks).                                                    *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets

CONSTANTS
  Windows,
  Items,
  Sessions,
  Changes,           \* changes each window makes
  CurrentRead,       \* a localStorage read returns every window's last save
  WholeListWrite,    \* a change saves the copy without reading storage first
  ReplaceOnDeliver,  \* a save heard replaces the copy's items, not joins them
  WriteBack          \* a copy saves back what storage lacks

Marks == {"none", "seen"}

Value == [items : SUBSET Items, marks : [Sessions -> Marks]]

Empty == [items |-> {}, marks |-> [s \in Sessions |-> "none"]]

VARIABLES
  stored,   \* what the key holds
  own,      \* each window's copy
  view,     \* the key as each window last heard or saved it
  pending,  \* a storage event not yet handled, per window
  opened,   \* every item some window opened
  latest,   \* each session's last mark set or forgotten, in step order
  left      \* changes each window has still to make

vars == <<stored, own, view, pending, opened, latest, left>>

Init ==
  /\ stored = Empty
  /\ own = [w \in Windows |-> Empty]
  /\ view = [w \in Windows |-> Empty]
  /\ pending = [w \in Windows |-> FALSE]
  /\ opened = {}
  /\ latest = [s \in Sessions |-> "none"]
  /\ left = [w \in Windows |-> Changes]

Read(w) == IF CurrentRead THEN stored ELSE view[w]

\* The copy caught up with what storage holds: items joined, marks storage's.
Join(copy, saved) ==
  [items |-> IF ReplaceOnDeliver THEN saved.items ELSE copy.items \cup saved.items,
   marks |-> saved.marks]

\* What a change starts from.
Fresh(w) == IF WholeListWrite THEN own[w] ELSE Join(own[w], Read(w))

\* The copy holds what storage lacks.
Owes(copy, saved) == WriteBack /\ ~(copy.items \subseteq saved.items)

\* w saves `value`; every other window hears of it.
Save(w, value) ==
  /\ stored' = value
  /\ own' = [own EXCEPT ![w] = value]
  /\ view' = [view EXCEPT ![w] = value]
  /\ pending' = [o \in Windows |-> IF o = w THEN pending[o] ELSE TRUE]

Keep(w, value) ==
  /\ own' = [own EXCEPT ![w] = value]
  /\ UNCHANGED <<stored, view, pending>>

Change(w, next(_)) ==
  /\ left[w] > 0
  /\ left' = [left EXCEPT ![w] = @ - 1]
  /\ LET fresh == Fresh(w)
         saved == IF WholeListWrite THEN fresh ELSE Read(w)
     IN IF next(fresh) # fresh \/ Owes(fresh, saved)
          THEN Save(w, next(fresh))
          ELSE Keep(w, fresh)

Open(w, k) ==
  /\ k \notin own[w].items
  /\ Change(w, LAMBDA v : [v EXCEPT !.items = @ \cup {k}])
  /\ opened' = opened \cup {k}
  /\ UNCHANGED latest

SetMark(w, s, m) ==
  /\ own[w].marks[s] # m
  /\ Change(w, LAMBDA v : [v EXCEPT !.marks[s] = m])
  /\ latest' = [latest EXCEPT ![s] = m]
  /\ UNCHANGED opened

\* The handler reads storage as the event left it.
Deliver(w) ==
  /\ pending[w]
  /\ LET fresh == Join(own[w], stored)
     IN /\ own' = [own EXCEPT ![w] = fresh]
        /\ IF Owes(fresh, stored)
             THEN /\ stored' = fresh
                  /\ view' = [view EXCEPT ![w] = fresh]
                  /\ pending' = [o \in Windows |-> o # w]
             ELSE /\ view' = [view EXCEPT ![w] = stored]
                  /\ pending' = [pending EXCEPT ![w] = FALSE]
                  /\ UNCHANGED stored
  /\ UNCHANGED <<opened, latest, left>>

OpenStep == \E w \in Windows, k \in Items : Open(w, k)
MarkStep == \E w \in Windows, s \in Sessions, m \in Marks : SetMark(w, s, m)
DeliverStep == \E w \in Windows : Deliver(w)

Next == OpenStep \/ MarkStep \/ DeliverStep

Spec == Init /\ [][Next]_vars /\ \A w \in Windows : WF_vars(Deliver(w))

TypeOK ==
  /\ stored \in Value
  /\ own \in [Windows -> Value]
  /\ view \in [Windows -> Value]
  /\ pending \in [Windows -> BOOLEAN]
  /\ opened \subseteq Items
  /\ latest \in [Sessions -> Marks]
  /\ left \in [Windows -> 0..Changes]

OpenedStays == opened \subseteq stored.items

MarkStays == stored.marks = latest

OpenedSpreads ==
  <>[](opened \subseteq stored.items /\ \A w \in Windows : opened \subseteq own[w].items)
====
