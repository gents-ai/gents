---- MODULE ClientAccessRecovery ----
\* lean: ClientRuntimeAccess.admitRequest
\* crates: gents-store, gents-desktop-bridge, gents-host, gents-protocol
EXTENDS Naturals, LeanDecision_ClientRuntimeAccess
CONSTANT RenewExpired
VARIABLES phase, local, retained, settled, expired, response
vars == <<phase, local, retained, settled, expired, response>>
Init == /\ phase = "initial" /\ local = "none"
        /\ retained = {} /\ settled = {} /\ expired = FALSE /\ response = "none"
Persist == /\ phase = "initial" /\ phase' = "prepared" /\ local' = "old"
           /\ UNCHANGED <<retained, settled, expired, response>>
ArriveBeforeCrash ==
    /\ phase = "prepared" /\ ~expired /\ "old" \notin retained
    /\ retained' = retained \cup {"old"}
    /\ UNCHANGED <<phase, local, settled, expired, response>>
Settle ==
    /\ "old" \in retained /\ "old" \notin settled /\ ~expired
    /\ settled' = settled \cup {"old"}
    /\ UNCHANGED <<phase, local, retained, expired, response>>
Crash == /\ phase = "prepared" /\ phase' = "crashed"
         /\ UNCHANGED <<local, retained, settled, expired, response>>
Expire == /\ local # "none" /\ ~expired /\ expired' = TRUE
          /\ UNCHANGED <<phase, local, retained, settled, response>>
Restart == /\ phase = "crashed" /\ phase' = "send"
           /\ UNCHANGED <<local, retained, settled, expired, response>>
Send == /\ phase = "send" /\ phase' = "receive"
        /\ UNCHANGED <<local, retained, settled, expired, response>>
Receive ==
    /\ phase = "receive" /\ phase' = "responded"
    /\ response' = admitRequest(TRUE, TRUE, TRUE, local \in retained,
                                local \in retained,
                                local \in retained /\ local \notin settled,
                                local = "new" \/ ~expired,
                                local = "old" /\ expired)
    /\ retained' = IF response' = "accepted" THEN retained \cup {local}
                   ELSE IF response' = "expired" THEN retained \ {local}
                   ELSE retained
    /\ UNCHANGED <<local, settled, expired>>
Reconcile ==
    /\ phase = "responded"
    /\ phase' = IF response = "expired" THEN "send" ELSE "done"
    /\ local' = IF response = "expired" /\ RenewExpired THEN "new" ELSE local
    /\ UNCHANGED <<retained, settled, expired, response>>
Next == Persist \/ ArriveBeforeCrash \/ Settle \/ Crash \/ Expire \/ Restart \/ Send \/ Receive \/ Reconcile
Spec == Init /\ [][Next]_vars /\ WF_vars(Next)
TypeOK == /\ phase \in {"initial", "prepared", "crashed", "send", "receive", "responded", "done"}
          /\ local \in {"none", "old", "new"} /\ retained \subseteq {"old", "new"}
          /\ settled \subseteq {"old"}
          /\ expired \in BOOLEAN /\ response \in {"none", "accepted", "expired", "refused"}
NeverReplaceRetained == local = "new" => "old" \notin retained
Recovers == <> (phase = "done")
====
