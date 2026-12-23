---- MODULE MobileSelectionDrain ----
\* lean: none
\* crates: none
\* models: ClientSessionLoad.moved_pass_ready
\* paths: apps/gents-desktop/src/hooks/clientObservation.ts, apps/gents-desktop/src/hooks/projectionController.ts
(***************************************************************************
A selection requests the next pass. Waiting for the old read may end before
its transport completes (ClientSessionLoad.moved_pass_ready). Until that
transport completes, a third selection waits; either completion frees a
slot for the latest request. Only movement, not another store update for
the same selection, can release a pass. The generation stands for selection
changes, not the session id: returning to A after B still requests a pass.
***************************************************************************)
EXTENDS Naturals, FiniteSets
CONSTANTS Last, Interrupt, Bound, Recheck
VARIABLES chosen, active, left, owed
vars == <<chosen, active, left, owed>>
Init == chosen = 1 /\ active = 1 /\ left = {} /\ owed = FALSE

CanLeave == active # 0 /\ (left = {} \/ ~Bound)
Move ==
  /\ chosen < Last
  /\ chosen' = chosen + 1
  /\ owed' = TRUE
  /\ IF Interrupt /\ CanLeave
        THEN /\ left' = left \cup {active} /\ active' = 0
        ELSE UNCHANGED <<active, left>>

Begin ==
  /\ owed /\ active = 0
  /\ active' = chosen /\ owed' = FALSE
  /\ UNCHANGED <<left, chosen>>

Finish ==
  /\ active # 0 /\ active' = 0
  /\ UNCHANGED <<left, chosen, owed>>

Late ==
  /\ \E old \in left:
       IF Recheck /\ owed /\ active # 0 /\ left = {old}
          THEN /\ left' = {active} /\ active' = 0
          ELSE /\ left' = left \ {old} /\ UNCHANGED active
  /\ UNCHANGED <<chosen, owed>>
Next == Move \/ Begin \/ Finish \/ Late
Spec == Init /\ [][Next]_vars
OneSpare == Cardinality(left) <= 1
Prompt == owed /\ left = {} => active = 0
====
