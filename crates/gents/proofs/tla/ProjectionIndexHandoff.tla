---- MODULE ProjectionIndexHandoff ----
\* lean: none
\* crates: none
\* paths: apps/gents-desktop/src/hooks/projectionController.ts
(***************************************************************************
The foreground session and its list are both in flight. A health notice
joined the drain after the list started: another list read is owed. The
session continuation calls refreshIndex. If snapshotActive still exists,
it sets snapshotPending, relying on the loop to check it before returning.
An outer Promise.finally leaves a gap after the last check in which this
continuation can join an already finished loop.
***************************************************************************)
CONSTANT AtomicRelease
VARIABLES loop, notice, pending
vars == <<loop, notice, pending>>
Init == loop = "running" /\ notice = TRUE /\ pending = FALSE
SessionDone ==
  /\ notice /\ notice' = FALSE
  /\ pending' = (loop # "idle")
  /\ loop' = IF loop = "idle" THEN "running" ELSE loop
ListDone ==
  /\ loop = "running" /\ UNCHANGED notice
  /\ loop' = IF pending THEN "running" ELSE IF AtomicRelease THEN "idle" ELSE "closing"
  /\ pending' = FALSE
Finally ==
  /\ loop = "closing" /\ loop' = "idle"
  /\ UNCHANGED <<notice, pending>>
Spec == Init /\ [][SessionDone \/ ListDone \/ Finally]_vars
NoLostWake == pending => loop # "idle"
====
