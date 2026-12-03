---- MODULE DeviceListSync ----
\* lean: DeviceList.afterSet
\* crates: gents-store
EXTENDS LeanDecision_DeviceList, Naturals

\* One device being paired with a shared home on its active device. The home
\* stores its device list; the running node admits the devices it was
\* configured with when it started, or was handed since. The pairing lists
\* the device and asks the running node to admit it; the node takes the list,
\* does not answer in time (and then holds it or not), refuses it, or has
\* stopped. The process can end at any step, and a start configures the node
\* with the stored list.
\*
\* Safeguards, each removed by one constant:
\*   StoreFirst  the list is stored before the node is asked; without it the
\*               device is stored once the node took it;
\*   Retry       a set the node did not answer in time is asked again.

CONSTANTS StoreFirst, Retry, MaxLate, MaxEnds

VARIABLES stored, held, running, call, late, ends
vars == <<stored, held, running, call, late, ends>>

Init ==
  /\ stored = FALSE
  /\ held = FALSE
  /\ running = TRUE
  /\ call = "idle"
  /\ late = 0
  /\ ends = 0

List ==
  /\ call = "idle" /\ running
  /\ call' = "asking"
  /\ stored' = StoreFirst
  /\ UNCHANGED <<held, running, late, ends>>

After(outcome, took) ==
  LET next == afterSet(outcome) IN
  /\ held' = took
  /\ stored' = CASE next = "settled" -> TRUE
                 [] next = "withdraw" -> FALSE
                 [] OTHER -> stored
  /\ call' = CASE next = "settled" -> "done"
               [] next = "again" -> IF Retry THEN "asking" ELSE "left"
               [] OTHER -> "left"

Taken ==
  /\ call = "asking" /\ running
  /\ After("taken", TRUE)
  /\ UNCHANGED <<running, late, ends>>

\* The node may hold the list or not once its answer is late.
Elapsed ==
  /\ call = "asking" /\ running /\ late < MaxLate
  /\ \E took \in {held, TRUE} : After("elapsed", took)
  /\ late' = late + 1
  /\ UNCHANGED <<running, ends>>

\* A node refuses only a list it does not hold.
Refused ==
  /\ call = "asking" /\ running /\ ~held
  /\ After("refused", FALSE)
  /\ UNCHANGED <<running, late, ends>>

\* The node stopped and the process lives on to hear of it.
NodeStopped ==
  /\ call = "asking" /\ running
  /\ After("stopped", FALSE)
  /\ running' = FALSE
  /\ UNCHANGED <<late, ends>>

\* The process ends: nothing of the call is left to act.
ProcessEnds ==
  /\ running /\ ends < MaxEnds
  /\ running' = FALSE
  /\ held' = FALSE
  /\ call' = IF call = "asking" THEN "left" ELSE call
  /\ ends' = ends + 1
  /\ UNCHANGED <<stored, late>>

Start ==
  /\ ~running
  /\ running' = TRUE
  /\ held' = stored
  /\ UNCHANGED <<stored, call, late, ends>>

Next == List \/ Taken \/ Elapsed \/ Refused \/ NodeStopped \/ ProcessEnds \/ Start
Spec == Init /\ [][Next]_vars /\ WF_vars(List) /\ WF_vars(Taken) /\ WF_vars(Start)

\* The node admits no device the home does not list.
AdmitsOnlyListed == held => stored
\* A pairing that was reported stays listed, and is admitted while the node runs.
PairedStaysAdmitted == call = "done" => (stored /\ (running => held))
\* The running node comes to hold what the home stores.
Settles == <>[](running /\ held = stored)
====
