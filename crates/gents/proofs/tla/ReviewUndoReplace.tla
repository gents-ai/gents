---- MODULE ReviewUndoReplace ----
\* lean: ReviewUndo.pulled
\* crates: gents-observe, gents-fs-runner
EXTENDS LeanDecision_ReviewUndo, Naturals, Sequences

(***************************************************************************)
(* Undo of one reviewed file (`undo_file` in                               *)
(* `gents-observe/src/session_review/undo.rs`) against a person who goes  *)
(* on saving it. Undo restores the version before the agent's edits, or    *)
(* removes a file the agent created, only where the file still holds the   *)
(* agent's last version.                                                    *)
(*                                                                          *)
(* Undo's steps are the renames of `gents-fs-runner/src/beneath/held.rs`, *)
(* each atomic: `swap_in` (RENAME_EXCHANGE: its own version in, the file   *)
(* out), `take` (the file out, the place left empty), `place` (a version   *)
(* in only while the place is empty, RENAME_NOREPLACE). Where the file     *)
(* system cannot swap, a restore takes the file out and places its own     *)
(* version after the check. Whatever Undo pulls out it decides on with     *)
(* Lean `ReviewUndo.pulled`.                                                *)
(*                                                                          *)
(* The person saves at any moment: renames a new version over the path,    *)
(* writes in place into whatever the path names, or deletes it. Their last *)
(* action is what the file must hold once Undo is done. External premise  *)
(* (`ReviewUndo.pulled`): nobody both creates and deletes the file in the  *)
(* moment Undo holds it out of its place, so an empty place Undo finds is  *)
(* the one it left; `Delete` is not taken on a version saved into it.     *)
(*                                                                          *)
(* `PersonWins`: once Undo is done, the file holds what the person last    *)
(* did to it. `Honest`: Undo reports the file undone only when nobody       *)
(* changed it before Undo pulled it out. `Undoes`: with nobody else         *)
(* acting, Undo does what it was asked.                                     *)
(*                                                                          *)
(* GREEN: every safeguard, for a restore with and without a swap and for a *)
(* removal. RED, one safeguard removed each: `CheckFirst` (look at the     *)
(* file, then rename over it), `PutBackOver` (put a version back by a      *)
(* rename that replaces), `DeletionIgnored` (a path found empty on the     *)
(* take-back is not taken as a deletion), `SameFileOnly` (Undo's own copy  *)
(* is recognised by its file alone, not its content).                       *)
(***************************************************************************)

CONSTANTS MaxActs, CheckFirst, PutBackOver, DeletionIgnored, SameFileOnly

Missing == 0
Agent == 1
Ours == 2
NoAct == 99
Ids == 1..(2 + MaxActs)

VARIABLES
  op,       \* "restore" | "remove"
  swap,     \* the file system swaps two names
  place,    \* the id at the file's path, or Missing
  content,  \* each id's content
  fresh,    \* the next id a save makes
  acts,     \* the person's actions so far
  last,     \* the content the person's last action left, Missing, or NoAct
  early,    \* the person acted before Undo pulled the file out
  pc,       \* start | looked | check | retake | putback | done
  looked,   \* CheckFirst: the file held the agent's version when looked at
  held,     \* versions Undo pulled out, newest first
  taken,    \* something the person did holds the place now
  report,   \* none | undone | changed
  out       \* versions saved into a place Undo had emptied

vars == <<op, swap, place, content, fresh, acts, last, early, pc, looked, held, taken, report, out>>

Shown == IF place = Missing THEN Missing ELSE content[place]

TypeOK ==
  /\ op \in {"restore", "remove"}
  /\ swap \in BOOLEAN
  /\ place \in {Missing} \cup Ids
  /\ content \in [Ids -> 0..(3 + MaxActs)]
  /\ pc \in {"start", "looked", "check", "retake", "putback", "done"}
  /\ report \in {"none", "undone", "changed"}

Init ==
  /\ op \in {"restore", "remove"}
  /\ swap \in BOOLEAN
  /\ place = Agent
  /\ content = [i \in Ids |-> IF i = Agent THEN Agent ELSE IF i = Ours THEN Ours ELSE 0]
  /\ fresh = 3
  /\ acts = 0
  /\ last = NoAct
  /\ early = FALSE
  /\ pc = "start"
  /\ looked = FALSE
  /\ held = <<>>
  /\ taken = FALSE
  /\ report = "none"
  /\ out = {}

Acting(newLast) ==
  /\ acts' = acts + 1
  /\ last' = newLast
  /\ early' = (early \/ pc \in {"start", "looked"})

Save ==
  /\ pc # "done" /\ acts < MaxActs
  /\ place' = fresh
  /\ content' = [content EXCEPT ![fresh] = 3 + acts]
  /\ fresh' = fresh + 1
  /\ Acting(3 + acts)
  /\ out' = IF place = Missing /\ held # <<>> THEN out \cup {fresh} ELSE out
  /\ UNCHANGED <<op, swap, pc, looked, held, taken, report>>

WriteInPlace ==
  /\ pc # "done" /\ acts < MaxActs /\ place # Missing
  /\ content' = [content EXCEPT ![place] = 3 + acts]
  /\ Acting(3 + acts)
  /\ UNCHANGED <<op, swap, place, fresh, pc, looked, held, taken, report, out>>

Delete ==
  /\ pc # "done" /\ acts < MaxActs /\ place # Missing /\ place \notin out
  /\ place' = Missing
  /\ Acting(Missing)
  /\ UNCHANGED <<op, swap, content, fresh, pc, looked, held, taken, report, out>>

Finish(result) ==
  /\ pc' = "done"
  /\ report' = result

\* The first pull: a restore swaps its version in (or, without a swap,
\* takes the file out); a removal takes the file out.
Start ==
  /\ pc = "start"
  /\ IF CheckFirst
       THEN /\ pc' = "looked"
            /\ looked' = (place # Missing /\ content[place] = Agent)
            /\ UNCHANGED <<place, held, report>>
     ELSE IF place = Missing
       THEN /\ Finish("changed")
            /\ UNCHANGED <<place, looked, held>>
     ELSE /\ held' = <<place>>
          /\ place' = IF op = "restore" /\ swap THEN Ours ELSE Missing
          /\ pc' = "check"
          /\ UNCHANGED <<looked, report>>
  /\ UNCHANGED <<op, swap, content, fresh, acts, last, early, taken, out>>

\* Today's look-then-write, kept only as the broken configuration.
WriteLooked ==
  /\ pc = "looked"
  /\ IF looked
       THEN /\ place' = IF op = "restore" THEN Ours ELSE Missing
            /\ Finish("undone")
       ELSE /\ Finish("changed")
            /\ UNCHANGED place
  /\ UNCHANGED <<op, swap, content, fresh, acts, last, early, looked, held, taken, out>>

Check ==
  /\ pc = "check"
  /\ LET wanted == pulled(content[Head(held)] = Agent, FALSE) = "discard" IN
     IF wanted
       THEN /\ held' = <<>>
            /\ IF op = "restore" /\ ~swap
                 THEN IF place = Missing
                        THEN /\ place' = Ours
                             /\ Finish("undone")
                        ELSE /\ Finish("changed")
                             /\ UNCHANGED place
                 ELSE /\ Finish("undone")
                      /\ UNCHANGED place
       ELSE /\ pc' = IF op = "restore" /\ swap THEN "retake" ELSE "putback"
            /\ UNCHANGED <<place, held, report>>
  /\ UNCHANGED <<op, swap, content, fresh, acts, last, early, looked, taken, out>>

\* A restore that swapped takes its own version back out before putting
\* the file's back.
Retake ==
  /\ pc = "retake"
  /\ pc' = "putback"
  /\ IF place = Missing
       THEN /\ taken' = ~DeletionIgnored
            /\ UNCHANGED <<place, held>>
       ELSE LET ours == place = Ours /\ (SameFileOnly \/ content[Ours] = Ours) IN
            /\ place' = Missing
            /\ held' = IF pulled(ours, FALSE) = "discard" THEN held ELSE <<place>> \o held
            /\ UNCHANGED taken
  /\ UNCHANGED <<op, swap, content, fresh, acts, last, early, looked, report, out>>

PutBack ==
  /\ pc = "putback"
  /\ IF held = <<>>
       THEN /\ Finish("changed")
            /\ UNCHANGED <<place, held, taken>>
       ELSE /\ held' = Tail(held)
            /\ IF PutBackOver
                 THEN /\ place' = Head(held)
                      /\ UNCHANGED taken
               ELSE IF pulled(FALSE, taken \/ place # Missing) = "discard"
                 THEN /\ taken' = TRUE
                      /\ UNCHANGED place
               ELSE /\ place' = Head(held)
                    /\ taken' = TRUE
            /\ UNCHANGED <<pc, report>>
  /\ UNCHANGED <<op, swap, content, fresh, acts, last, early, looked, out>>

Done ==
  /\ pc = "done"
  /\ UNCHANGED vars

Next ==
  \/ Save \/ WriteInPlace \/ Delete
  \/ Start \/ WriteLooked \/ Check \/ Retake \/ PutBack
  \/ Done

Spec == Init /\ [][Next]_vars

PersonWins == (pc = "done" /\ last # NoAct) => Shown = last

Honest == (pc = "done" /\ report = "undone") => ~early

Undoes ==
  (pc = "done" /\ last = NoAct) =>
    /\ report = "undone"
    /\ Shown = IF op = "restore" THEN Ours ELSE Missing

====
