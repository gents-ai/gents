---- MODULE PeerPublicationGate ----
\* lean: P2pBroadcastGating.activity, P2pBroadcastGating.writesPeerRecord
\* crates: gents-p2p
EXTENDS LeanDecision_P2pBroadcastGating

\* Interleaving between a periodic peer-publication loop (`peer_publication.rs`),
\* PINC's `PeerConnected` / disconnect events (External premise: defradb.rs@9c9d52a
\* `pinc/src/endpoint.rs:571-607` inserts the peer before emitting `PeerConnected`),
\* the pairing reconciler (`WriteDesired` -> `AddReplicator` -> `WriteApplied`),
\* and cancellation.
\*
\* Liveness (`EventuallyPublishes`) models event-driven recovery without relying
\* on the 30s fallback interval tick; in production the interval tick still bounds
\* worst-case recovery if a subscription closes.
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
\*   DrainFirst      the loop clears pending wakes before reading live audience
\*                   state; clearing wakes after reading can discard a wake that
\*                   arrived during an empty observation and leave the loop idle.

CONSTANTS SubscribeFirst, WakeOnApplied, DrainFirst

VARIABLES
  subscribed,
  initDone,
  wake,
  phase,
  connected,
  desired,
  replicator,
  applied,
  cancelled,
  obsConnected,
  obsReplicator,
  lastPublishHadAudience,
  publishedForCurrent

vars == <<subscribed, initDone, wake, phase, connected, desired, replicator, applied,
          cancelled, obsConnected, obsReplicator, lastPublishHadAudience, publishedForCurrent>>

TypeOK ==
  /\ subscribed \in BOOLEAN
  /\ initDone \in BOOLEAN
  /\ wake \in BOOLEAN
  /\ phase \in {"idle", "reading", "decided"}
  /\ connected \in BOOLEAN
  /\ desired \in BOOLEAN
  /\ replicator \in BOOLEAN
  /\ applied \in BOOLEAN
  /\ cancelled \in BOOLEAN
  /\ obsConnected \in BOOLEAN
  /\ obsReplicator \in BOOLEAN
  /\ lastPublishHadAudience \in BOOLEAN
  /\ publishedForCurrent \in BOOLEAN

Init ==
  /\ subscribed = FALSE
  /\ initDone = FALSE
  /\ wake = TRUE
  /\ phase = "idle"
  /\ connected = FALSE
  /\ desired = FALSE
  /\ replicator = FALSE
  /\ applied = FALSE
  /\ cancelled = FALSE
  /\ obsConnected = FALSE
  /\ obsReplicator = FALSE
  /\ lastPublishHadAudience = TRUE
  /\ publishedForCurrent = FALSE

Subscribe ==
  /\ ~subscribed
  /\ ~cancelled
  /\ (SubscribeFirst \/ initDone)
  /\ subscribed' = TRUE
  /\ UNCHANGED <<initDone, wake, phase, connected, desired, replicator, applied,
                 cancelled, obsConnected, obsReplicator, lastPublishHadAudience, publishedForCurrent>>

BeginEvaluate ==
  /\ ~cancelled
  /\ phase = "idle"
  /\ wake
  /\ (~SubscribeFirst \/ subscribed)
  /\ phase' = "reading"
  /\ wake' = IF DrainFirst THEN FALSE ELSE wake
  /\ UNCHANGED <<subscribed, initDone, connected, desired, replicator, applied,
                 cancelled, obsConnected, obsReplicator, lastPublishHadAudience, publishedForCurrent>>

ReadAudience ==
  /\ ~cancelled
  /\ phase = "reading"
  /\ obsConnected' = connected
  /\ obsReplicator' = replicator
  /\ phase' = "decided"
  /\ UNCHANGED <<subscribed, initDone, wake, connected, desired, replicator, applied,
                 cancelled, lastPublishHadAudience, publishedForCurrent>>

FinishEvaluate ==
  /\ ~cancelled
  /\ phase = "decided"
  /\ LET decision == activity("enabled", "beats", TRUE, obsConnected, FALSE, obsReplicator, FALSE)
         writes == writesPeerRecord(decision)
     IN /\ phase' = "idle"
        /\ initDone' = TRUE
        /\ wake' = IF DrainFirst THEN wake ELSE FALSE
        /\ lastPublishHadAudience' = IF writes THEN (obsConnected \/ obsReplicator) ELSE lastPublishHadAudience
        /\ publishedForCurrent' = IF writes THEN TRUE ELSE publishedForCurrent
        /\ UNCHANGED <<subscribed, connected, desired, replicator, applied, cancelled,
                       obsConnected, obsReplicator>>

PeerConnect ==
  /\ ~connected
  /\ connected' = TRUE
  /\ wake' = (wake \/ subscribed)
  /\ publishedForCurrent' = FALSE
  /\ UNCHANGED <<subscribed, initDone, phase, desired, replicator, applied,
                 cancelled, obsConnected, obsReplicator, lastPublishHadAudience>>

PeerDisconnect ==
  /\ connected
  /\ connected' = FALSE
  /\ wake' = (wake \/ subscribed)
  /\ publishedForCurrent' = FALSE
  /\ UNCHANGED <<subscribed, initDone, phase, desired, replicator, applied,
                 cancelled, obsConnected, obsReplicator, lastPublishHadAudience>>

WriteDesired ==
  /\ ~desired
  /\ desired' = TRUE
  /\ wake' = (wake \/ (~WakeOnApplied /\ subscribed))
  /\ UNCHANGED <<subscribed, initDone, phase, connected, replicator, applied,
                 cancelled, obsConnected, obsReplicator, lastPublishHadAudience, publishedForCurrent>>

AddReplicator ==
  /\ desired
  /\ ~replicator
  /\ replicator' = TRUE
  /\ publishedForCurrent' = FALSE
  /\ UNCHANGED <<subscribed, initDone, wake, phase, connected, desired, applied,
                 cancelled, obsConnected, obsReplicator, lastPublishHadAudience>>

WriteApplied ==
  /\ replicator
  /\ ~applied
  /\ applied' = TRUE
  /\ wake' = (wake \/ (WakeOnApplied /\ subscribed))
  /\ UNCHANGED <<subscribed, initDone, phase, connected, desired, replicator,
                 cancelled, obsConnected, obsReplicator, lastPublishHadAudience, publishedForCurrent>>

RemoveReplicator ==
  /\ applied
  /\ replicator
  /\ replicator' = FALSE
  /\ applied' = FALSE
  /\ desired' = FALSE
  /\ wake' = (wake \/ (WakeOnApplied /\ subscribed))
  /\ publishedForCurrent' = FALSE
  /\ UNCHANGED <<subscribed, initDone, phase, connected,
                 cancelled, obsConnected, obsReplicator, lastPublishHadAudience>>

Cancel ==
  /\ ~cancelled
  /\ cancelled' = TRUE
  /\ UNCHANGED <<subscribed, initDone, wake, phase, connected, desired, replicator, applied,
                 obsConnected, obsReplicator, lastPublishHadAudience, publishedForCurrent>>

Next ==
  \/ Subscribe
  \/ BeginEvaluate
  \/ ReadAudience
  \/ FinishEvaluate
  \/ PeerConnect
  \/ PeerDisconnect
  \/ WriteDesired
  \/ AddReplicator
  \/ WriteApplied
  \/ RemoveReplicator
  \/ Cancel

Spec ==
  /\ Init
  /\ [][Next]_vars
  /\ WF_vars(Subscribe)
  /\ WF_vars(BeginEvaluate)
  /\ WF_vars(ReadAudience)
  /\ WF_vars(FinishEvaluate)
  /\ WF_vars(AddReplicator)
  /\ WF_vars(WriteApplied)

NoPeerlessPublish == lastPublishHadAudience

EventuallyPublishes ==
  []((connected \/ replicator) => <>(publishedForCurrent \/ cancelled \/ (~connected /\ ~replicator)))
====
