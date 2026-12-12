---- MODULE FireBudgetAdmission ----
\* lean: none
\* crates: gents-automation, gents-schemas
\* models: Triggers.FireBudget.commitConcurrent, Triggers.FireBudget.commitActorBudgeted, Triggers.FireBudget.commitGlobalSequence, Triggers.FireBudget.admitOn, TransactionFence.conflicts
\* Concurrent admissions of fires of one Trigger against its rolling budget,
\* including re-targeting across admitting Agents under `children` ACP.
\*
\* Each admission (`lifecycle.admit_trigger_delivery`) runs as the Trigger's
\* current admitting actor `target[a]`: under `children` ACP it reads only its
\* own receipts (`receipts[target[a]]`), counts them in `stage_budget`, and
\* inserts its receipt at `fire_sequence = seen[a]`. With `UniqueSequence` and
\* `ActorScoped` TRUE, the unique index `(owner_did, trigger_id, actor_did,
\* fire_sequence)` aborts stale concurrent commits by the SAME actor while
\* letting a re-targeted actor start cleanly at sequence `0`. With
\* `UniqueSequence = FALSE`, count-by-scan alone violates `BudgetBound`. With
\* `ActorScoped = FALSE`, a global `(owner_did, trigger_id, fire_sequence)`
\* unique index collides permanently with the prior actor's sequence `0` after
\* re-targeting, violating `AllSettle`.
EXTENDS Naturals

CONSTANTS
  Admissions,      \* fires of the Trigger admitted
  Actors,          \* distinct admitting actors (1 for single-agent, 2 for retarget)
  Budget,          \* max_fires_per_hour per admitting actor
  Seeded,          \* receipts already in actor 1's window
  UniqueSequence,  \* whether fire_sequence has a unique index
  ActorScoped      \* whether the unique index includes actor_did

ASSUME /\ Admissions \in Nat \ {0}
       /\ Actors \in Nat \ {0}
       /\ Budget \in Nat \ {0}
       /\ Seeded \in Nat

VARIABLES
  receipts,  \* per actor: committed receipts in the window (sequences 0..receipts[ac]-1)
  phase,     \* per admission: "idle", "read", "done"
  seen       \* per admission: the admitting actor's receipt count read

vars == <<receipts, phase, seen>>
A == 1..Admissions
AC == 1..Actors

\* When Actors = 1, every admission runs as actor 1. When Actors > 1, admission 1
\* runs as actor 1 and remaining admissions run as actor 2 (re-targeted Trigger).
Target(a) == IF Actors = 1 THEN 1 ELSE IF a = 1 THEN 1 ELSE 2

TypeOK ==
  /\ receipts \in [AC -> Nat]
  /\ phase \in [A -> {"idle", "read", "done"}]
  /\ seen \in [A -> Nat]

Init ==
  /\ receipts = [ac \in AC |-> IF ac = 1 THEN Seeded ELSE 0]
  /\ phase = [a \in A |-> "idle"]
  /\ seen = [a \in A |-> 0]

\* Under `children` ACP, actor `Target(a)` reads only its own receipts.
Read(a) ==
  /\ phase[a] = "idle"
  /\ phase' = [phase EXCEPT ![a] = "read"]
  /\ seen' = [seen EXCEPT ![a] = receipts[Target(a)]]
  /\ UNCHANGED receipts

\* Below the budget the admission inserts its receipt at sequence seen[a].
\* Under ActorScoped = TRUE, sequence conflicts check only Target(a)'s partition.
\* Under ActorScoped = FALSE, sequence conflicts check EVERY actor's receipts.
SeqConflict(a) ==
  IF ActorScoped
    THEN seen[a] # receipts[Target(a)]
    ELSE \E ac \in AC : seen[a] < receipts[ac]

Commit(a) ==
  /\ phase[a] = "read"
  /\ IF seen[a] >= Budget
       THEN /\ phase' = [phase EXCEPT ![a] = "done"]
            /\ UNCHANGED <<receipts, seen>>
       ELSE IF UniqueSequence /\ SeqConflict(a)
         THEN /\ phase' = [phase EXCEPT ![a] = "idle"]
              /\ UNCHANGED <<receipts, seen>>
         ELSE /\ receipts' = [receipts EXCEPT ![Target(a)] = @ + 1]
              /\ phase' = [phase EXCEPT ![a] = "done"]
              /\ UNCHANGED seen

Next == \E a \in A : Read(a) \/ Commit(a)

Spec == Init /\ [][Next]_vars /\ WF_vars(Next)

BudgetBound ==
  \A ac \in AC :
    receipts[ac] <= (IF ac = 1 /\ Seeded > Budget THEN Seeded ELSE Budget)

AllSettle == <>(\A a \in A : phase[a] = "done")
====
