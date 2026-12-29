---- MODULE ApprovalKeyGuard ----
\* lean: ClientShell.ApprovalKeyGuard.decideApprovalKey
\* crates: gents-shell
EXTENDS Naturals, Sequences, FiniteSets, LeanDecision_ClientShell_ApprovalKeyGuard
(***************************************************************************)
(* Terminal event loop (`gents-shell::terminal::run_loop`) interleaving    *)
(* frame draws, runtime prompt updates, and operator keypresses.           *)
(*                                                                         *)
(* Actors and atomic steps:                                                *)
(*  - RuntimeUpdate(p): a runtime update arrives in the drain phase,       *)
(*    changing the active approval prompt and marking the screen dirty.    *)
(*  - UserEvent(k): the operator presses an approval key ("key") or sends  *)
(*    a non-inert terminal event ("other") while seeing `visible`.         *)
(*  - DrainEvent: `run_loop` handles the head of `queued`. For a "key", it *)
(*    asks Lean `ClientShell.ApprovalKeyGuard.decideApprovalKey` against   *)
(*    `guard` (`App.rendered_prompts`).                                    *)
(*  - StartRender: once `queued` is drained and `dirty \/ needsMark`,      *)
(*    `run_loop` starts rendering `active`.                                *)
(*  - FinishRender: the frame flushes (`visible' = drawn`). If any         *)
(*    non-inert terminal input arrived in `queued` while rendering,        *)
(*    `guard` is narrowed to `lastDrawn \cap drawn` (only prompts visible  *)
(*    both before and after the flush), `lastDrawn` advances to `drawn`,   *)
(*    and `needsMark` stays TRUE so the next pass re-renders and marks     *)
(*    `drawn`.                                                             *)
(*                                                                         *)
(* Safeguards, each broken by one constant:                                *)
(*  - NoDeferral: marks `guard = drawn` even when input arrived during     *)
(*    rendering, letting a pre-render key authorize a newly drawn prompt.  *)
(*  - StaleMark: leaves `guard` and `lastDrawn` untouched across a         *)
(*    deferred frame, letting a 2-frames-old prompt re-authorize across    *)
(*    an A -> B (deferred) -> A (deferred) sequence.                       *)
(*                                                                         *)
(* GREEN `MCApprovalKeyGuard`.                                             *)
(* RED `MCApprovalKeyGuardBrokenNoDeferral` (violates NoUnseenAuthorization*)
(* RED `MCApprovalKeyGuardBrokenStaleMark` (violates NoUnseenAuthorization)*)
(***************************************************************************)

CONSTANTS
  Prompts,
  MaxQueue,
  NoDeferral,
  StaleMark

VARIABLES
  active,      \* Prompts \cup {"none"}: active prompt in App
  visible,     \* SUBSET Prompts: prompt choices currently visible on screen
  lastDrawn,   \* SUBSET Prompts: prompt choices drawn by the previous frame
  guard,       \* SUBSET Prompts: App.rendered_prompts consulted by Lean
  queued,      \* Seq of [kind |-> "key" | "other", saw |-> SUBSET Prompts]
  phase,       \* "drain" | "render"
  dirty,       \* BOOLEAN: screen needs redraw
  needsMark,   \* BOOLEAN: deferred mark requires follow-up redraw
  authorized   \* SUBSET (Prompts \X SUBSET Prompts): <<prompt, seen_at_press>>

vars == <<active, visible, lastDrawn, guard, queued, phase, dirty, needsMark, authorized>>

RenderMatch(act, grd) ==
  IF act = "none" THEN "no_active_prompt"
  ELSE IF grd = {} THEN "unrendered"
  ELSE IF act \in grd THEN "same_prompt"
  ELSE "different_prompt"

Init ==
  /\ active = "none"
  /\ visible = {}
  /\ lastDrawn = {}
  /\ guard = {}
  /\ queued = <<>>
  /\ phase = "drain"
  /\ dirty = FALSE
  /\ needsMark = FALSE
  /\ authorized = {}

RuntimeUpdate(p) ==
  /\ phase = "drain"
  /\ active # p
  /\ active' = p
  /\ dirty' = TRUE
  /\ UNCHANGED <<visible, lastDrawn, guard, queued, phase, needsMark, authorized>>

UserEvent(k) ==
  /\ Len(queued) < MaxQueue
  /\ queued' = Append(queued, [kind |-> k, saw |-> visible])
  /\ UNCHANGED <<active, visible, lastDrawn, guard, phase, dirty, needsMark, authorized>>

DrainEvent ==
  /\ phase = "drain"
  /\ Len(queued) > 0
  /\ LET ev == Head(queued)
         decision == decideApprovalKey(RenderMatch(active, guard))
     IN /\ queued' = Tail(queued)
        /\ dirty' = TRUE
        /\ IF ev.kind = "key" /\ decision = "authorize"
             THEN authorized' = authorized \cup {<<active, ev.saw>>}
             ELSE authorized' = authorized
  /\ UNCHANGED <<active, visible, lastDrawn, guard, phase, needsMark>>

StartRender ==
  /\ phase = "drain"
  /\ Len(queued) = 0
  /\ dirty \/ needsMark
  /\ phase' = "render"
  /\ UNCHANGED <<active, visible, lastDrawn, guard, queued, dirty, needsMark, authorized>>

FinishRender ==
  /\ phase = "render"
  /\ LET drawn == IF active = "none" THEN {} ELSE {active}
         hasInput == Len(queued) > 0
     IN /\ visible' = drawn
        /\ dirty' = FALSE
        /\ phase' = "drain"
        /\ IF ~hasInput \/ NoDeferral THEN
             /\ guard' = drawn
             /\ lastDrawn' = drawn
             /\ needsMark' = FALSE
           ELSE IF StaleMark THEN
             /\ guard' = guard
             /\ lastDrawn' = lastDrawn
             /\ needsMark' = TRUE
           ELSE
             /\ guard' = lastDrawn \cap drawn
             /\ lastDrawn' = drawn
             /\ needsMark' = TRUE
  /\ UNCHANGED <<active, queued, authorized>>

Next ==
  \/ \E p \in Prompts \cup {"none"} : RuntimeUpdate(p)
  \/ \E k \in {"key", "other"} : UserEvent(k)
  \/ DrainEvent
  \/ StartRender
  \/ FinishRender

Spec == Init /\ [][Next]_vars

TypeOK ==
  /\ active \in Prompts \cup {"none"}
  /\ visible \in SUBSET Prompts
  /\ lastDrawn \in SUBSET Prompts
  /\ guard \in SUBSET Prompts
  /\ phase \in {"drain", "render"}
  /\ dirty \in BOOLEAN
  /\ needsMark \in BOOLEAN

NoUnseenAuthorization ==
  \A pair \in authorized : pair[1] \in pair[2]
====
