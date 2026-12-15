---- MODULE ConfirmedRequestWait ----
\* lean: Identity.HeldAudience.remintQuery, SessionOperations.waitDisposition, ClientTurnState.isTerminal
\* crates: gents-protocol, gents-store, gents-session, gents-cli
EXTENDS ClientSubmissionContention, LeanDecision_Identity_HeldAudience, LeanDecision_SessionOperations,
        LeanDecision_ClientTurnState

\* The successful signed send of ClientSubmissionContention. The runtime
\* may claim, make non-terminal progress (WaitProgressMarker updates or the
\* caller progress hook), and finish from commit onward, even before the
\* receipt arrives. The observer can renew only a query, renews its idle
\* budget whenever it observes progress, and can only report the turn's own
\* outcome from a terminal read. A stopped observer retains the receipt.
\* Premise: EventualIdleness — a non-terminal request that keeps making
\* observable progress renews the idle budget indefinitely, so settlement
\* requires progress to eventually stop.
CONSTANTS Renew, RetryTimeout, KeepReceipt, BoundRenewal
VARIABLES turn, prog, phase, expired, renewals, budget, seenProg, answer, last
observer == <<phase, expired, renewals, budget, seenProg, answer, last>>
waitVars == <<vars, turn, prog, observer>>

WaitInit ==
  /\ Init
  /\ turn = "waiting_for_claim" /\ prog = 1
  /\ phase = "poll" /\ expired = FALSE /\ renewals = 0 /\ budget = TRUE /\ seenProg = 0
  /\ answer = "none" /\ last = "unknown"

Submit ==
  /\ Compose \/ SubmitCommit \/ Receive
  /\ UNCHANGED <<turn, prog, observer>>

Run ==
  /\ cur \in rows
  /\ \/ turn = "waiting_for_claim" /\ turn' = "running" /\ prog' = 1 - seenProg
     \/ ~isTerminal(turn) /\ prog = seenProg /\ prog' = 1 - seenProg /\ UNCHANGED turn
     \/ turn = "running" /\ turn' \in {"failed", "completed"} /\ prog' = 1 - seenProg
  /\ UNCHANGED <<vars, observer>>

Poll ==
  /\ msg = "confirmed" /\ phase = "poll"
  /\ phase' = "sent" /\ expired' = FALSE /\ renewals' = 0
  /\ \/ UNCHANGED <<budget, seenProg>>
     \/ seenProg # prog /\ budget' = TRUE /\ seenProg' = prog
  /\ UNCHANGED <<vars, turn, prog, answer, last>>

\* HTTP accepted the bearer, but the query is still queued for dispatch.
Expire ==
  /\ phase = "sent" /\ ~expired /\ expired' = TRUE
  /\ UNCHANGED <<vars, turn, prog, phase, renewals, budget, seenProg, answer, last>>

Dispatch ==
  /\ phase = "sent"
  /\ IF expired
       THEN IF Renew /\ (~BoundRenewal \/ renewals = 0)
                     /\ remintQuery("expired_before_dispatch", "identity_token")
            THEN /\ phase' = "sent" /\ renewals' = renewals + 1
            ELSE /\ phase' = "unavailable" /\ UNCHANGED renewals
       ELSE /\ phase' = "reading" /\ UNCHANGED renewals
  /\ expired' = FALSE
  /\ UNCHANGED <<vars, turn, prog, budget, seenProg, answer, last>>

\* The read may time out either before the row arrives or resolving its output.
Read ==
  /\ phase = "reading"
  /\ \/ phase' \in {"query_timeout", "unavailable"} /\ UNCHANGED last
     \/ last' = turn /\ phase' = "output"
  /\ UNCHANGED <<vars, turn, prog, expired, renewals, budget, seenProg, answer>>

Output ==
  /\ phase = "output"
  /\ \/ /\ phase' \in {"query_timeout", "unavailable"}
        /\ UNCHANGED <<budget, seenProg>>
     \/ /\ phase' = IF isTerminal(last) THEN "terminal" ELSE "pending"
        /\ budget' = (budget \/ seenProg # prog)
        /\ seenProg' = prog
  /\ UNCHANGED <<vars, turn, prog, expired, renewals, answer, last>>

IdleLimit ==
  /\ msg = "confirmed" /\ budget /\ answer = "none"
  /\ budget' = FALSE
  /\ UNCHANGED <<vars, turn, prog, phase, expired, renewals, seenProg, answer, last>>

Observe ==
  /\ phase \in {"query_timeout", "unavailable", "terminal", "pending"}
  /\ LET action == IF ~RetryTimeout /\ phase = "query_timeout" THEN "follow"
                   ELSE waitDisposition(phase, budget)
     IN /\ phase' = IF action = "poll" THEN "poll" ELSE "done"
        /\ answer' = CASE action = "finish" -> last
                        [] action = "poll" -> "none"
                        [] OTHER -> IF KeepReceipt THEN "follow" ELSE "failed"
  /\ UNCHANGED <<vars, turn, prog, expired, renewals, budget, seenProg, last>>

Client == Poll \/ Dispatch \/ Read \/ Output \/ Observe
WaitNext == Submit \/ Run \/ Client \/ Expire \/ IdleLimit
WaitSpec == WaitInit /\ [][WaitNext]_waitVars /\ WF_waitVars(Submit) /\ WF_waitVars(Client) /\ WF_waitVars(IdleLimit)

EventualIdleness == (<>[](prog = 0)) \/ (<>[](prog = 1))

OneSubmission == CreatedOnce /\ sends <= 1
BoundedRenewal == renewals <= 1
FirstExpiryRenewed == [][phase = "sent" /\ expired /\ renewals = 0 => phase' = "sent"]_waitVars
TimeoutKeepsWaiting == [][phase = "query_timeout" /\ budget => answer' = "none"]_waitVars
OnlyObservedOutcome == answer \in {"failed", "completed"} => answer = last /\ last = turn
ObserverSettles == EventualIdleness => <>(answer # "none")
UnconditionalSettles == <>(answer # "none")
====
