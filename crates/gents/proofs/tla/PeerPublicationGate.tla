---- MODULE PeerPublicationGate ----
\* lean: P2pBroadcastGating.activity
\* crates: gents-p2p
EXTENDS LeanDecision_P2pBroadcastGating

\* Interleaving between a periodic peer-publication loop (`peer_publication.rs`),
\* PINC's `PeerConnected` event delivery, and the pairing reconciler
\* (`WriteDesired` -> `AddReplicator` -> `WriteApplied`).
\*
\* Safeguards, each removed by one constant:
\*   SubscribeFirst  the loop subscribes to connection and pairing-applied events
\*                   before its initial audience observation; without it, an
\*                   inbound connection arriving between observation and
\*                   subscription loses its wake and leaves the loop idle.
\*   WakeOnApplied   the loop wakes on `PeerPairingApplied` (written after
\*                   `add_replicator`) rather than `PeerPairingDesired` (written
\*                   before `add_replicator`); waking on desired observes no
\*                   replicator yet and leaves the loop idle once the replicator
\*                   is installed.

CONSTANTS SubscribeFirst, WakeOnApplied

VARIABLES
  subscribed,
  initDone,
  wake,
  connected,
  desired,
  replicator,
  applied,
  published

vars == <<subscribed, initDone, wake, connected, desired, replicator, applied, published>>

TypeOK ==
  /\ subscribed \in BOOLEAN
  /\ initDone \in BOOLEAN
  /\ wake \in BOOLEAN
  /\ connected \in BOOLEAN
  /\ desired \in BOOLEAN
  /\ replicator \in BOOLEAN
  /\ applied \in BOOLEAN
  /\ published \in BOOLEAN

Init ==
  /\ subscribed = FALSE
  /\ initDone = FALSE
  /\ wake = TRUE
  /\ connected = FALSE
  /\ desired = FALSE
  /\ replicator = FALSE
  /\ applied = FALSE
  /\ published = FALSE

Subscribe ==
  /\ ~subscribed
  /\ (SubscribeFirst \/ initDone)
  /\ subscribed' = TRUE
  /\ UNCHANGED <<initDone, wake, connected, desired, replicator, applied, published>>

Evaluate ==
  /\ wake
  /\ (~SubscribeFirst \/ subscribed)
  /\ LET decision == activity("enabled", "beats", TRUE, connected, FALSE, replicator, FALSE)
     IN /\ published' = (published \/ decision = "active")
        /\ initDone' = TRUE
        /\ wake' = FALSE
        /\ UNCHANGED <<subscribed, connected, desired, replicator, applied>>

PeerConnect ==
  /\ ~connected
  /\ connected' = TRUE
  /\ wake' = (wake \/ subscribed)
  /\ UNCHANGED <<subscribed, initDone, desired, replicator, applied, published>>

WriteDesired ==
  /\ ~desired
  /\ desired' = TRUE
  /\ wake' = (wake \/ (~WakeOnApplied /\ subscribed))
  /\ UNCHANGED <<subscribed, initDone, connected, replicator, applied, published>>

AddReplicator ==
  /\ desired
  /\ ~replicator
  /\ replicator' = TRUE
  /\ UNCHANGED <<subscribed, initDone, wake, connected, desired, applied, published>>

WriteApplied ==
  /\ replicator
  /\ ~applied
  /\ applied' = TRUE
  /\ wake' = (wake \/ (WakeOnApplied /\ subscribed))
  /\ UNCHANGED <<subscribed, initDone, connected, desired, replicator, published>>

Next ==
  \/ Subscribe
  \/ Evaluate
  \/ PeerConnect
  \/ WriteDesired
  \/ AddReplicator
  \/ WriteApplied

Spec ==
  /\ Init
  /\ [][Next]_vars
  /\ WF_vars(Subscribe)
  /\ WF_vars(Evaluate)
  /\ WF_vars(AddReplicator)
  /\ WF_vars(WriteApplied)

NoPeerlessPublish == published => (connected \/ replicator)

EventuallyPublishes == (connected \/ replicator) ~> published
====
