---- MODULE BroadcastTopicBound ----
\* lean: none
\* crates: gents-p2p
EXTENDS Naturals, FiniteSets

\* One runtime commits documents of one collection and announces each over
\* topic pubsub; one peer is subscribed to the collection topic and is a
\* replicator target. The publishing endpoint keeps a table of the topics it
\* tracks, holding at most `Cap`; a publish on a topic the table lacks takes
\* an entry, and is refused when the table is full. Every broadcast publishes
\* on the collection topic, which the subscription holds, and on the
\* document's own topic. Gossip is never re-announced, and a hub may drop a
\* message. The replicator pushes each committed document to its target.
\*
\* Safeguards, each removed by one constant:
\*   Release  a document topic held only for a publish leaves the table once
\*            its hold ends, and a publish at a full table takes the place
\*            of a held document topic; without it every document keeps its entry;
\*   CatchUp  the replicator delivers every committed document whatever
\*            gossip did; without it a dropped announcement is never sent.

CONSTANTS Docs, Cap, Release, CatchUp

VARIABLES committed, announced, held, refused, received
vars == <<committed, announced, held, refused, received>>

Collection == "collection"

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
  /\ \/ /\ d \in held \/ Cardinality(held) < Cap
        /\ held' = held \cup {d}
        /\ refused' = refused
     \/ /\ d \notin held /\ Cardinality(held) >= Cap
        /\ Release
        /\ \E e \in held \ {Collection} : held' = (held \ {e}) \cup {d}
        /\ refused' = refused
     \/ /\ d \notin held /\ Cardinality(held) >= Cap
        /\ ~Release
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

EveryDocumentReceived == <>[](received = committed)

====
