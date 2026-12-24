---- MODULE MobileNoticeDrain ----
\* lean: none
\* crates: none
\* paths: apps/gents-desktop/src/hooks/clientObservation.ts, apps/gents-desktop/src/hooks/projectionController.ts
(**************************************************************************
Two handoffs between passes. An update arriving during the first full read
must be serviced under the state at the next pass, as if it arrived just
after that read. A terminal update without a list fingerprint owes the
list a read even when selection moves before the delta or its fallback
completes. ProjectionDrain models the ordinary, unmoved case.
**************************************************************************)
EXTENDS Naturals
CONSTANTS Recheck, CarryIndex
VARIABLES phase, notice, shown, next, terminal, moved, index
vars == <<phase, notice, shown, next, terminal, moved, index>>
Init == /\ phase = "reading" /\ notice = "none" /\ shown = FALSE
        /\ next = "none" /\ terminal = "pending" /\ moved = FALSE /\ index = FALSE
Notice == /\ phase = "reading" /\ notice = "none"
          /\ notice' \in {"health", "store"}
          /\ UNCHANGED <<phase, shown, next, terminal, moved, index>>
Land == /\ phase = "reading" /\ phase' = "landed" /\ shown' \in BOOLEAN
        /\ UNCHANGED <<notice, next, terminal, moved, index>>
Take == /\ phase = "landed" /\ notice # "none" /\ phase' = "taken"
        /\ next' = IF Recheck /\ shown
                       THEN IF notice = "health" THEN "list" ELSE "listAndUpdate"
                       ELSE "full"
        /\ UNCHANGED <<notice, shown, terminal, moved, index>>
Advance == /\ ~moved /\ terminal # "done"
           /\ terminal' = CASE terminal = "pending" -> "delta"
                            [] terminal = "delta" -> "timer"
                            [] terminal = "timer" -> "session"
                            [] OTHER -> "done"
           /\ index' = (terminal = "session")
           /\ UNCHANGED <<phase, notice, shown, next, moved>>
Select == /\ ~moved /\ moved' = TRUE
          /\ index' = (index \/ CarryIndex)
          /\ UNCHANGED <<phase, notice, shown, next, terminal>>
Spec == Init /\ [][Notice \/ Land \/ Take \/ Advance \/ Select]_vars
NoRepeat == phase = "taken" /\ shown => next # "full"
RetryMissing == phase = "taken" /\ ~shown => next = "full"
StoreCovered == phase = "taken" /\ notice = "store" => next \in {"listAndUpdate", "full"}
ListCovered == moved \/ terminal = "done" => index
====
