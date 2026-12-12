---- MODULE DeviceListSync ----
\* lean: DeviceList.afterSet, DeviceList.afterAdminister
\* crates: gents-shared-home
EXTENDS LeanDecision_DeviceList, Naturals

\* One device being paired with a shared home on its active device. The
\* account's device list is the one the deployment's finalized state holds
\* (`inState`); only an account-approved administrative request changes it.
\* The home stores its address book (`stored`); the running node admits the
\* devices it was configured with when it started, or was handed since
\* (`held`), and every device the state lists. The pairing stores the device,
\* asks the running node to admit it, and then sends the account-approved
\* request that lists it. The node takes the list, does not answer in time
\* (and then holds it or not), refuses it, or has stopped; the request
\* applies, comes back without a receipt (and then applied or not), is
\* refused, or meets a stopped node. The process can end at any step, and a
\* start configures the node with the stored list.
\*
\* Safeguards, each removed by one constant:
\*   StoreFirst  the list is stored before the node is asked; without it the
\*               device is stored once the node took it;
\*   Retry       a set the node did not answer in time is asked again;
\*   Resend      a request that came back without a receipt is sent again
\*               until it expires; without it the device is withdrawn.

CONSTANTS StoreFirst, Retry, Resend, MaxLate, MaxEnds

VARIABLES stored, held, inState, running, call, late, ends
vars == <<stored, held, inState, running, call, late, ends>>

Init ==
  /\ stored = FALSE
  /\ held = FALSE
  /\ inState = FALSE
  /\ running = TRUE
  /\ call = "idle"
  /\ late = 0
  /\ ends = 0

List ==
  /\ call = "idle" /\ running
  /\ call' = "asking"
  /\ stored' = StoreFirst
  /\ UNCHANGED <<held, inState, running, late, ends>>

After(outcome, took) ==
  LET next == afterSet(outcome) IN
  /\ held' = took
  /\ stored' = CASE next = "settled" -> TRUE
                 [] next = "withdraw" -> FALSE
                 [] OTHER -> stored
  /\ call' = CASE next = "settled" -> "administering"
               [] next = "again" -> IF Retry THEN "asking" ELSE "left"
               [] OTHER -> "left"

Taken ==
  /\ call = "asking" /\ running
  /\ After("taken", TRUE)
  /\ UNCHANGED <<inState, running, late, ends>>

\* The node may hold the list or not once its answer is late.
Elapsed ==
  /\ call = "asking" /\ running /\ late < MaxLate
  /\ \E took \in {held, TRUE} : After("elapsed", took)
  /\ late' = late + 1
  /\ UNCHANGED <<inState, running, ends>>

\* A node refuses only a list it does not hold.
Refused ==
  /\ call = "asking" /\ running /\ ~held
  /\ After("refused", FALSE)
  /\ UNCHANGED <<inState, running, late, ends>>

\* The node stopped and the process lives on to hear of it.
NodeStopped ==
  /\ call = "asking" /\ running
  /\ After("stopped", FALSE)
  /\ running' = FALSE
  /\ UNCHANGED <<inState, late, ends>>

AfterAdminister(outcome, expired) ==
  LET next == afterAdminister(outcome, expired) IN
  CASE next = "settled" -> call' = "done" /\ UNCHANGED stored
    [] next = "resend" ->
         IF Resend THEN call' = "administering" /\ UNCHANGED stored
         ELSE call' = "withdrawn" /\ stored' = FALSE
    [] next = "withdraw" -> call' = "withdrawn" /\ stored' = FALSE
    [] OTHER -> call' = "left" /\ UNCHANGED stored

Applied ==
  /\ call = "administering" /\ running
  /\ inState' = TRUE
  /\ AfterAdminister("applied", FALSE)
  /\ UNCHANGED <<held, running, late, ends>>

\* No receipt came: the request applied or not. It expires once answers
\* have been late MaxLate times in all.
Unanswered ==
  /\ call = "administering" /\ running /\ late < MaxLate
  /\ inState' \in {inState, TRUE}
  /\ late' = late + 1
  /\ AfterAdminister("unanswered", late + 1 = MaxLate)
  /\ UNCHANGED <<held, running, ends>>

\* The deployment refuses a request whose change its state does not show.
AdminRefused ==
  /\ call = "administering" /\ running /\ ~inState
  /\ AfterAdminister("refused", FALSE)
  /\ UNCHANGED <<held, inState, running, late, ends>>

AdminStopped ==
  /\ call = "administering" /\ running
  /\ inState' \in {inState, TRUE}
  /\ running' = FALSE
  /\ held' = FALSE
  /\ AfterAdminister("stopped", FALSE)
  /\ UNCHANGED <<late, ends>>

\* A withdrawn device is handed to the running node off the list again.
Rehand ==
  /\ call = "withdrawn" /\ running /\ held /\ ~stored
  /\ held' = FALSE
  /\ UNCHANGED <<stored, inState, running, call, late, ends>>

\* The process ends: nothing of the call is left to act.
ProcessEnds ==
  /\ running /\ ends < MaxEnds
  /\ running' = FALSE
  /\ held' = FALSE
  /\ call' = IF call \in {"asking", "administering"} THEN "left" ELSE call
  /\ ends' = ends + 1
  /\ UNCHANGED <<stored, inState, late>>

Start ==
  /\ ~running
  /\ running' = TRUE
  /\ held' = stored
  /\ UNCHANGED <<stored, inState, call, late, ends>>

Next == List \/ Taken \/ Elapsed \/ Refused \/ NodeStopped
        \/ Applied \/ Unanswered \/ AdminRefused \/ AdminStopped \/ Rehand
        \/ ProcessEnds \/ Start
Spec == Init /\ [][Next]_vars /\ WF_vars(List) /\ WF_vars(Taken) /\ WF_vars(Applied)
        /\ WF_vars(Rehand) /\ WF_vars(Start)

\* The node admits by its own list no device the home does not store, but
\* a withdrawn one until it is handed the list without it.
AdmitsOnlyListed == held => (stored \/ call = "withdrawn")
\* A pairing that was reported is listed in the state and stored, and is
\* admitted while the node runs.
PairedStaysAdmitted == call = "done" => (inState /\ stored /\ (running => held))
\* The home never withdraws from its address book a device the state lists.
WithdrawnIsUnlisted == call = "withdrawn" => ~inState
\* The running node comes to hold what the home stores.
Settles == <>[](running /\ held = stored)
====
