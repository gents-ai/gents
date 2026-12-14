---- MODULE BroadcastTopicsCatchUp ----
\* lean: BroadcastTopics.decideBroadcastTarget, BroadcastTopics.decideCatchUp, BroadcastTopics.decideFailureLog
\* crates: gents-p2p
EXTENDS Naturals, FiniteSets, LeanDecision_BroadcastTopics

\* Interleaving of local document writes, bounded-topic gossip broadcast,
\* transient broadcast drops, catch-up sync delivery, and rate-limited failure
\* logging (gents#4710).
\*
\* The writer commits Docs (more distinct documents than TopicLimit) mapped onto
\* at most TopicLimit collections. Pinc's topic table never evicts entries, so
\* allocating a topic per document exhausts TopicLimit and refuses later topics
\* with TopicsFull. Transient backpressure or transport failures can also drop a
\* broadcast even when topics fit. Catch-up sync (durable replicator push /
\* dropped-broadcast catch-up) delivers any document whose broadcast failed, and
\* failure logging emits at most one summary per window.
\*
\* Safeguards, each removed by one constant:
\*   UseCollectionOnly  publish only collection topics (Lean decideBroadcastTarget);
\*                      without it, per-document topics overflow TopicLimit.
\*   UseCatchUp         schedule catch-up on broadcast failure (Lean decideCatchUp);
\*                      without it, a failed broadcast leaves a document silently
\*                      unreplicated.
\*   UseRateLimit       gate failure logs with Lean decideFailureLog; without it,
\*                      repeated failures emit more than one log per window.

CONSTANTS Docs, TopicLimit, UseCollectionOnly, UseCatchUp, UseRateLimit

ColOf(d) == IF d \in {"d1", "d2"} THEN "c1" ELSE "c2"

Policy == IF UseCollectionOnly THEN "collection_only" ELSE "collection_and_document"

VARIABLES committed, topics, pendingBroadcast, catchUpQueue, peerDocs,
          topicOverflow, windowOpen, logsInWindow

vars == <<committed, topics, pendingBroadcast, catchUpQueue, peerDocs,
          topicOverflow, windowOpen, logsInWindow>>

TypeOK ==
  /\ committed \subseteq Docs
  /\ pendingBroadcast \subseteq committed
  /\ catchUpQueue \subseteq committed
  /\ peerDocs \subseteq committed
  /\ topicOverflow \in BOOLEAN
  /\ windowOpen \in BOOLEAN
  /\ logsInWindow \in 0..Cardinality(Docs)

Init ==
  /\ committed = {}
  /\ topics = {}
  /\ pendingBroadcast = {}
  /\ catchUpQueue = {}
  /\ peerDocs = {}
  /\ topicOverflow = FALSE
  /\ windowOpen = TRUE
  /\ logsInWindow = 0

RecordFailureLog ==
  LET action == decideFailureLog(TRUE, windowOpen)
  IN IF ~UseRateLimit THEN
       /\ logsInWindow' = logsInWindow + 1
       /\ windowOpen' = FALSE
     ELSE IF action = "emit_summary" THEN
       /\ logsInWindow' = logsInWindow + 1
       /\ windowOpen' = FALSE
     ELSE
       /\ UNCHANGED <<logsInWindow, windowOpen>>

Commit(d) ==
  /\ d \in Docs \ committed
  /\ committed' = committed \cup {d}
  /\ pendingBroadcast' = pendingBroadcast \cup {d}
  /\ UNCHANGED <<topics, catchUpQueue, peerDocs, topicOverflow, windowOpen, logsInWindow>>

RequiredTopics(d) ==
  LET target == decideBroadcastTarget(Policy, TRUE, TRUE)
  IN IF target = "collection_only" THEN {<<"col", ColOf(d)>>}
     ELSE IF target = "collection_and_document" THEN {<<"col", ColOf(d)>>, <<"doc", d>>}
     ELSE {}

BroadcastAttempt(d) ==
  /\ d \in pendingBroadcast
  /\ pendingBroadcast' = pendingBroadcast \ {d}
  /\ LET req == RequiredTopics(d)
         after == topics \cup req
     IN IF Cardinality(after) <= TopicLimit THEN
          /\ topics' = after
          /\ peerDocs' = peerDocs \cup {d}
          /\ UNCHANGED <<committed, catchUpQueue, topicOverflow, windowOpen, logsInWindow>>
        ELSE
          /\ topicOverflow' = TRUE
          /\ LET cu == decideCatchUp("topics_full", TRUE)
             IN catchUpQueue' = IF UseCatchUp /\ cu = "schedule_catch_up"
                                THEN catchUpQueue \cup {d}
                                ELSE catchUpQueue
          /\ RecordFailureLog
          /\ UNCHANGED <<committed, topics, peerDocs>>

BroadcastTransientDrop(d) ==
  /\ d \in pendingBroadcast
  /\ pendingBroadcast' = pendingBroadcast \ {d}
  /\ LET cu == decideCatchUp("dropped_backpressure", TRUE)
     IN catchUpQueue' = IF UseCatchUp /\ cu = "schedule_catch_up"
                        THEN catchUpQueue \cup {d}
                        ELSE catchUpQueue
  /\ RecordFailureLog
  /\ UNCHANGED <<committed, topics, peerDocs, topicOverflow>>

CatchUpDeliver(d) ==
  /\ d \in catchUpQueue
  /\ catchUpQueue' = catchUpQueue \ {d}
  /\ peerDocs' = peerDocs \cup {d}
  /\ UNCHANGED <<committed, topics, pendingBroadcast, topicOverflow, windowOpen, logsInWindow>>

WindowAdvance ==
  /\ ~windowOpen
  /\ windowOpen' = TRUE
  /\ logsInWindow' = 0
  /\ UNCHANGED <<committed, topics, pendingBroadcast, catchUpQueue, peerDocs, topicOverflow>>

Idle ==
  /\ committed = Docs
  /\ pendingBroadcast = {}
  /\ catchUpQueue = {}
  /\ windowOpen
  /\ UNCHANGED vars

CommitStep == \E d \in Docs : Commit(d)
BroadcastAttemptStep == \E d \in Docs : BroadcastAttempt(d)
BroadcastTransientDropStep == \E d \in Docs : BroadcastTransientDrop(d)
CatchUpDeliverStep == \E d \in Docs : CatchUpDeliver(d)

Next ==
  \/ CommitStep
  \/ BroadcastAttemptStep
  \/ BroadcastTransientDropStep
  \/ CatchUpDeliverStep
  \/ WindowAdvance
  \/ Idle

Fairness ==
  /\ WF_vars(CommitStep)
  /\ WF_vars(BroadcastAttemptStep)
  /\ WF_vars(CatchUpDeliverStep)

Spec == Init /\ [][Next]_vars /\ Fairness

INV_TopicsBounded ==
  /\ Cardinality(topics) <= TopicLimit
  /\ ~topicOverflow

INV_NoDocTopics ==
  UseCollectionOnly => (\A t \in topics : t[1] = "col")

INV_NoSilentDrop ==
  \A d \in committed : d \in pendingBroadcast \/ d \in catchUpQueue \/ d \in peerDocs

INV_AtMostOneLogPerWindow ==
  logsInWindow <= 1

LIVE_EveryDocReplicated ==
  <>(\A d \in Docs : d \in peerDocs)
====
