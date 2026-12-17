---- MODULE BroadcastTopicBound ----
\* lean: none
\* crates: gents-p2p
EXTENDS Naturals, FiniteSets

\* One runtime commits documents of one collection and announces each over
\* topic pubsub; one peer is subscribed to the collection topic and is a
\* replicator target. The publishing endpoint keeps a table of the topics it
\* tracks, holding at most `Cap`; a publish on a topic the table lacks takes
\* an entry, and when the cap is enforced a full table either replaces a held
\* document topic or refuses the publish. Every broadcast publishes on the
\* collection topic, which the subscription holds, and on the document's own
\* topic. Gossip is never re-announced, and a hub may drop a message. The
\* replicator pushes each committed document to its target.
\*
\* Safeguards, each removed by one constant:
\*   EnforceCap  a publish at a full table does not grow `held` past `Cap`;
\*               without it, `held` grows past `Cap` and violates `TopicsBounded`;
\*   Evict       a publish at a full table replaces a held document topic
\*               instead of refusing; without it, a burst of publishes before
\*               hold-end release drains the table violates `NoPublishRefused`;
\*   Release     a document topic held only for a publish leaves the table once
\*               its hold ends; without it, idle document topics remain held
\*               and violate `IdleTopicsReleased`;
\*   CatchUp     the replicator delivers every committed document whatever
\*               gossip did; without it, a dropped announcement violates
\*               `EveryDocumentReceived`.

CONSTANTS Docs, Cap, EnforceCap, Evict, Release, CatchUp

ASSUME Cap \in Nat /\ Cap >= 2

VARIABLES committed, announced, held, refused, received
vars == <<committed, announced, held, refused, received>>

Collection == "collection"

TypeOK ==
  /\ committed \subseteq Docs
  /\ announced \subseteq committed
  /\ held \subseteq Docs \cup {Collection}
  /\ Collection \in held
  /\ refused \subseteq announced
  /\ received \subseteq committed

Init ==
  /\ committed = {}
  /\ announced = {}
  /\ held = {Collection}
  /\ refused = {}
  /\ received = {}

Commit(d) ==
  /\ d \notin committed
  /\ committed' = committed \cup {d}
  /\ UNCHANGED <<announced, held, refused, received>>

Publish(d) ==
  /\ d \in committed \ announced
  /\ announced' = announced \cup {d}
  /\ \/ /\ d \in held \/ Cardinality(held) < Cap \/ ~EnforceCap
        /\ held' = held \cup {d}
        /\ refused' = refused
     \/ /\ d \notin held /\ Cardinality(held) >= Cap /\ EnforceCap
        /\ Evict
        /\ \E e \in held \ {Collection} : held' = (held \ {e}) \cup {d}
        /\ refused' = refused
     \/ /\ d \notin held /\ Cardinality(held) >= Cap /\ EnforceCap
        /\ ~Evict
        /\ held' = held
        /\ refused' = refused \cup {d}
  /\ \/ received' = received \cup {d}
     \/ received' = received
  /\ UNCHANGED committed

ReleaseHold(d) ==
  /\ Release
  /\ d \in held \cap announced
  /\ held' = held \ {d}
  /\ UNCHANGED <<committed, announced, refused, received>>

Replicate(d) ==
  /\ CatchUp
  /\ d \in committed \ received
  /\ received' = received \cup {d}
  /\ UNCHANGED <<committed, announced, held, refused>>

Next ==
  \/ \E d \in Docs : Commit(d)
  \/ \E d \in Docs : Publish(d)
  \/ \E d \in Docs : ReleaseHold(d)
  \/ \E d \in Docs : Replicate(d)

Spec ==
  /\ Init
  /\ [][Next]_vars
  /\ \A d \in Docs : WF_vars(Publish(d))
  /\ \A d \in Docs : WF_vars(ReleaseHold(d))
  /\ \A d \in Docs : WF_vars(Replicate(d))

TopicsBounded == Cardinality(held) <= Cap

NoPublishRefused == refused = {}

IdleTopicsReleased == <>[](held = {Collection})

EveryDocumentReceived == <>[](received = committed)

====
