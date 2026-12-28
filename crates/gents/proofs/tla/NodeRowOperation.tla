---- MODULE NodeRowOperation ----
\* lean: ClientRuntimeAccess.rowOperation
\* crates: none
\* paths: apps/gents-desktop/src/ui/screens/AgentsScreen.tsx, apps/gents-desktop/src/hooks/nodeOperation.ts, apps/gents-desktop/src/hooks/clientStore.ts
\* The retained row’s Request access again resolves an address before saving.
\* A navigation or ready snapshot can replace the row in between. A removal
\* from the ordinary node row must not be undone by that outstanding request.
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
