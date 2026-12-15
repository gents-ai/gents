---- MODULE SchemaViewAdmission ----
\* lean: SchemaView.sourceRefusal
\* crates: gents-store
\* models: SchemaView.changeRefusal
(***************************************************************************)
(* Two schema changes of the store owner on one node, each decided and     *)
(* then published (`ConfigAccess::add_schema_view`,                        *)
(* `patch_collection_schema`).                                             *)
(*                                                                         *)
(* A virtual view `V` reads an application collection without a `@policy`. *)
(* The copier creates a materialized view over `V`; the patcher points `V` *)
(* at a collection with a `@policy`. Each decides over the definitions it  *)
(* reads, and DefraDB builds the copy from the definitions that are active *)
(* when the creation is published, not from the ones the copier decided    *)
(* over.                                                                   *)
(*  - `HoldGate`: the node's schema-change gate is held from a change's    *)
(*    decision until it is published and its copy built, so the other      *)
(*    change is decided over what the first one left.                      *)
(***************************************************************************)
EXTENDS LeanDecision_SchemaView

CONSTANT HoldGate

Changes == {"copier", "patcher"}

VARIABLES
  reads,     \* the collection `V` reads: "open" | "protected"
  copy,      \* the rows the materialized view holds: "absent" | "open" | "protected"
  phase,     \* per change: "idle" | "decided" | "done"
  admitted,  \* per change: the decision it took
  gate       \* "free" or the change inside its schema-change window
vars == <<reads, copy, phase, admitted, gate>>

Admits(storage, sourceHasPolicy) ==
  sourceRefusal(storage, FALSE, "application", sourceHasPolicy, FALSE) = "none"

\* The materialized view reaches what `V` reads.
CopierAdmitted == Admits("materialized", reads = "protected")

\* `changeRefusal`: the patch establishes `V` over the protected collection,
\* and the materialized view, admitted before it, is held to what it would
\* then reach.
PatcherAdmitted ==
  /\ Admits("virtual", TRUE)
  /\ copy # "absent" => Admits("materialized", TRUE)

Init ==
  /\ reads = "open" /\ copy = "absent"
  /\ phase = [change \in Changes |-> "idle"]
  /\ admitted = [change \in Changes |-> FALSE]
  /\ gate = "free"

Decide(change) ==
  /\ phase[change] = "idle"
  /\ HoldGate => gate = "free"
  /\ gate' = IF HoldGate THEN change ELSE gate
  /\ admitted' = [admitted EXCEPT ![change] =
       IF change = "copier" THEN CopierAdmitted ELSE PatcherAdmitted]
  /\ phase' = [phase EXCEPT ![change] = "decided"]
  /\ UNCHANGED <<reads, copy>>

Publish(change) ==
  /\ phase[change] = "decided"
  /\ copy' = IF change = "copier" /\ admitted[change] THEN reads ELSE copy
  /\ reads' = IF change = "patcher" /\ admitted[change] THEN "protected" ELSE reads
  /\ gate' = IF gate = change THEN "free" ELSE gate
  /\ phase' = [phase EXCEPT ![change] = "done"]
  /\ UNCHANGED admitted

Decides == \E change \in Changes: Decide(change)
Publishes == \E change \in Changes: Publish(change)
Next == Decides \/ Publishes

Spec == Init /\ [][Next]_vars

NoCopyOfProtected == copy # "protected"
====
