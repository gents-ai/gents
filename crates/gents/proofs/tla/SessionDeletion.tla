---- MODULE SessionDeletion ----
\* lean: none
\* crates: gents-session, gents-host
\* models: SessionRetention.retentionDecision
(***************************************************************************
A session is deleted by listing it, closing its guard document (the mark),
checking again, then removing every child row and request row, and the
session last. Several deleters may run at once. Each closing replaces the
one before, and only the deleter whose closing still stands may remove the
session or open it again. A deleter that finds its closing replaced leaves
the session to the other one: a run goes through its list once and does not
start over.
Requests arrive, claim, write children and finish concurrently, and the
deleter may crash and restart. MayGo stands for the Lean retention decision.
A request reads the guard document by id, so a mark that commits first aborts
it (TransactionFence.pointRead). The mark reads the requests by a filter, so a
request that commits first does not abort the mark: only the check after the
mark sees it, and opens the guard document again. The switches are the bugs the
properties must reject.
***************************************************************************)

EXTENDS Naturals

CONSTANTS Requests, Deleters, MaxCrashes, RemoveWithoutConfirm,
          ResumeWithoutConfirm, ClientIgnoresMark, SessionBeforeChildren,
          NoRestart, ReopenAnyClosing, ConfirmAnyClosing

VARIABLES session, request, child, deleter, closer, crashes, lost, lateAccept

vars == <<session, request, child, deleter, closer, crashes, lost, lateAccept>>

MayGo == \A r \in Requests : request[r] \notin {"pending", "running"}

Init ==
  /\ session = "open"
  /\ request = [r \in Requests |-> "none"]
  /\ child = [r \in Requests |-> 0]
  /\ deleter = [d \in Deleters |-> "idle"]
  /\ closer = "none"
  /\ crashes = 0
  /\ lost = FALSE
  /\ lateAccept = FALSE

Goto(d, state) == deleter' = [deleter EXCEPT ![d] = state]

List(d) ==
  /\ deleter[d] = "idle"
  /\ session \in {"open", "marked"}
  /\ MayGo
  /\ Goto(d, "marking")
  /\ UNCHANGED <<session, request, child, closer, crashes, lost, lateAccept>>

ReadForMark(d) ==
  /\ deleter[d] = "marking"
  /\ Goto(d, IF session # "gone" /\ MayGo THEN "committing" ELSE "idle")
  /\ UNCHANGED <<session, request, child, closer, crashes, lost, lateAccept>>

Mark(d) ==
  /\ deleter[d] = "committing"
  /\ session' = IF session = "open" THEN "marked" ELSE session
  /\ closer' = IF session = "gone" THEN closer ELSE d
  /\ Goto(d, CASE session = "gone" -> "idle"
               [] RemoveWithoutConfirm -> "removing"
               [] OTHER -> "confirming")
  /\ UNCHANGED <<request, child, crashes, lost, lateAccept>>

Confirm(d) ==
  /\ deleter[d] = "confirming"
  /\ Goto(d, CASE session # "marked" -> "idle"
               [] closer # d /\ ~ConfirmAnyClosing -> "yielded"
               [] MayGo -> "removing"
               [] OTHER -> "reopening")
  /\ UNCHANGED <<session, request, child, closer, crashes, lost, lateAccept>>

Reopen(d) ==
  /\ deleter[d] = "reopening"
  /\ session' = IF session = "marked" /\ (closer = d \/ ReopenAnyClosing)
                THEN "open"
                ELSE session
  /\ Goto(d, "idle")
  /\ UNCHANGED <<request, child, closer, crashes, lost, lateAccept>>

RemoveChild(d, r) ==
  /\ deleter[d] = "removing"
  /\ child[r] > 0
  /\ child' = [child EXCEPT ![r] = 0]
  /\ UNCHANGED <<session, request, deleter, closer, crashes, lost, lateAccept>>

RemoveRequest(d, r) ==
  /\ deleter[d] = "removing"
  /\ child[r] = 0
  /\ request[r] \in {"pending", "running", "done"}
  /\ request' = [request EXCEPT ![r] = "removed"]
  /\ lost' = (lost \/ request[r] \in {"pending", "running"})
  /\ UNCHANGED <<session, child, deleter, closer, crashes, lateAccept>>

RemoveSession(d) ==
  /\ deleter[d] = "removing"
  /\ ( SessionBeforeChildren
     \/ ( (\A r \in Requests : child[r] = 0)
        /\ (\A r \in Requests : request[r] \in {"none", "removed"}) ) )
  /\ session' = "gone"
  /\ Goto(d, "idle")
  /\ UNCHANGED <<request, child, closer, crashes, lost, lateAccept>>

Crash(d) ==
  /\ deleter[d] \notin {"idle", "stopped", "yielded"}
  /\ crashes < MaxCrashes
  /\ Goto(d, "stopped")
  /\ crashes' = crashes + 1
  /\ UNCHANGED <<session, request, child, closer, lost, lateAccept>>

Restart(d) ==
  /\ deleter[d] = "stopped"
  /\ ~NoRestart
  /\ Goto(d, CASE session # "marked" -> "idle"
               [] ResumeWithoutConfirm -> "removing"
               [] OTHER -> "confirming")
  /\ UNCHANGED <<session, request, child, closer, crashes, lost, lateAccept>>

Accept(r) ==
  /\ request[r] = "none"
  /\ (session = "open" \/ (session = "marked" /\ ClientIgnoresMark))
  /\ request' = [request EXCEPT ![r] = "pending"]
  /\ lateAccept' = (lateAccept \/ session = "marked")
  /\ UNCHANGED <<session, child, deleter, closer, crashes, lost>>

Claim(r) ==
  /\ request[r] = "pending"
  /\ session = "open"
  /\ request' = [request EXCEPT ![r] = "running"]
  /\ UNCHANGED <<session, child, deleter, closer, crashes, lost, lateAccept>>

Expire(r) ==
  /\ request[r] = "pending"
  /\ request' = [request EXCEPT ![r] = "done"]
  /\ UNCHANGED <<session, child, deleter, closer, crashes, lost, lateAccept>>

Write(r) ==
  /\ request[r] = "running"
  /\ child[r] = 0
  /\ child' = [child EXCEPT ![r] = 1]
  /\ UNCHANGED <<session, request, deleter, closer, crashes, lost, lateAccept>>

Finish(r) ==
  /\ request[r] = "running"
  /\ request' = [request EXCEPT ![r] = "done"]
  /\ UNCHANGED <<session, child, deleter, closer, crashes, lost, lateAccept>>

DeleterStep(d) ==
  \/ List(d)
  \/ ReadForMark(d)
  \/ Mark(d)
  \/ Confirm(d)
  \/ Reopen(d)
  \/ \E r \in Requests : RemoveChild(d, r)
  \/ \E r \in Requests : RemoveRequest(d, r)
  \/ RemoveSession(d)
  \/ Crash(d)

RequestStep ==
  \/ \E r \in Requests : Accept(r)
  \/ \E r \in Requests : Claim(r)
  \/ \E r \in Requests : Expire(r)
  \/ \E r \in Requests : Write(r)
  \/ \E r \in Requests : Finish(r)

Next == (\E d \in Deleters : DeleterStep(d) \/ Restart(d)) \/ RequestStep

Fairness ==
  /\ \A d \in Deleters : WF_vars(DeleterStep(d))
  /\ \A d \in Deleters : WF_vars(Restart(d))
  /\ WF_vars(\E r \in Requests : Claim(r))
  /\ WF_vars(\E r \in Requests : Finish(r))

Spec == Init /\ [][Next]_vars /\ Fairness

TypeOK ==
  /\ session \in {"open", "marked", "gone"}
  /\ request \in [Requests -> {"none", "pending", "running", "done", "removed"}]
  /\ child \in [Requests -> 0..1]
  /\ deleter \in [Deleters -> {"idle", "marking", "committing", "confirming",
                               "reopening", "removing", "stopped", "yielded"}]
  /\ closer \in Deleters \cup {"none"}
  /\ crashes \in 0..MaxCrashes
  /\ lost \in BOOLEAN
  /\ lateAccept \in BOOLEAN

NoLostWork == ~lost

NoWriteAfterMark == ~lateAccept

NoOrphans ==
  session = "gone" =>
    /\ \A r \in Requests : child[r] = 0
    /\ \A r \in Requests : request[r] \notin {"pending", "running", "done"}

Finishes == (session = "marked") ~> (session # "marked")

Answered == \A r \in Requests : (request[r] = "pending") ~> (request[r] # "pending")

====
