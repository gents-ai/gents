---- MODULE DeviceRole ----
\* lean: DeviceRole.startPart, DeviceRole.settle
\* crates: gents-store, gents-shared-home
EXTENDS LeanDecision_DeviceRole, Naturals

\* A device D of a shared home switches its part with the account's other
\* device O, and its process may end at any step; the next start opens the node
\* twice — preflight (`start_preflight`) and then the served node
\* (`start_node_with_plugins`) — settling the home's record with the term D's
\* node holds. D either takes the home over (it is O's backup) or hands it to O
\* (it is active): a takeover records it pending, Vera accepts the certificate
\* naming D and restarts D's node as the active device, and the home records
\* the part; a handover announces it, records it pending, gives O the
\* certificate (O is active from then on), Vera follows O, and the home records
\* the part. While D is down, the account may also recover the home to O,
\* leaving D's record still active; preflight may finish before D's node learns
\* O's later term and store it on disk before the served open runs. `truth` is
\* the device the newest issued certificate names. D's directory holds the
\* certificate it accepted (`holder`), whether it last ran as a backup and an
\* announced handover. Each open tries `startPart` and settles a refusal with
\* `settle`.
\*
\* Safeguards, each removed by one constant:
\*   Pending      a switch is recorded pending before Vera is asked; without
\*                it the record is written only after Vera switched;
\*   BeforeIssue  a handover is recorded pending before its certificate
\*                leaves D; without it, after;
\*   SettleServed the served node open settles a term refusal with `settle`,
\*                just as preflight does; without it, a later term learned
\*                during or after preflight fails the served start.

CONSTANTS Pending, BeforeIssue, SettleServed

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
  /\ pc \notin {"done", "restart", "serve", "failed"}
  /\ running' = "down"
  /\ pc' = "restart"
  /\ UNCHANGED <<record, pending, holder, lastBackup, announced, truth>>

\* While D is down after crashing as active, the account certifies O in a later
\* term. D's disk still records D as active until D's node learns O's term.
AccountRecover ==
  /\ pc = "restart"
  /\ record = "active" /\ pending = "none" /\ truth = "D" /\ ~announced
  /\ truth' = "O"
  /\ UNCHANGED <<record, pending, holder, lastBackup, announced, running, pc>>

\* How D's node answers a start in `part`, as vera.rs does.
Outcome(part) ==
  IF part = "backup" THEN "started"
  ELSE IF holder = "O" THEN "superseded"
  ELSE IF announced THEN "handed_over"
  ELSE IF lastBackup THEN "not_certified"
  ELSE "started"

PreflightAs(part) ==
  /\ running' = "down"
  /\ record' = part
  /\ pending' = "none"
  /\ lastBackup' = (part = "backup" \/ lastBackup)
  /\ pc' = "serve"

\* Open #1 (`start_preflight`): tries `startPart`, settles any refusal, and
\* closes the temporary preflight node. When O already holds a later term, D's
\* node learns O's certificate either during preflight (refusing preflight) or
\* before the temporary node closes (persisted to disk before Serve opens).
Preflight ==
  /\ pc = "restart"
  /\ LET tried == startPart(record, pending)
         next == settle(record, pending, Outcome(tried))
     IN CASE next = "keep" ->
               /\ PreflightAs(tried)
               /\ holder' = IF truth = "O" THEN "O" ELSE holder
               /\ UNCHANGED <<announced, truth>>
          [] next = "back_to_recorded" \/ next = "follow_holder" ->
               /\ PreflightAs("backup") /\ UNCHANGED <<holder, announced, truth>>
          [] next = "resume" ->
               /\ announced' = FALSE
               /\ PreflightAs("active") /\ UNCHANGED <<holder, truth>>
          [] OTHER ->
               /\ running' = "failed" /\ pc' = "failed"
               /\ UNCHANGED <<record, pending, holder, lastBackup, announced, truth>>

StartAs(part) ==
  /\ running' = part
  /\ record' = part
  /\ pending' = "none"
  /\ lastBackup' = (part = "backup" \/ lastBackup)
  /\ pc' = "done"

\* Open #2 (`start_node_with_plugins`): opens the served node. With
\* `SettleServed`, a term refusal settles through `settle` and retries; without
\* it, any refusal fails the served start.
Serve ==
  /\ pc = "serve"
  /\ LET tried == startPart(record, pending)
         out == Outcome(tried)
         next == settle(record, pending, out)
     IN IF out = "started" THEN
          /\ StartAs(tried) /\ UNCHANGED <<holder, announced, truth>>
        ELSE IF ~SettleServed THEN
          /\ running' = "failed" /\ pc' = "failed"
          /\ UNCHANGED <<record, pending, holder, lastBackup, announced, truth>>
        ELSE CASE next = "keep" ->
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
        \/ Record \/ Crash \/ AccountRecover \/ Preflight \/ Serve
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
