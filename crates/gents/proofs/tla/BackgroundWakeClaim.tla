---- MODULE BackgroundWakeClaim ----
\* lean: none
\* crates: gents-session, gents-toolcalls
\* traces: violates
(***************************************************************************)
(* Background-completion notifications coalescing into a pending wake       *)
(* while the runtime claims that wake.                                      *)
(*                                                                          *)
(* A notifier's transaction (gents-session                                  *)
(* request/lifecycle/queue/atomic_inputs.rs                                 *)
(* `background_completion_transaction_attempt`) reads the pending wake,     *)
(* reuses it or creates the next one, and appends its notification bound to *)
(* that wake. A per-queue mutex orders the notifiers. The claim             *)
(* (request/lifecycle/claim.rs `claim_request_with_projection`) reads the   *)
(* session's notifications, then commits the wake as claimed with the       *)
(* notifications it read as its receipt; the wake's turn is given only      *)
(* those. The claim does not take the notifiers' mutex.                     *)
(*                                                                          *)
(* DefraDB does not validate a filtered or ordered read against a later     *)
(* insert (Lean `TransactionFence.a_filtered_read_does_not_fence_an_arrival`),*)
(* so the two conflict only as writers of one document. Every claim writes  *)
(* the session document. `ReuseWritesSession` is a notifier writing it when *)
(* it reuses a wake too, not only when it creates one                       *)
(* (`touch_wake_session_in_txn`, Lean `TransactionFence.commonWrite`). Such *)
(* a write changes the document whatever the clocks say                     *)
(* (`touch_session_in_txn`), or the store would see none.                   *)
(***************************************************************************)
\* trace actors: Read, Commit => st
EXTENDS Integers, FiniteSets

CONSTANTS
  Notifiers,          \* finished background tools of one session
  ReuseWritesSession  \* a notifier reusing a wake writes the session document

VARIABLES
  created,  \* wakes created so far; the newest is wake `created`
  pending,  \* the pending wake, or 0
  bound,    \* the wake each committed notification is bound to, or 0
  receipt,  \* notifications in the receipt of a claimed wake
  session,  \* committed writes of the session document
  st,       \* notifier: idle | read | done
  saw,      \* the pending wake the notifier's snapshot saw, or 0
  snap,     \* session version the notifier's snapshot read
  cst,      \* claim: idle | read
  csaw,     \* notifications the claim's snapshot read
  csnap     \* session version the claim's snapshot read

vars == <<created, pending, bound, receipt, session, st, saw, snap, cst, csaw, csnap>>

Init ==
  /\ created = 0 /\ pending = 0
  /\ bound = [n \in Notifiers |-> 0]
  /\ receipt = {} /\ session = 0
  /\ st = [n \in Notifiers |-> "idle"]
  /\ saw = [n \in Notifiers |-> 0]
  /\ snap = [n \in Notifiers |-> 0]
  /\ cst = "idle" /\ csaw = {} /\ csnap = 0

Published == {n \in Notifiers : bound[n] # 0}

Read(n) ==
  /\ st[n] = "idle" /\ \A m \in Notifiers : st[m] # "read"
  /\ st' = [st EXCEPT ![n] = "read"]
  /\ saw' = [saw EXCEPT ![n] = pending]
  /\ snap' = [snap EXCEPT ![n] = session]
  /\ UNCHANGED <<created, pending, bound, receipt, session, cst, csaw, csnap>>

WritesSession(n) == saw[n] = 0 \/ ReuseWritesSession

\* An aborted transaction is rebuilt from a new snapshot.
Commit(n) ==
  /\ st[n] = "read"
  /\ IF WritesSession(n) /\ snap[n] # session
       THEN /\ st' = [st EXCEPT ![n] = "idle"]
            /\ UNCHANGED <<created, pending, bound, session>>
       ELSE /\ st' = [st EXCEPT ![n] = "done"]
            /\ session' = IF WritesSession(n) THEN session + 1 ELSE session
            /\ IF saw[n] = 0
                 THEN /\ created' = created + 1 /\ pending' = created + 1
                      /\ bound' = [bound EXCEPT ![n] = created + 1]
                 ELSE /\ bound' = [bound EXCEPT ![n] = saw[n]]
                      /\ UNCHANGED <<created, pending>>
  /\ UNCHANGED <<receipt, saw, snap, cst, csaw, csnap>>

ClaimRead ==
  /\ cst = "idle" /\ pending # 0
  /\ cst' = "read" /\ csaw' = Published /\ csnap' = session
  /\ UNCHANGED <<created, pending, bound, receipt, session, st, saw, snap>>

ClaimCommit ==
  /\ cst = "read" /\ cst' = "idle"
  /\ IF csnap # session
       THEN UNCHANGED <<pending, receipt, session>>
       ELSE /\ pending' = 0 /\ receipt' = receipt \cup csaw
            /\ session' = session + 1
  /\ UNCHANGED <<created, bound, st, saw, snap, csaw, csnap>>

Next ==
  \/ \E n \in Notifiers : Read(n) \/ Commit(n)
  \/ ClaimRead \/ ClaimCommit

Fairness ==
  /\ WF_vars(ClaimRead) /\ WF_vars(ClaimCommit)
  /\ \A n \in Notifiers : WF_vars(Read(n)) /\ WF_vars(Commit(n))

Spec == Init /\ [][Next]_vars /\ Fairness

(* Properties. *)

TypeOK ==
  /\ created \in 0..Cardinality(Notifiers) /\ pending \in {0, created}
  /\ st \in [Notifiers -> {"idle", "read", "done"}]
  /\ receipt \subseteq Published

\* A published notification is in a claimed wake's receipt, or a wake that
\* will read it is still pending.
NotificationKeepsAWake == \A n \in Published : n \in receipt \/ pending # 0

\* Every finished tool's notification reaches a turn.
EveryNotificationDelivered == <>(receipt = Notifiers)

====
