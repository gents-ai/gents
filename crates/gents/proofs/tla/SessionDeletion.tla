---- MODULE SessionDeletion ----
\* lean: none
\* crates: none
\* models: SessionRetention.retentionDecision
(***************************************************************************
One session is deleted by listing it, marking it, removing every child row and
request row, then the session. Requests arrive, claim, write children and
finish concurrently, and the deleter may crash once and restart. MayGo stands
for the Lean retention decision; the switches are the bugs it must reject.
***************************************************************************)

EXTENDS Naturals

CONSTANTS Requests, MaxCrashes, MarkWithoutRecheck, ClientIgnoresMark,
          SessionBeforeChildren, NoRestart

VARIABLES session, request, child, listed, deleter, crashes, lost, lateAccept

vars == <<session, request, child, listed, deleter, crashes, lost, lateAccept>>

MayGo == \A r \in Requests : request[r] \notin {"pending", "running"}

Init ==
  /\ session = "open"
  /\ request = [r \in Requests |-> "none"]
  /\ child = [r \in Requests |-> 0]
  /\ listed = FALSE
  /\ deleter = "idle"
  /\ crashes = 0
  /\ lost = FALSE
  /\ lateAccept = FALSE

List ==
  /\ deleter = "idle"
  /\ session = "open"
  /\ MayGo
  /\ listed' = TRUE
  /\ deleter' = "marking"
  /\ UNCHANGED <<session, request, child, crashes, lost, lateAccept>>

Mark ==
  /\ deleter = "marking"
  /\ session = "open"
  /\ IF MayGo \/ MarkWithoutRecheck
     THEN /\ session' = "marked"
          /\ deleter' = "removing"
          /\ UNCHANGED listed
     ELSE /\ deleter' = "idle"
          /\ listed' = FALSE
          /\ UNCHANGED session
  /\ UNCHANGED <<request, child, crashes, lost, lateAccept>>

RemoveChild(r) ==
  /\ deleter = "removing"
  /\ child[r] > 0
  /\ child' = [child EXCEPT ![r] = 0]
  /\ UNCHANGED <<session, request, listed, deleter, crashes, lost, lateAccept>>

RemoveRequest(r) ==
  /\ deleter = "removing"
  /\ child[r] = 0
  /\ request[r] \in {"pending", "running", "done"}
  /\ request' = [request EXCEPT ![r] = "removed"]
  /\ lost' = (lost \/ request[r] \in {"pending", "running"})
  /\ UNCHANGED <<session, child, listed, deleter, crashes, lateAccept>>

RemoveSession ==
  /\ deleter = "removing"
  /\ ( SessionBeforeChildren
     \/ ( (\A r \in Requests : child[r] = 0)
        /\ (\A r \in Requests : request[r] \in {"none", "removed"}) ) )
  /\ session' = "gone"
  /\ deleter' = "idle"
  /\ UNCHANGED <<request, child, listed, crashes, lost, lateAccept>>

Crash ==
  /\ deleter \in {"marking", "removing"}
  /\ crashes < MaxCrashes
  /\ deleter' = "stopped"
  /\ crashes' = crashes + 1
  /\ UNCHANGED <<session, request, child, listed, lost, lateAccept>>

Restart ==
  /\ deleter = "stopped"
  /\ ~NoRestart
  /\ deleter' = IF session = "marked" THEN "removing" ELSE "idle"
  /\ UNCHANGED <<session, request, child, listed, crashes, lost, lateAccept>>

Accept(r) ==
  /\ request[r] = "none"
  /\ (session = "open" \/ (session = "marked" /\ ClientIgnoresMark))
  /\ request' = [request EXCEPT ![r] = "pending"]
  /\ lateAccept' = (lateAccept \/ session = "marked")
  /\ UNCHANGED <<session, child, listed, deleter, crashes, lost>>

Claim(r) ==
  /\ request[r] = "pending"
  /\ request' = [request EXCEPT ![r] = "running"]
  /\ UNCHANGED <<session, child, listed, deleter, crashes, lost, lateAccept>>

Write(r) ==
  /\ request[r] = "running"
  /\ child[r] = 0
  /\ child' = [child EXCEPT ![r] = 1]
  /\ UNCHANGED <<session, request, listed, deleter, crashes, lost, lateAccept>>

Finish(r) ==
  /\ request[r] = "running"
  /\ request' = [request EXCEPT ![r] = "done"]
  /\ UNCHANGED <<session, child, listed, deleter, crashes, lost, lateAccept>>

DeleterStep ==
  \/ List
  \/ Mark
  \/ \E r \in Requests : RemoveChild(r)
  \/ \E r \in Requests : RemoveRequest(r)
  \/ RemoveSession
  \/ Crash

RequestStep ==
  \/ \E r \in Requests : Accept(r)
  \/ \E r \in Requests : Claim(r)
  \/ \E r \in Requests : Write(r)
  \/ \E r \in Requests : Finish(r)

Next == DeleterStep \/ RequestStep

Fairness ==
  /\ WF_vars(DeleterStep)
  /\ WF_vars(Restart)
  /\ WF_vars(\E r \in Requests : Claim(r))
  /\ WF_vars(\E r \in Requests : Finish(r))

Spec == Init /\ [][Next]_vars /\ Fairness

TypeOK ==
  /\ session \in {"open", "marked", "gone"}
  /\ request \in [Requests -> {"none", "pending", "running", "done", "removed"}]
  /\ child \in [Requests -> 0..1]
  /\ listed \in BOOLEAN
  /\ deleter \in {"idle", "marking", "removing", "stopped"}
  /\ crashes \in 0..MaxCrashes
  /\ lost \in BOOLEAN
  /\ lateAccept \in BOOLEAN

NoLostWork == ~lost

NoWriteAfterMark == ~lateAccept

NoOrphans ==
  session = "gone" =>
    /\ \A r \in Requests : child[r] = 0
    /\ \A r \in Requests : request[r] \notin {"pending", "running", "done"}

Finishes == (session = "marked") ~> (session = "gone")

====
