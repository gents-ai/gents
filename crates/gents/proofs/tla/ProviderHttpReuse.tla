---- MODULE ProviderHttpReuse ----
\* lean: none
\* crates: gents-inference
(***************************************************************************)
(* Two successive ProviderHttpClient calls to a keep-alive backend. The    *)
(* first response has no body. Hyper-util 0.1.20's legacy client drops the *)
(* pooled sender inline if ready, or spawns a task to wait for readiness.  *)
(* Returning the response does not join that task. The second checkout    *)
(* takes an idle sender immediately or races its return against a connect. *)
(* A connect already started continues in the background if checkout wins. *)
(*                                                                          *)
(* The test counts accepts and completions after the second response. The  *)
(* original fixture allows a fresh connection to win the race, or to be    *)
(* accepted in the background before the count. Holding the second lookup  *)
(* leaves the checkout waiting for the first sender, even if the caller    *)
(* issues the next request before the idle task runs.                      *)
(***************************************************************************)

EXTENDS Naturals

CONSTANT HoldLookup
VARIABLES caller, sender, dial, accepts

vars == <<caller, sender, dial, accepts>>

Init ==
  /\ caller = "first"
  /\ sender = "busy"
  /\ dial = "none"
  /\ accepts = 1

FirstResponse ==
  /\ caller = "first"
  /\ caller' = "returned"
  /\ sender' \in {"idle", "returning"}
  /\ UNCHANGED <<dial, accepts>>

ReturnSender ==
  /\ sender = "returning"
  /\ sender' = "idle"
  /\ UNCHANGED <<caller, dial, accepts>>

SecondCall ==
  /\ caller = "returned"
  /\ caller' = "checkout"
  /\ dial' = IF sender = "idle" THEN "none" ELSE "lookup"
  /\ UNCHANGED <<sender, accepts>>

Reuse ==
  /\ caller = "checkout"
  /\ sender = "idle"
  /\ caller' = "reused"
  /\ sender' = "busy"
  /\ UNCHANGED <<dial, accepts>>

Connect ==
  /\ dial = "lookup"
  /\ ~HoldLookup
  /\ dial' = "connected"
  /\ accepts' = accepts + 1
  /\ UNCHANGED <<caller, sender>>

UseNew ==
  /\ caller = "checkout"
  /\ dial = "connected"
  /\ caller' = "fresh"
  /\ UNCHANGED <<sender, dial, accepts>>

Observe ==
  /\ caller \in {"reused", "fresh"}
  /\ caller' = IF accepts = 1 THEN "passed" ELSE "failed"
  /\ UNCHANGED <<sender, dial, accepts>>

Next == FirstResponse \/ ReturnSender \/ SecondCall \/ Reuse \/ Connect \/ UseNew \/ Observe
Spec == Init /\ [][Next]_vars /\ WF_vars(Next)
OneAccept == caller /= "failed"
Completed == <>(caller \in {"passed", "failed"})

====
