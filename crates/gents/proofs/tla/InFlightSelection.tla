---- MODULE InFlightSelection ----
\* lean: RuntimeReconcile.InFlightSelection.answer
\* crates: gents, gents-inference, gents-loop
\* models: Identity.Configuration.updateInferenceSelection
EXTENDS Naturals, LeanDecision_RuntimeReconcile_InFlightSelection

\* A running request's provider-input assembly and the configuration change
\* that races it. The change is a switch of the agent to another profile, the
\* agent's removal, or a revocation of the agent's own reads; its commit
\* revokes the admitted selection's grant, and the control watcher later
\* activates the generation resolved from it. The assembly observes the
\* admitted selection's visibility and the active generation and answers with
\* Lean `answer`. Its wait counts generations it observes: by the premise
\* `ControlDebounce.due` the committed change activates before the bound,
\* so an older generation is waited out until that activation.
\*
\* Safeguards, each removed by one constant:
\*   WaitNewer     a generation no newer than the admitted one is waited out,
\*                 not answered as unavailable;
\*   CheckCurrent  a newer generation is followed only when its selection is
\*                 visible to the agent;
\*   Bounded       the assembly stops waiting after `Bound` observations.

CONSTANTS WaitNewer, CheckCurrent, Bounded, Bound

VARIABLES kind, committed, admittedVisible, currentVisible, active, outcome,
          authorized, waited
vars == <<kind, committed, admittedVisible, currentVisible, active, outcome,
          authorized, waited>>

Init ==
  /\ kind \in {"switch", "remove", "revoke"}
  /\ committed = FALSE
  /\ admittedVisible = TRUE
  /\ currentVisible = FALSE
  /\ active = "older"
  /\ outcome = "none"
  /\ authorized = FALSE
  /\ waited = 0

Commit ==
  /\ ~committed
  /\ committed' = TRUE
  /\ admittedVisible' = FALSE
  /\ currentVisible' = (kind = "switch")
  /\ UNCHANGED <<kind, active, outcome, authorized, waited>>

Activate ==
  /\ committed /\ active = "older"
  /\ active' = IF kind = "remove" THEN "unavailable" ELSE "runs"
  /\ UNCHANGED <<kind, committed, admittedVisible, currentVisible, outcome,
                 authorized, waited>>

Expired == (Bounded /\ waited >= Bound) \/ (~WaitNewer /\ active = "older")

Answer ==
  answer(admittedVisible, active, (~CheckCurrent) \/ currentVisible, Expired)

Assemble ==
  /\ outcome = "none"
  /\ CASE Answer = "proceed" ->
            /\ outcome' = "proceed"
            /\ authorized' = (admittedVisible \/ (active = "runs" /\ currentVisible))
            /\ UNCHANGED waited
       [] Answer = "unavailable" ->
            /\ outcome' = "fail"
            /\ UNCHANGED <<authorized, waited>>
       [] Answer = "wait" ->
            /\ Bounded /\ waited < Bound
            /\ active # "older"
            /\ waited' = waited + 1
            /\ UNCHANGED <<outcome, authorized>>
  /\ UNCHANGED <<kind, committed, admittedVisible, currentVisible, active>>

Next == Commit \/ Activate \/ Assemble

Spec == Init /\ [][Next]_vars /\ WF_vars(Commit) /\ WF_vars(Activate) /\ WF_vars(Assemble)

\* A switch of the agent's profile never fails its running request.
SwitchNeverFails == kind = "switch" => outcome # "fail"

\* An assembly proceeds only under a selection the agent can read.
ProceedsAuthorized == outcome = "proceed" => authorized

\* The assembly always answers.
Answered == <>(outcome # "none")
====
