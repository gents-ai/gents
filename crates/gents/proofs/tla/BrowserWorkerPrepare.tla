---- MODULE BrowserWorkerPrepare ----
\* lean: Pack.BrowserWorker.preparedAction
\* crates: none
\* paths: core-packs/web/worker/browser_worker.py
EXTENDS Naturals, LeanDecision_Pack_BrowserWorker

\* Preparation publishes a handle without acquiring a browser session.
\* Start, cancel, and expiry race to consume it under the worker lock.
CONSTANTS RequireClaim, ClaimOnce, ProtectCancelled, PreserveClaimed
VARIABLES phase, claims, admitted, admittedWithoutClaim, cancelledBeforeStart, expiredAfterClaim

vars == <<phase, claims, admitted, admittedWithoutClaim, cancelledBeforeStart, expiredAfterClaim>>

Init ==
  /\ phase = "prepared"
  /\ claims = 0
  /\ admitted = FALSE
  /\ admittedWithoutClaim = FALSE
  /\ cancelledBeforeStart = FALSE
  /\ expiredAfterClaim = FALSE

Claim ==
  /\ claims < 2
  /\ LET prepared == phase = "prepared"
                     \/ (~ClaimOnce /\ phase = "claimed")
                     \/ (~ProtectCancelled /\ phase = "cancelled")
     IN preparedAction("start", prepared) = "claim"
  /\ phase' = "claimed"
  /\ claims' = claims + 1
  /\ UNCHANGED <<admitted, admittedWithoutClaim, cancelledBeforeStart, expiredAfterClaim>>

Admit ==
  /\ ~admitted /\ (phase = "claimed" \/ ~RequireClaim)
  /\ admitted' = TRUE
  /\ admittedWithoutClaim' = (claims = 0)
  /\ UNCHANGED <<phase, claims, cancelledBeforeStart, expiredAfterClaim>>

Cancel ==
  /\ preparedAction("cancel", phase = "prepared") = "cancel_prepared"
  /\ phase' = "cancelled"
  /\ cancelledBeforeStart' = TRUE
  /\ UNCHANGED <<claims, admitted, admittedWithoutClaim, expiredAfterClaim>>

Expire ==
  /\ preparedAction("expire", phase = "prepared" \/ (~PreserveClaimed /\ phase = "claimed")) = "expire"
  /\ phase' = "expired"
  /\ expiredAfterClaim' = (claims > 0)
  /\ UNCHANGED <<claims, admitted, admittedWithoutClaim, cancelledBeforeStart>>

Next == Claim \/ Admit \/ Cancel \/ Expire
Spec == Init /\ [][Next]_vars

AdmissionRequiresClaim == ~admittedWithoutClaim
SingleClaim == claims <= 1
CancelledHandleCannotStart == cancelledBeforeStart => claims = 0
PreparationCannotExpireClaim == ~expiredAfterClaim
====
