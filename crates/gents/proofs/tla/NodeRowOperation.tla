---- MODULE NodeRowOperation ----
\* lean: ClientRuntimeAccess.rowOperation
\* crates: none
\* paths: apps/gents-desktop/src/ui/screens/AgentsScreen.tsx, apps/gents-desktop/src/hooks/nodeOperation.ts
\* An explicit request resolves the address before saving the connection.
\* Navigation or moving a row can remount it before the save. A confirmed
\* removal must not be undone by that outstanding request.
EXTENDS LeanDecision_ClientRuntimeAccess
CONSTANTS KeepOnRemount, GuardRemoval
VARIABLES pending, occupied, removed, saved
vars == <<pending, occupied, removed, saved>>
Init == /\ pending = {} /\ occupied = FALSE /\ removed = FALSE /\ saved = TRUE
Start(id) ==
    /\ ~removed /\ id \notin pending
    /\ rowOperation(occupied, TRUE, FALSE) = "idle"
    /\ pending' = pending \cup {id} /\ occupied' = TRUE
    /\ UNCHANGED <<removed, saved>>
Remount ==
    /\ occupied' = (occupied /\ KeepOnRemount)
    /\ UNCHANGED <<pending, removed, saved>>
Remove ==
    /\ ~removed
    /\ ~GuardRemoval \/ rowOperation(occupied, FALSE, FALSE) = "idle"
    /\ removed' = TRUE /\ saved' = FALSE
    /\ UNCHANGED <<pending, occupied>>
Finish(id) ==
    /\ id \in pending /\ pending' = pending \ {id}
    /\ occupied' = FALSE /\ saved' = TRUE /\ UNCHANGED removed
Next == Remount \/ Remove \/ (\E id \in {"a", "b"}: Start(id) \/ Finish(id))
Spec == Init /\ [][Next]_vars
RemovalSticks == removed => ~saved
OneRequest == pending # {"a", "b"}
====
