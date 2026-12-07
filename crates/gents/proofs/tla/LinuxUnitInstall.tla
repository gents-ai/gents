-------------------------- MODULE LinuxUnitInstall --------------------------
\* lean: none
\* crates: gents-service
\* Two installs of the same rendered unit. One manager registration fails.
\* Its cleanup must finish before another caller can accept the existing unit.
\* Start and enable retain a dependency on the accepted definition.
EXTENDS FiniteSets
CONSTANTS Serialize, LockControl
VARIABLES pc, unit, holder, control
vars == <<pc, unit, holder, control>>
Installers == {"success", "failure"}
Init == /\ pc = [i \in Installers |-> "enter"] /\ unit = FALSE /\ holder = "none" /\ control = "idle"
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
Install == /\ \E i \in Installers : Enter(i) \/ Read(i) \/ Write(i) \/ Register(i) \/ Rollback(i)
           /\ UNCHANGED control
ReadForControl == /\ control = "idle" /\ (~LockControl \/ holder = "none")
                  /\ control' = (IF unit THEN "checked" ELSE "refused")
                  /\ holder' = (IF LockControl /\ unit THEN "control" ELSE holder)
                  /\ UNCHANGED <<pc, unit>>
Activate == /\ control = "checked" /\ control' = "active"
            /\ holder' = (IF LockControl THEN "none" ELSE holder) /\ UNCHANGED <<pc, unit>>
Next == Install \/ ReadForControl \/ Activate
Spec == Init /\ [][Next]_vars
ActiveControlRetainsUnit == (control = "active") => unit
SuccessfulInstallRetainsUnit == (\E i \in Installers : pc[i] = "done") => unit
=============================================================================
