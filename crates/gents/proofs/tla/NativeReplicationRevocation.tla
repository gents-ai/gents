---- MODULE NativeReplicationRevocation ----
\* lean: PeerAdmission.decide, PeerAdmission.recordsReceipt
\* crates: gents-p2p, gents-tools
\* models: P2pReplication.decide, PeerAdmission.applied, PeerAdmission.pass
(***************************************************************************)
(* The writers of one peer's replicator on one node, across the peer's     *)
(* enrollment generations.                                                 *)
(*                                                                         *)
(* The transport holds one durable replicator per peer, and adding one     *)
(* sets its collections to exactly the ones given, so every writer that    *)
(* keeps what the replicator carries reads it and names it again:          *)
(*  - the adder is `db p2p collections add` (`builtin/p2p/replication.rs`  *)
(*    in gents-tools, `add_peer_collections`), admitted by Lean's          *)
(*    `P2pReplication.decide`: the peer is enrolled and its route receipt  *)
(*    is recorded;                                                         *)
(*  - the remover is `db p2p collections remove`                           *)
(*    (`remove_peer_collections`);                                         *)
(*  - the admission loop (`run_peer_admission`, `peer_admission.rs`) reads *)
(*    the peer's standing, takes the actions `PeerAdmission.decide` names, *)
(*    at most two in a pass (`PeerAdmission.pass`), and records the route  *)
(*    receipt when `PeerAdmission.recordsReceipt` says so. It installs no  *)
(*    replicator;                                                          *)
(*  - the pusher delivers one enrollment document over a temporary route   *)
(*    (`push_enrollment_document`, `enrollment_candidate.rs`), whatever    *)
(*    the peer's standing;                                                 *)
(*  - the operator revokes the enrollment, its lease runs out, the peer    *)
(*    renews within its generation and enrolls again under a new one:      *)
(*    document commits outside the replicator. The authority may become    *)
(*    unreadable and readable.                                             *)
(* The process may crash once: it forgets what it admitted, what it barred *)
(* and what its writers were doing, while the replicator, the receipt and  *)
(* the enrollment are durable. A run may also begin in a process restarted *)
(* over an earlier one's replicator. The peer connects and disconnects at  *)
(* will, and the loop's read of the sessions may fail.                     *)
(*                                                                         *)
(* External premise (pinned DefraDB `deny_peer`): a teardown is three      *)
(* transport steps. The peer is barred, which ends its sessions; every     *)
(* replicator toward it is deregistered; `allow_peer` lifts the bar. One   *)
(* transport call in a run may fail, which ends the pass where it stands.  *)
(* The bar lives in the process, so a crash lifts it. A dial succeeds, and *)
(* a pass that finds nothing to do changes nothing, so it is not a step.   *)
(*                                                                         *)
(* Safeguards:                                                             *)
(*  - `Holders`: each writer holds the peer (`PeerReplicators::hold`,      *)
(*    `peer_replicator.rs`) from its read of the live replicator to its    *)
(*    write.                                                               *)
(*  - `RecheckInLock`: the adder reads the enrollment and the receipt      *)
(*    while it holds the peer, not before it.                              *)
(*  - `PushKeepsCarried`: the pusher names the carried collections beside  *)
(*    its own and removes only its own.                                    *)
(*  - `TeardownReads`: a peer that is no member is torn down when this     *)
(*    process admitted it ("admitted") and when the transport still        *)
(*    replicates toward it ("replicating"), which a crash cannot forget.   *)
(*  - `NamesLapsed`: the authority names a peer whose lease ran out, so    *)
(*    it stands closed and not unnamed.                                    *)
(*  - `ComparesGenerations`: the loop reads the generation it admitted the *)
(*    peer for and the receipt of the current one, so a replicator from an *)
(*    earlier generation is torn down before the new one is receipted.     *)
(*  - `ReceiptOfGeneration`: stale consent is read from a receipt of any   *)
(*    authorization of the generation, so a renewal that is not yet        *)
(*    receipted costs a restarted process nothing.                         *)
(*  - `RemembersBar`: the loop remembers a bar until it lifted it.         *)
(*  - `TeardownIgnoresSessions`: a pass whose read of the sessions failed  *)
(*    still tears down and lifts bars.                                     *)
(***************************************************************************)
EXTENDS Naturals, LeanDecision_PeerAdmission

CONSTANTS
  Holders,                 \* the writers that hold the peer from read to write
  RecheckInLock,           \* the adder reads its facts under the hold
  PushKeepsCarried,        \* the pusher re-adds what the replicator carries
  TeardownReads,           \* the facts that tear a peer that is no member down
  NamesLapsed,             \* a lapsed enrollment still names its peer
  ComparesGenerations,     \* stale consent is read from generation and receipt
  ReceiptOfGeneration,     \* the receipt read for stale consent is the generation's
  RemembersBar,            \* a bar is remembered until it is lifted
  TeardownIgnoresSessions  \* an unobserved session list stops no teardown

Writers == {"adder", "remover", "admission", "pusher"}

ASSUME Holders \subseteq Writers
ASSUME TeardownReads \subseteq {"admitted", "replicating"}

VARIABLES
  enrolled,    \* the authority names a fresh approved enrollment
  lapsed,      \* the enrollment ended by its lease running out
  readable,    \* the authority can be read
  gen,         \* the enrollment generation the authority names
  renewed,     \* the generation was renewed
  receipt,     \* an authorization of that generation has its route receipt
  authReceipt, \* the current authorization has its route receipt
  live,        \* collections the peer's live replicator carries
  connected,   \* the transport holds a session with the peer
  bar,         \* the transport bars the peer
  admittedGen, \* the generation this process admitted the peer for
  barredMem,   \* this process's memory of a bar it has not lifted
  lock,        \* holder of the peer
  adder,       \* "idle" | "checked" | "held" | "read" | "write" | "done"
  adderSnap,   \* the adder's read of the live replicator
  adderGen,    \* the generation the adder's facts were read under
  addResult,   \* "none" | "added" | "refused"
  remover,     \* "idle" | "held" | "done"
  admission,   \* "idle" | "held" | "act" | "barred" | "deregistered" | "receipt"
  action,      \* the action the pass is taking
  round,       \* the pass's action count
  seen,        \* the pass's view: standing, generation, session, replicator, receipt
  pusher,      \* "idle" | "held" | "write" | "cleanup" | "done"
  pusherSnap,  \* the pusher's read of the live replicator
  crashed,     \* the process crashed
  failed,      \* a transport call failed
  restarted,   \* ghost: the run began with an earlier process's replicator
  tornDown,    \* ghost: a teardown ran
  closedTorn,  \* ghost: a teardown ran since the enrollment closed
  staleLive,   \* ghost: carried collections consented under an earlier generation
  unjustified  \* ghost: a receipted member of the admitted generation was torn down

authority == <<enrolled, lapsed, readable, gen, renewed>>
durable == <<authority, receipt, authReceipt, live>>
transport == <<connected, bar>>
memory == <<admittedGen, barredMem>>
adderVars == <<adder, adderSnap, adderGen, addResult>>
admissionVars == <<admission, action, round, seen>>
pusherVars == <<pusher, pusherSnap>>
ghosts == <<crashed, failed, restarted, tornDown, closedTorn, staleLive, unjustified>>
vars == <<durable, transport, memory, lock, adderVars, remover, admissionVars,
          pusherVars, ghosts>>

Collections == {"old", "new", "boot"}
Replicated == {"old", "new"}
MaxGen == 1
NoGen == MaxGen + 1
NoView == [standing |-> "unnamed", gen |-> 0, renewed |-> FALSE,
           session |-> "unobserved", replicating |-> FALSE,
           receipted |-> FALSE, authReceipted |-> FALSE]

TypeOK ==
  /\ enrolled \in BOOLEAN
  /\ lapsed \in BOOLEAN
  /\ readable \in BOOLEAN
  /\ gen \in 0..MaxGen
  /\ renewed \in BOOLEAN
  /\ receipt \in BOOLEAN
  /\ authReceipt \in BOOLEAN
  /\ live \subseteq Collections
  /\ connected \in BOOLEAN
  /\ bar \in BOOLEAN
  /\ admittedGen \in 0..NoGen
  /\ barredMem \in BOOLEAN
  /\ lock \in {"free"} \cup Writers
  /\ adder \in {"idle", "checked", "held", "read", "write", "done"}
  /\ adderSnap \subseteq Collections
  /\ adderGen \in 0..MaxGen
  /\ addResult \in {"none", "added", "refused"}
  /\ remover \in {"idle", "held", "done"}
  /\ admission \in {"idle", "held", "act", "barred", "deregistered", "receipt"}
  /\ action \in {"admit", "dial", "teardown", "unbar", "rest"}
  /\ round \in 0..2
  /\ seen \in [standing : {"member", "closed", "unreadable", "unnamed"},
               gen : 0..MaxGen,
               renewed : BOOLEAN,
               session : {"reached", "absent", "unobserved"},
               replicating : BOOLEAN,
               receipted : BOOLEAN,
               authReceipted : BOOLEAN]
  /\ pusher \in {"idle", "held", "write", "cleanup", "done"}
  /\ pusherSnap \subseteq Collections
  /\ crashed \in BOOLEAN
  /\ failed \in BOOLEAN
  /\ restarted \in BOOLEAN
  /\ tornDown \in BOOLEAN
  /\ closedTorn \in BOOLEAN
  /\ staleLive \subseteq Replicated
  /\ unjustified \in BOOLEAN

\* A run begins at a new enrollment, or in a process restarted over an
\* enrollment that already carries its receipt and an added collection.
Init ==
  /\ enrolled = TRUE
  /\ lapsed = FALSE
  /\ readable = TRUE
  /\ gen = 0
  /\ renewed = FALSE
  /\ restarted \in BOOLEAN
  /\ receipt = restarted
  /\ authReceipt = restarted
  /\ live = IF restarted THEN {"old"} ELSE {}
  /\ connected = FALSE
  /\ bar = FALSE
  /\ admittedGen = NoGen
  /\ barredMem = FALSE
  /\ lock = "free"
  /\ adder = "idle"
  /\ adderSnap = {}
  /\ adderGen = 0
  /\ addResult = "none"
  /\ remover = "idle"
  /\ admission = "idle"
  /\ action = "rest"
  /\ round = 0
  /\ seen = NoView
  /\ pusher = "idle"
  /\ pusherSnap = {}
  /\ crashed = FALSE
  /\ failed = FALSE
  /\ tornDown = FALSE
  /\ closedTorn = FALSE
  /\ staleLive = {}
  /\ unjustified = FALSE

Acquire(actor) ==
  IF actor \in Holders THEN lock = "free" /\ lock' = actor ELSE UNCHANGED lock
Release(actor) == IF actor \in Holders THEN lock' = "free" ELSE UNCHANGED lock

\* `P2pReplication.decide` for `collectionsAdd` under an administrator with
\* the mutation grant.
AddAdmitted == readable /\ enrolled /\ authReceipt

Standing ==
  IF ~readable THEN "unreadable"
  ELSE IF enrolled THEN "member"
  ELSE IF lapsed /\ ~NamesLapsed THEN "unnamed"
  ELSE "closed"

AdmissionAt(admittedFor, generation) ==
  IF admittedFor = NoGen THEN "absent"
  ELSE IF admittedFor = generation THEN "current"
  ELSE "superseded"

AdmissionOf(generation) == AdmissionAt(admittedGen, generation)

\* `PeerAdmission.decide` over the facts the configuration's loop reads.
DecisionAt(view, held, barredNow) ==
  LET member == view.standing = "member"
      admissionRead ==
        IF member
          THEN IF ~ComparesGenerations /\ held = "superseded" THEN "current" ELSE held
          ELSE IF "admitted" \in TeardownReads THEN held ELSE "absent"
      replicatingRead ==
        IF member THEN ComparesGenerations /\ view.replicating
        ELSE "replicating" \in TeardownReads /\ view.replicating
      receiptRead == IF ReceiptOfGeneration THEN view.receipted ELSE view.authReceipted
      decided == decide(view.standing, admissionRead, barredNow, view.session,
                        replicatingRead, receiptRead)
  IN IF view.session = "unobserved" /\ ~TeardownIgnoresSessions THEN "rest" ELSE decided

Decision(view) == DecisionAt(view, AdmissionOf(view.gen), barredMem)

Session == IF connected THEN "reached" ELSE "absent"
View(session) ==
  [standing |-> Standing, gen |-> gen, renewed |-> renewed, session |-> session,
   replicating |-> live # {}, receipted |-> receipt, authReceipted |-> authReceipt]

Receipts(view) ==
  recordsReceipt(view.standing, AdmissionOf(view.gen), view.session,
                 view.authReceipted)

UnjustifiedAt(view, held, decided) ==
  /\ decided = "teardown"
  /\ view.standing = "member"
  /\ view.receipted
  /\ held # "superseded"

Unjustified(view, decided) == UnjustifiedAt(view, AdmissionOf(view.gen), decided)

AdderCheckOutside ==
  /\ ~RecheckInLock
  /\ adder = "idle"
  /\ adder' = IF AddAdmitted THEN "checked" ELSE "done"
  /\ adderGen' = gen
  /\ addResult' = IF AddAdmitted THEN addResult ELSE "refused"
  /\ UNCHANGED <<durable, transport, memory, lock, adderSnap, remover,
                 admissionVars, pusherVars, ghosts>>

AdderAcquire ==
  /\ adder = IF RecheckInLock THEN "idle" ELSE "checked"
  /\ Acquire("adder")
  /\ adder' = "held"
  /\ UNCHANGED <<durable, transport, memory, adderSnap, adderGen, addResult,
                 remover, admissionVars, pusherVars, ghosts>>

AdderDecide ==
  /\ adder = "held"
  /\ IF RecheckInLock => AddAdmitted
       THEN adder' = "read" /\ UNCHANGED <<lock, addResult>>
       ELSE adder' = "done" /\ addResult' = "refused" /\ Release("adder")
  /\ adderGen' = IF RecheckInLock THEN gen ELSE adderGen
  /\ UNCHANGED <<durable, transport, memory, adderSnap, remover, admissionVars,
                 pusherVars, ghosts>>

AdderRead ==
  /\ adder = "read"
  /\ adderSnap' = live
  /\ adder' = "write"
  /\ UNCHANGED <<durable, transport, memory, lock, adderGen, addResult, remover,
                 admissionVars, pusherVars, ghosts>>

AdderWrite ==
  /\ adder = "write"
  /\ live' = adderSnap \cup {"new"}
  /\ staleLive' = IF adderGen = gen
                    THEN (staleLive \cap adderSnap) \ {"new"}
                    ELSE (staleLive \cap adderSnap) \cup {"new"}
  /\ addResult' = "added"
  /\ adder' = "done"
  /\ Release("adder")
  /\ UNCHANGED <<authority, receipt, authReceipt, transport, memory, adderSnap, adderGen,
                 remover, admissionVars, pusherVars, crashed, failed, restarted,
                 tornDown, closedTorn, unjustified>>

RemoverAcquire ==
  /\ remover = "idle"
  /\ Acquire("remover")
  /\ remover' = "held"
  /\ UNCHANGED <<durable, transport, memory, adderVars, admissionVars,
                 pusherVars, ghosts>>

RemoverDelete ==
  /\ remover = "held"
  /\ live' = live \ {"old"}
  /\ staleLive' = staleLive \ {"old"}
  /\ remover' = "done"
  /\ Release("remover")
  /\ UNCHANGED <<authority, receipt, authReceipt, transport, memory, adderVars,
                 admissionVars, pusherVars, crashed, failed, restarted,
                 tornDown, closedTorn, unjustified>>

AdmissionAcquire ==
  /\ admission = "idle"
  /\ Decision(View(Session)) # "rest" \/ Receipts(View(Session))
  /\ Acquire("admission")
  /\ admission' = "held"
  /\ UNCHANGED <<durable, transport, memory, adderVars, remover, action, round,
                 seen, pusherVars, ghosts>>

\* The pass reads the authority, the replicator and, when the transport
\* answers, the sessions.
AdmissionRead ==
  /\ admission = "held"
  /\ \E session \in {Session, "unobserved"} :
       /\ seen' = View(session)
       /\ action' = Decision(View(session))
       /\ unjustified' = (unjustified \/ Unjustified(View(session), Decision(View(session))))
  /\ round' = 1
  /\ admission' = "act"
  /\ UNCHANGED <<durable, transport, memory, lock, adderVars, remover,
                 pusherVars, crashed, failed, restarted, tornDown, closedTorn,
                 staleLive>>

\* `PeerAdmission.pass`: a first action that did something is followed by one
\* more decision over the pass's own view.
Continue ==
  IF round = 1 /\ action # "rest"
    THEN LET held == AdmissionAt(admittedGen', seen'.gen)
             decided == DecisionAt(seen', held, barredMem')
         IN /\ round' = 2
            /\ action' = decided
            /\ unjustified' = (unjustified \/ UnjustifiedAt(seen', held, decided))
            /\ admission' = "act"
    ELSE /\ admission' = "receipt"
         /\ UNCHANGED <<action, round, unjustified>>

AdmissionAdmit ==
  /\ admission = "act"
  /\ action \in {"admit", "dial"}
  /\ admittedGen' = seen.gen
  /\ barredMem' = FALSE
  /\ bar' = FALSE
  /\ connected' = (connected \/ action = "dial")
  /\ seen' = [seen EXCEPT !.session = IF action = "dial" THEN "reached" ELSE @]
  /\ UNCHANGED <<durable, lock, adderVars, remover, pusherVars, crashed, failed,
                 restarted, tornDown, closedTorn, staleLive>>
  /\ Continue

AdmissionUnbar ==
  /\ admission = "act"
  /\ action = "unbar"
  /\ barredMem' = FALSE
  /\ bar' = FALSE
  /\ UNCHANGED <<durable, connected, admittedGen, lock, adderVars, remover,
                 seen, pusherVars, crashed, failed, restarted, tornDown,
                 closedTorn, staleLive>>
  /\ Continue

AdmissionRest ==
  /\ admission = "act"
  /\ action = "rest"
  /\ admission' = "receipt"
  /\ UNCHANGED <<durable, transport, memory, lock, adderVars, remover, action,
                 round, seen, pusherVars, ghosts>>

\* The bar is remembered before it is set.
AdmissionBar ==
  /\ admission = "act"
  /\ action = "teardown"
  /\ barredMem' = RemembersBar
  /\ bar' = TRUE
  /\ connected' = FALSE
  /\ admission' = "barred"
  /\ UNCHANGED <<durable, admittedGen, lock, adderVars, remover, action, round,
                 seen, pusherVars, ghosts>>

AdmissionDeregister ==
  /\ admission = "barred"
  /\ live' = {}
  /\ staleLive' = {}
  /\ admittedGen' = NoGen
  /\ tornDown' = TRUE
  /\ closedTorn' = (closedTorn \/ ~enrolled)
  /\ admission' = "deregistered"
  /\ UNCHANGED <<authority, receipt, authReceipt, transport, barredMem, lock, adderVars,
                 remover, action, round, seen, pusherVars, crashed, failed,
                 restarted, unjustified>>

AdmissionLiftBar ==
  /\ admission = "deregistered"
  /\ bar' = FALSE
  /\ barredMem' = FALSE
  /\ seen' = [seen EXCEPT !.session = "absent", !.replicating = FALSE]
  /\ UNCHANGED <<durable, connected, admittedGen, lock, adderVars, remover,
                 pusherVars, crashed, failed, restarted, tornDown, closedTorn,
                 staleLive>>
  /\ Continue

\* The deregistration or the lifting of the bar fails, and the pass ends.
TransportFails ==
  /\ ~failed
  /\ admission \in {"barred", "deregistered"}
  /\ failed' = TRUE
  /\ admission' = "idle"
  /\ action' = "rest"
  /\ round' = 0
  /\ seen' = NoView
  /\ Release("admission")
  /\ UNCHANGED <<durable, transport, memory, adderVars, remover, pusherVars,
                 crashed, restarted, tornDown, closedTorn, staleLive,
                 unjustified>>

\* The receipt is written for the authorization the pass read.
AdmissionReceipt ==
  /\ admission = "receipt"
  /\ LET written == Receipts(seen) /\ seen.gen = gen /\ seen.renewed = renewed
     IN /\ receipt' = (receipt \/ written)
        /\ authReceipt' = (authReceipt \/ written)
  /\ admission' = "idle"
  /\ action' = "rest"
  /\ round' = 0
  /\ seen' = NoView
  /\ Release("admission")
  /\ UNCHANGED <<authority, live, transport, memory, adderVars, remover,
                 pusherVars, ghosts>>

PusherAcquire ==
  /\ pusher = "idle"
  /\ Acquire("pusher")
  /\ pusher' = "held"
  /\ UNCHANGED <<durable, transport, memory, adderVars, remover, admissionVars,
                 pusherSnap, ghosts>>

\* A replicator that already carries the document's collection delivers it as
\* it stands.
PusherRead ==
  /\ pusher = "held"
  /\ IF "boot" \in live
       THEN pusher' = "done" /\ Release("pusher") /\ UNCHANGED pusherSnap
       ELSE pusher' = "write" /\ pusherSnap' = live /\ UNCHANGED lock
  /\ UNCHANGED <<durable, transport, memory, adderVars, remover, admissionVars,
                 ghosts>>

PusherInstall ==
  /\ pusher = "write"
  /\ live' = IF PushKeepsCarried THEN pusherSnap \cup {"boot"} ELSE {"boot"}
  /\ staleLive' = staleLive \cap live'
  /\ pusher' = "cleanup"
  /\ UNCHANGED <<authority, receipt, authReceipt, transport, memory, lock, adderVars,
                 remover, admissionVars, pusherSnap, crashed, failed, restarted,
                 tornDown, closedTorn, unjustified>>

PusherCleanup ==
  /\ pusher = "cleanup"
  /\ live' = live \ {"boot"}
  /\ pusher' = "done"
  /\ Release("pusher")
  /\ UNCHANGED <<authority, receipt, authReceipt, transport, memory, adderVars, remover,
                 admissionVars, pusherSnap, ghosts>>

OperatorRevoke ==
  /\ enrolled
  /\ enrolled' = FALSE
  /\ UNCHANGED <<lapsed, readable, gen, renewed, receipt, authReceipt, live,
                 transport, memory, lock, adderVars, remover, admissionVars,
                 pusherVars, ghosts>>

\* The authorization lease runs out with no revocation.
LeaseExpires ==
  /\ enrolled
  /\ enrolled' = FALSE
  /\ lapsed' = TRUE
  /\ UNCHANGED <<readable, gen, renewed, receipt, authReceipt, live, transport,
                 memory, lock, adderVars, remover, admissionVars, pusherVars,
                 ghosts>>

\* The peer enrolls again: a new request, whose route is not yet receipted.
Reenroll ==
  /\ ~enrolled
  /\ gen < MaxGen
  /\ enrolled' = TRUE
  /\ lapsed' = FALSE
  /\ gen' = gen + 1
  /\ receipt' = FALSE
  /\ authReceipt' = FALSE
  /\ staleLive' = live \cap Replicated
  /\ closedTorn' = FALSE
  /\ UNCHANGED <<readable, renewed, live, transport, memory, lock, adderVars, remover,
                 admissionVars, pusherVars, crashed, failed, restarted, tornDown,
                 unjustified>>

\* The member renews while its lease runs: a new authorization of the same
\* generation, whose route is not yet receipted.
Renew ==
  /\ enrolled
  /\ ~renewed
  /\ renewed' = TRUE
  /\ authReceipt' = FALSE
  /\ UNCHANGED <<enrolled, lapsed, readable, gen, receipt, live, transport,
                 memory, lock, adderVars, remover, admissionVars, pusherVars,
                 ghosts>>

AuthorityFlips ==
  /\ readable' = ~readable
  /\ UNCHANGED <<enrolled, lapsed, gen, renewed, receipt, authReceipt, live,
                 transport, memory, lock, adderVars, remover, admissionVars,
                 pusherVars, ghosts>>

\* The peer dials in, which a bar refuses, or its session ends.
ConnectionChanges ==
  /\ connected \/ ~bar
  /\ connected' = ~connected
  /\ UNCHANGED <<durable, bar, memory, lock, adderVars, remover, admissionVars,
                 pusherVars, ghosts>>

\* Work in progress is lost and may be asked for again.
Crash ==
  /\ ~crashed
  /\ crashed' = TRUE
  /\ connected' = FALSE
  /\ bar' = FALSE
  /\ admittedGen' = NoGen
  /\ barredMem' = FALSE
  /\ lock' = "free"
  /\ adder' = IF adder = "done" THEN "done" ELSE "idle"
  /\ adderSnap' = {}
  /\ remover' = IF remover = "done" THEN "done" ELSE "idle"
  /\ admission' = "idle"
  /\ action' = "rest"
  /\ round' = 0
  /\ seen' = NoView
  /\ pusher' = IF pusher = "done" THEN "done" ELSE "idle"
  /\ pusherSnap' = {}
  /\ UNCHANGED <<durable, adderGen, addResult, failed, restarted, tornDown,
                 closedTorn, staleLive, unjustified>>

AdderStep ==
  AdderCheckOutside \/ AdderAcquire \/ AdderDecide \/ AdderRead \/ AdderWrite
RemoverStep == RemoverAcquire \/ RemoverDelete
AdmissionStep ==
  \/ AdmissionAcquire
  \/ AdmissionRead
  \/ AdmissionAdmit
  \/ AdmissionUnbar
  \/ AdmissionRest
  \/ AdmissionBar
  \/ AdmissionDeregister
  \/ AdmissionLiftBar
  \/ AdmissionReceipt
PusherStep == PusherAcquire \/ PusherRead \/ PusherInstall \/ PusherCleanup

Next ==
  \/ AdderStep
  \/ RemoverStep
  \/ AdmissionStep
  \/ TransportFails
  \/ PusherStep
  \/ OperatorRevoke
  \/ LeaseExpires
  \/ Reenroll
  \/ Renew
  \/ AuthorityFlips
  \/ ConnectionChanges
  \/ Crash

Spec ==
  /\ Init
  /\ [][Next]_vars
  /\ WF_vars(AdderStep)
  /\ WF_vars(RemoverStep)
  /\ WF_vars(AdmissionStep)
  /\ WF_vars(PusherStep)

\* Once a closed peer was torn down, no application collection replicates
\* toward it until it enrolls again.
ClosedPeerCarriesNothing == closedTorn => live \cap Replicated = {}

\* A completed add stays carried until the peer is torn down.
AddSurvives == (addResult = "added" /\ ~tornDown) => "new" \in live

\* A removed collection is not replicated again.
RemovedStaysRemoved == remover = "done" => "old" \notin live

\* A collection nobody removed stays carried until the peer is torn down.
CarriedSurvives == (restarted /\ remover = "idle" /\ ~tornDown) => "old" \in live

\* A member whose generation is receipted is torn down only when this process
\* admitted it for another generation: a renewal costs no consent.
ReceiptedMemberIsKept == ~unjustified

\* A generation is first receipted only once nothing consented under an earlier one
\* is carried.
ConsentEndsWithItsGeneration == receipt => staleLive = {}

\* A peer whose enrollment ended is neither admitted nor replicated toward
\* until it enrolls again.
ClosedPeerIsTornDown ==
  ~enrolled ~> (enrolled \/ (admittedGen = NoGen /\ live \cap Replicated = {}))

\* A bar is lifted.
BarIsLifted == bar ~> ~bar

====
