---- MODULE DeviceRole ----
\* lean: DeviceRole.startPart, DeviceRole.settle
\* crates: gents-store
EXTENDS LeanDecision_DeviceRole, Naturals

\* A device D of a shared home switches its part with the account's other
\* device O, and its process may end at any step; the next start settles the
\* home's record with the term D's node holds. D either takes the home over
\* (it is O's backup) or hands it to O (it is active): a takeover records it
\* pending, Vera accepts the certificate naming D and restarts D's node as
\* the active device, and the home records the part; a handover announces
\* it, records it pending, gives O the certificate (O is active from then
\* on), Vera follows O, and the home records the part. `truth` is the device
\* the newest issued certificate names. D's directory holds the certificate
\* it accepted (`holder`), whether it last ran as a backup and an announced
\* handover. A start tries `startPart` and settles a refusal with `settle`.
\*
\* Safeguards, each removed by one constant:
\*   Pending      a switch is recorded pending before Vera is asked; without
\*                it the record is written only after Vera switched;
\*   BeforeIssue  a handover is recorded pending before its certificate
\*                leaves D; without it, after.

CONSTANTS Pending, BeforeIssue

VARIABLES record, pending, holder, lastBackup, announced, truth, running, pc
vars == <<record, pending, holder, lastBackup, announced, truth, running, pc>>

Init ==
  /\ ( \/ /\ record = "active" /\ holder = "D" /\ lastBackup = FALSE /\ truth = "D"
          /\ running = "active" /\ pc = "handover"
       \/ /\ record = "backup" /\ holder \in {"none", "O"} /\ lastBackup = TRUE /\ truth = "O"
          /\ running = "backup" /\ pc = "takeover" )
  /\ pending = "none"
  /\ announced = FALSE

\* The takeover of a backup.
TakeoverPending ==
  /\ pc = "takeover"
  /\ pending' = IF Pending THEN "to_active" ELSE "none"
  /\ pc' = "accept"
  /\ UNCHANGED <<record, holder, lastBackup, announced, truth, running>>

Accept ==
  /\ pc = "accept"
  /\ holder' = "D" /\ truth' = "D" /\ lastBackup' = FALSE /\ running' = "active"
  /\ pc' = "record"
  /\ UNCHANGED <<record, pending, announced>>

\* The handover of the active device.
Announce ==
  /\ pc = "handover"
  /\ announced' = TRUE
  /\ pc' = IF BeforeIssue THEN "handover_pending" ELSE "issue"
  /\ UNCHANGED <<record, pending, holder, lastBackup, truth, running>>

HandoverPending ==
  /\ pc = "handover_pending"
  /\ pending' = "to_backup"
  /\ pc' = IF BeforeIssue THEN "issue" ELSE "follow"
  /\ UNCHANGED <<record, holder, lastBackup, announced, truth, running>>

Issue ==
  /\ pc = "issue"
  /\ truth' = "O"
  /\ pc' = IF BeforeIssue THEN "follow" ELSE "handover_pending"
  /\ UNCHANGED <<record, pending, holder, lastBackup, announced, running>>

Follow ==
  /\ pc = "follow"
  /\ holder' = "O" /\ announced' = FALSE /\ lastBackup' = TRUE /\ running' = "backup"
  /\ pc' = "record"
  /\ UNCHANGED <<record, pending, truth>>

Record ==
  /\ pc = "record"
  /\ record' = running /\ pending' = "none"
  /\ pc' = "done"
  /\ UNCHANGED <<holder, lastBackup, announced, truth, running>>

Crash ==
  /\ pc \notin {"done", "restart", "failed"}
  /\ running' = "down"
  /\ pc' = "restart"
  /\ UNCHANGED <<record, pending, holder, lastBackup, announced, truth>>

\* How D's node answers a start in `part`, as vera.rs does.
Outcome(part) ==
  IF part = "backup" THEN "started"
  ELSE IF holder = "O" THEN "superseded"
  ELSE IF announced THEN "handed_over"
  ELSE IF lastBackup THEN "not_certified"
  ELSE "started"

StartAs(part) ==
  /\ running' = part
  /\ record' = part
  /\ pending' = "none"
  /\ lastBackup' = (part = "backup" \/ lastBackup)
  /\ pc' = "done"

Restart ==
  /\ pc = "restart"
  /\ LET tried == startPart(record, pending)
         next == settle(record, pending, Outcome(tried))
     IN CASE next = "keep" ->
               /\ StartAs(tried) /\ UNCHANGED <<holder, announced, truth>>
          [] next = "back_to_recorded" \/ next = "follow_holder" ->
               /\ StartAs("backup") /\ UNCHANGED <<holder, announced, truth>>
          [] next = "resume" ->
               /\ announced' = FALSE
               /\ StartAs("active") /\ UNCHANGED <<holder, truth>>
          [] OTHER ->
               /\ running' = "failed" /\ pc' = "failed"
               /\ UNCHANGED <<record, pending, holder, lastBackup, announced, truth>>

Next == TakeoverPending \/ Accept \/ Announce \/ HandoverPending \/ Issue \/ Follow
        \/ Record \/ Crash \/ Restart
Spec == Init /\ [][Next]_vars /\ WF_vars(Next)

\* D never proposes while the newest certificate names O: an announced
\* handover holds its proposals.
NoFork == ~(running = "active" /\ ~announced /\ truth = "O")
\* Once settled, the node runs in the part the home records.
Recorded == pc = "done" => record = running
\* A start never fails to settle.
Starts == pc # "failed"
\* A takeover Vera accepted stays: D validates once settled.
TakeoverKept ==
  (pc = "done" /\ truth = "D" /\ holder = "D" /\ ~announced) => running = "active"
Settles == <>(pc = "done")
====
