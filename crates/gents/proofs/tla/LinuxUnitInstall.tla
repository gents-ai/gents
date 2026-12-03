-------------------------- MODULE LinuxUnitInstall --------------------------
\* lean: none
\* crates: gents-service
\* Two installs of the same rendered unit. One manager registration fails.
\* Its cleanup must finish before another caller can accept the existing unit.
EXTENDS FiniteSets
CONSTANT Serialize
VARIABLES pc, unit, holder
vars == <<pc, unit, holder>>
Installers == {"success", "failure"}
Init == /\ pc = [i \in Installers |-> "enter"] /\ unit = FALSE /\ holder = "none"
Enter(i) == /\ pc[i] = "enter" /\ (~Serialize \/ holder = "none")
            /\ pc' = [pc EXCEPT ![i] = "read"]
            /\ holder' = (IF Serialize THEN i ELSE holder) /\ UNCHANGED unit
Read(i) == /\ pc[i] = "read"
           /\ pc' = [pc EXCEPT ![i] = IF unit THEN "done" ELSE "write"]
           /\ holder' = (IF unit THEN "none" ELSE holder) /\ UNCHANGED unit
Write(i) == /\ pc[i] = "write" /\ unit' = TRUE
            /\ pc' = [pc EXCEPT ![i] = "register"] /\ UNCHANGED holder
Register(i) == /\ pc[i] = "register"
               /\ pc' = [pc EXCEPT ![i] = IF i = "failure" THEN "rollback" ELSE "done"]
               /\ holder' = (IF i = "failure" THEN holder ELSE "none") /\ UNCHANGED unit
Rollback(i) == /\ pc[i] = "rollback" /\ unit' = FALSE /\ holder' = "none"
               /\ pc' = [pc EXCEPT ![i] = "failed"]
Next == \E i \in Installers : Enter(i) \/ Read(i) \/ Write(i) \/ Register(i) \/ Rollback(i)
Spec == Init /\ [][Next]_vars
SuccessfulInstallRetainsUnit == (\E i \in Installers : pc[i] = "done") => unit
=============================================================================
