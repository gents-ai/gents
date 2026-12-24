---- MODULE BackupCatchUp ----
\* lean: DeviceSwitch.tryFollow, DeviceRole.startPart, DeviceRole.settle
\* crates: gents-shared-home
EXTENDS LeanDecision_DeviceSwitch, LeanDecision_DeviceRole, Naturals

\* A running backup learns the new holder's address before or after
\* its term. Replies can be delayed or ambiguous during the handover.
\* A crash can intervene between Vera installation and the record write.
CONSTANTS RelayCertificate, CheckJournal, CheckUnique, CheckHolder, CheckTerm, CheckHandover, RecordPending
VARIABLES installed, address, journal, reply, staged, applied, saved, unsafe, stranded
vars == <<installed, address, journal, reply, staged, applied, saved, unsafe, stranded>>

Init ==
  /\ installed = FALSE /\ address = FALSE /\ journal = TRUE
  /\ reply = "none" /\ staged = FALSE /\ applied = FALSE
  /\ saved = FALSE /\ unsafe = FALSE /\ stranded = FALSE

Progress ==
  /\ \/ /\ ~installed /\ installed' = TRUE /\ UNCHANGED <<address, journal>>
     \/ /\ ~address /\ address' = TRUE /\ UNCHANGED <<installed, journal>>
     \/ /\ journal /\ journal' = FALSE /\ UNCHANGED <<installed, address>>
  /\ UNCHANGED <<reply, staged, applied, saved, unsafe, stranded>>

Probe ==
  /\ reply = "none" /\ ~staged /\ ~applied
  /\ reply' \in IF ~RelayCertificate THEN {"empty"}
                 ELSE IF installed /\ address THEN {"holder"}
                 ELSE {"empty", "ambiguous", "mismatch", "old", "undelivered"}
  /\ UNCHANGED <<installed, address, journal, staged, applied, saved, unsafe, stranded>>

Receive ==
  /\ reply # "none"
  /\ LET admit == reply # "empty" /\ tryFollow(
           ~CheckUnique \/ reply # "ambiguous", ~CheckHolder \/ reply # "mismatch",
           ~CheckTerm \/ reply # "old", ~CheckHandover \/ reply # "undelivered",
           ~CheckJournal \/ ~journal)
     IN /\ staged' = admit
        /\ unsafe' = (unsafe \/ (admit /\ (journal \/ reply # "holder")))
  /\ reply' = "none"
  /\ UNCHANGED <<installed, address, journal, applied, saved, stranded>>

Apply ==
  /\ staged /\ ~applied
  /\ applied' = TRUE /\ staged' = RecordPending
  /\ UNCHANGED <<installed, address, journal, reply, saved, unsafe, stranded>>

Finish ==
  /\ applied /\ ~saved /\ ~stranded
  /\ saved' = TRUE /\ staged' = FALSE
  /\ UNCHANGED <<installed, address, journal, reply, applied, unsafe, stranded>>

Crash ==
  /\ applied /\ ~saved
  /\ LET pending == IF staged THEN "to_backup" ELSE "none"
     IN stranded' = (~staged \/ startPart("backup", pending) # "backup"
                         \/ settle("backup", pending, "started") # "keep")
  /\ UNCHANGED <<installed, address, journal, reply, staged, applied, saved, unsafe>>

Next == Progress \/ Probe \/ Receive \/ Apply \/ Finish \/ Crash
Spec == Init /\ [][Next]_vars /\ WF_vars(Progress) /\ WF_vars(Probe)
        /\ WF_vars(Receive) /\ WF_vars(Apply) /\ WF_vars(Finish)
SettledOnly == ~unsafe
Recoverable == ~stranded
CatchesUp == <>saved
====
