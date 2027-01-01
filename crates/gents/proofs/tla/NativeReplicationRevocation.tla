---- MODULE NativeReplicationRevocation ----
\* lean: none
\* crates: gents-p2p, gents-tools
\* models: P2pReplication.decide, PairingReconcile.OwnedDiff.nothing_desired_tears_down_every_applied_route
(***************************************************************************)
(* The writers of one peer's replicator on one node.                       *)
(*                                                                         *)
(* The transport holds one replicator per peer, and adding one sets its    *)
(* collections to exactly the ones given, so every writer that keeps what  *)
(* the replicator carries reads it and names it again:                     *)
(*  - the adder is `db p2p collections add` (`add_peer_collections`),      *)
(*    admitted by Lean's `P2pReplication.decide`: the peer is enrolled and *)
(*    its enrollment route is applied;                                     *)
(*  - the remover is `db p2p collections remove`                           *)
(*    (`remove_peer_collections`);                                         *)
(*  - the reconciler repairs the enrollment route beside the collections   *)
(*    it does not own and, once the enrollment is closed, tears the peer   *)
(*    down (`OwnedDiff.nothing_desired_tears_down_every_applied_route`)    *)
(*    by barring it in the transport (`deny_peer`), which removes every    *)
(*    replicator toward it in the same step, and admitting it again so its *)
(*    revocation still reaches it and it can enroll again;                 *)
(*  - the pusher delivers one enrollment document to an enrolled peer      *)
(*    over a temporary route (`push_enrollment_document`);                 *)
(*  - the operator revokes the enrollment, a document commit outside the   *)
(*    replicator.                                                          *)
(*                                                                         *)
(* Safeguards:                                                             *)
(*  - `Serialized`: each writer holds the peer's replicator lock from its  *)
(*    read of the live replicator to its write.                            *)
(*  - `RecheckInLock`: the adder reads the enrollment while it holds the   *)
(*    lock, not before it.                                                 *)
(*  - `PushKeepsCarried`: the pusher names the carried collections beside  *)
(*    its own and removes only its own.                                    *)
(***************************************************************************)
EXTENDS Naturals

CONSTANTS
  Serialized,        \* writers hold the peer's replicator lock from read to write
  RecheckInLock,     \* the adder reads the enrollment inside the lock
  PushKeepsCarried,  \* the pusher re-adds what the replicator carries
  MaxRepairs         \* route repairs the reconciler runs

VARIABLES
  enrolled,    \* the peer holds an approved enrollment
  applied,     \* the reconciler's applied record for the enrollment route
  live,        \* collections the peer's live replicator carries
  lock,        \* holder of the peer's replicator lock
  adder,       \* "idle" | "checked" | "held" | "read" | "write" | "done"
  adderOk,     \* the adder's enrollment read
  adderSnap,   \* the adder's read of the live replicator
  addResult,   \* "none" | "added" | "refused"
  remover,     \* "idle" | "held" | "done"
  recon,       \* "idle" | "held" | "write"
  reconSnap,   \* the reconciler's read of the live replicator
  repairs,     \* repairs run
  pusher,      \* "idle" | "held" | "write" | "cleanup" | "done"
  pusherSnap,  \* the pusher's read of the live replicator
  tornDown     \* ghost: the teardown ran

vars == <<enrolled, applied, live, lock, adder, adderOk, adderSnap,
          addResult, remover, recon, reconSnap, repairs, pusher, pusherSnap,
          tornDown>>

Collections == {"route", "old", "new", "boot"}
Replicated == {"route", "old", "new"}

TypeOK ==
  /\ enrolled \in BOOLEAN
  /\ applied \in BOOLEAN
  /\ live \subseteq Collections
  /\ lock \in {"free", "adder", "remover", "recon", "pusher"}
  /\ adder \in {"idle", "checked", "held", "read", "write", "done"}
  /\ adderOk \in BOOLEAN
  /\ adderSnap \subseteq Collections
  /\ addResult \in {"none", "added", "refused"}
  /\ remover \in {"idle", "held", "done"}
  /\ recon \in {"idle", "held", "write"}
  /\ reconSnap \subseteq Collections
  /\ repairs \in 0..MaxRepairs
  /\ pusher \in {"idle", "held", "write", "cleanup", "done"}
  /\ pusherSnap \subseteq Collections
  /\ tornDown \in BOOLEAN

Init ==
  /\ enrolled = TRUE
  /\ applied = TRUE
  /\ live = {"route", "old"}
  /\ lock = "free"
  /\ adder = "idle"
  /\ adderOk = FALSE
  /\ adderSnap = {}
  /\ addResult = "none"
  /\ remover = "idle"
  /\ recon = "idle"
  /\ reconSnap = {}
  /\ repairs = 0
  /\ pusher = "idle"
  /\ pusherSnap = {}
  /\ tornDown = FALSE

Acquire(actor) == IF Serialized THEN lock = "free" /\ lock' = actor ELSE UNCHANGED lock
Release == IF Serialized THEN lock' = "free" ELSE UNCHANGED lock

\* `P2pReplication.decide` for `collectionsAdd` under an administrator with
\* the mutation grant.
AddAdmitted == enrolled /\ applied

AdderCheckOutside ==
  /\ ~RecheckInLock
  /\ adder = "idle"
  /\ adderOk' = AddAdmitted
  /\ adder' = IF AddAdmitted THEN "checked" ELSE "done"
  /\ addResult' = IF AddAdmitted THEN addResult ELSE "refused"
  /\ UNCHANGED <<enrolled, applied, live, lock, adderSnap, remover, recon,
                 reconSnap, repairs, pusher, pusherSnap, tornDown>>

AdderAcquire ==
  /\ adder = IF RecheckInLock THEN "idle" ELSE "checked"
  /\ Acquire("adder")
  /\ adder' = "held"
  /\ UNCHANGED <<enrolled, applied, live, adderOk, adderSnap, addResult,
                 remover, recon, reconSnap, repairs, pusher, pusherSnap, tornDown>>

AdderDecide ==
  /\ adder = "held"
  /\ LET ok == IF RecheckInLock THEN AddAdmitted ELSE adderOk IN
       /\ adderOk' = ok
       /\ IF ok
            THEN adder' = "read" /\ UNCHANGED <<lock, addResult>>
            ELSE adder' = "done" /\ addResult' = "refused" /\ Release
  /\ UNCHANGED <<enrolled, applied, live, adderSnap, remover, recon,
                 reconSnap, repairs, pusher, pusherSnap, tornDown>>

AdderRead ==
  /\ adder = "read"
  /\ adderSnap' = live
  /\ adder' = "write"
  /\ UNCHANGED <<enrolled, applied, live, lock, adderOk, addResult, remover,
                 recon, reconSnap, repairs, pusher, pusherSnap, tornDown>>

AdderWrite ==
  /\ adder = "write"
  /\ live' = adderSnap \cup {"new"}
  /\ addResult' = "added"
  /\ adder' = "done"
  /\ Release
  /\ UNCHANGED <<enrolled, applied, adderOk, adderSnap, remover, recon,
                 reconSnap, repairs, pusher, pusherSnap, tornDown>>

RemoverAcquire ==
  /\ remover = "idle"
  /\ Acquire("remover")
  /\ remover' = "held"
  /\ UNCHANGED <<enrolled, applied, live, adder, adderOk, adderSnap,
                 addResult, recon, reconSnap, repairs, pusher, pusherSnap, tornDown>>

RemoverDelete ==
  /\ remover = "held"
  /\ live' = live \ {"old"}
  /\ remover' = "done"
  /\ Release
  /\ UNCHANGED <<enrolled, applied, adder, adderOk, adderSnap, addResult,
                 recon, reconSnap, repairs, pusher, pusherSnap, tornDown>>

ReconAcquire ==
  /\ recon = "idle"
  /\ enrolled
  /\ repairs < MaxRepairs
  /\ Acquire("recon")
  /\ recon' = "held"
  /\ UNCHANGED <<enrolled, applied, live, adder, adderOk, adderSnap,
                 addResult, remover, reconSnap, repairs, pusher, pusherSnap, tornDown>>

ReconRead ==
  /\ recon = "held"
  /\ IF enrolled
       THEN reconSnap' = live /\ recon' = "write" /\ UNCHANGED lock
       ELSE recon' = "idle" /\ Release /\ UNCHANGED reconSnap
  /\ UNCHANGED <<enrolled, applied, live, adder, adderOk, adderSnap,
                 addResult, remover, repairs, pusher, pusherSnap, tornDown>>

ReconRepair ==
  /\ recon = "write"
  /\ live' = reconSnap \cup {"route"}
  /\ recon' = "idle"
  /\ repairs' = repairs + 1
  /\ Release
  /\ UNCHANGED <<enrolled, applied, adder, adderOk, adderSnap, addResult,
                 remover, reconSnap, pusher, pusherSnap, tornDown>>

ReconTeardown ==
  /\ recon = "idle"
  /\ ~enrolled
  /\ ~tornDown
  /\ Serialized => lock = "free"
  /\ live' = {}
  /\ applied' = FALSE
  /\ tornDown' = TRUE
  /\ UNCHANGED <<enrolled, lock, adder, adderOk, adderSnap, addResult, remover,
                 recon, reconSnap, repairs, pusher, pusherSnap>>

PusherAcquire ==
  /\ pusher = "idle"
  /\ enrolled
  /\ Acquire("pusher")
  /\ pusher' = "held"
  /\ UNCHANGED <<enrolled, applied, live, adder, adderOk, adderSnap,
                 addResult, remover, recon, reconSnap, repairs, pusherSnap, tornDown>>

PusherRead ==
  /\ pusher = "held"
  /\ pusherSnap' = live
  /\ pusher' = "write"
  /\ UNCHANGED <<enrolled, applied, live, lock, adder, adderOk, adderSnap,
                 addResult, remover, recon, reconSnap, repairs, tornDown>>

PusherInstall ==
  /\ pusher = "write"
  /\ live' = IF PushKeepsCarried THEN pusherSnap \cup {"boot"} ELSE {"boot"}
  /\ pusher' = "cleanup"
  /\ UNCHANGED <<enrolled, applied, lock, adder, adderOk, adderSnap,
                 addResult, remover, recon, reconSnap, repairs, pusherSnap, tornDown>>

PusherCleanup ==
  /\ pusher = "cleanup"
  /\ live' = live \ {"boot"}
  /\ pusher' = "done"
  /\ Release
  /\ UNCHANGED <<enrolled, applied, adder, adderOk, adderSnap, addResult,
                 remover, recon, reconSnap, repairs, pusherSnap, tornDown>>

OperatorRevoke ==
  /\ enrolled
  /\ enrolled' = FALSE
  /\ UNCHANGED <<applied, live, lock, adder, adderOk, adderSnap, addResult,
                 remover, recon, reconSnap, repairs, pusher, pusherSnap, tornDown>>

Next ==
  \/ AdderCheckOutside
  \/ AdderAcquire
  \/ AdderDecide
  \/ AdderRead
  \/ AdderWrite
  \/ RemoverAcquire
  \/ RemoverDelete
  \/ ReconAcquire
  \/ ReconRead
  \/ ReconRepair
  \/ ReconTeardown
  \/ PusherAcquire
  \/ PusherRead
  \/ PusherInstall
  \/ PusherCleanup
  \/ OperatorRevoke

Spec == Init /\ [][Next]_vars /\ WF_vars(Next)

\* Once the teardown ran, nothing replicates toward the peer again.
RevokedPeerCarriesNothing == tornDown => live \cap Replicated = {}

\* A completed add stays carried until the peer is torn down.
AddSurvives == (addResult = "added" /\ ~tornDown) => "new" \in live

\* A removed collection is not replicated again.
RemovedStaysRemoved == remover = "done" => "old" \notin live

\* A collection nobody removed stays carried until the peer is torn down.
CarriedSurvives == (remover = "idle" /\ ~tornDown) => "old" \in live

\* A revoked peer is torn down.
RevokedPeerIsTornDown == ~enrolled ~> tornDown

====
