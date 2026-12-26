---- MODULE RecoveredBulletin ----
\* lean: none
\* crates: gents-shared-home
EXTENDS Naturals

\* The account recovery fixture reopens the successor, then the former
\* holder. The latter observes two streams. The replicated state can
\* advance before the term actor announces the successor's endpoint.
\* An announcement establishes the identity observed by this test. It
\* cannot promise delivery of a later challenge or prevent disconnection.
CONSTANT RequireAnnouncement
VARIABLES replica, announced, queried
vars == <<replica, announced, queried>>

Init == /\ replica = "starting" /\ announced = FALSE /\ queried = FALSE

ObservePolicy ==
    /\ replica = "starting"
    /\ replica' = "policy"
    /\ UNCHANGED <<announced, queried>>

ObserveSuccessor ==
    /\ ~announced
    /\ announced' = TRUE
    /\ UNCHANGED <<replica, queried>>

ObservePublication ==
    /\ replica = "policy"
    /\ ~RequireAnnouncement \/ announced
    /\ replica' = "published"
    /\ UNCHANGED <<announced, queried>>

QueryHolder ==
    /\ replica = "published" /\ ~queried
    /\ queried' = TRUE
    /\ UNCHANGED <<replica, announced>>

Next == ObservePolicy \/ ObserveSuccessor \/ ObservePublication \/ QueryHolder
Spec == Init /\ [][Next]_vars /\ WF_vars(Next)
KnownHolder == queried => announced
EventuallyQueries == <>queried
====
