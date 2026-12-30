---- MODULE EvalTrialBudget ----
\* lean: none
\* crates: gents-eval
\* models: Eval.outageStep
(***************************************************************************)
(* Concurrent interleavings of `TrialBudget` (two-tier priority permit     *)
(* queue, RAII `TrialPermit`, and `BudgetAcquireFuture` drop-dispatch)     *)
(* with `ProviderGate` outage re-checking in `execute_trial`:              *)
(*                                                                         *)
(* 1. Permit conservation (`PermitConservation`): cancelling a queued      *)
(*    waiter before send (`CancelBeforeSend`) or after a permit is placed  *)
(*    into its oneshot (`CancelAfterSend`) never leaks permits when        *)
(*    `ReturnPermitOnDropAfterSend = TRUE`.                                *)
(* 2. Head-of-line waiter progress (`AllLiveActorsFinish`): dropping a     *)
(*    cancelled multi-permit head waiter (`W2Need = 2`) immediately        *)
(*    dispatches permits to a smaller waiter behind it (`w3`, `need = 1`)  *)
(*    when `DispatchOnWaiterDrop = TRUE`, even while `w1` holds the other  *)
(*    permit.                                                              *)
(* 3. Outage re-check (`NoExecutionAfterOutage`): a waiter that passed     *)
(*    `provider.admit` before `w1` suspected an outage and queued on       *)
(*    `trial_budget` drops its newly-acquired permit and stops instead of  *)
(*    entering execution when `RecheckOutageEnabled = TRUE`.               *)
(***************************************************************************)
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS
  DispatchOnWaiterDrop,        \* TRUE: `BudgetAcquireFuture::drop` calls `dispatch()`
  ReturnPermitOnDropAfterSend, \* TRUE: dropped `TrialPermit` returns permits
  RecheckOutageEnabled,        \* TRUE: `execute_trial` re-checks `provider.is_suspected()`
  AllowOutage,                 \* TRUE: `w1` may suspect an outage before releasing permit
  AllowCancel,                 \* TRUE: `w2` may be cancelled before or after send
  W2Need,                      \* 1 | 2 permits required by `w2`
  W1WaitsForW3                 \* TRUE: `w1` holds its permit until `w3` finishes

ASSUME /\ DispatchOnWaiterDrop \in BOOLEAN
       /\ ReturnPermitOnDropAfterSend \in BOOLEAN
       /\ RecheckOutageEnabled \in BOOLEAN
       /\ AllowOutage \in BOOLEAN
       /\ AllowCancel \in BOOLEAN
       /\ W2Need \in {1, 2}
       /\ W1WaitsForW3 \in BOOLEAN

Actors == {"w1", "w2", "w3"}
BudgetLimit == 2

Need(a) == IF a = "w2" THEN W2Need ELSE 1

VARIABLES
  available,
  normalQueue,
  highQueue,
  state,             \* "idle" | "admitted" | "queued" | "sent" | "holding" | "running" | "done" | "cancelled" | "stopped"
  suspect,
  ranAfterOutage

vars == <<available, normalQueue, highQueue, state, suspect, ranAfterOutage>>

TypeOK ==
  /\ available \in 0..BudgetLimit
  /\ normalQueue \in Seq(Actors)
  /\ highQueue \in Seq(Actors)
  /\ state \in [Actors -> {"idle", "admitted", "queued", "sent", "holding", "running", "done", "cancelled", "stopped"}]
  /\ suspect \in BOOLEAN
  /\ ranAfterOutage \in BOOLEAN

RECURSIVE SumNeed(_)
SumNeed(S) ==
  IF S = {} THEN 0
  ELSE LET x == CHOOSE a \in S : TRUE
       IN Need(x) + SumNeed(S \ {x})

ActivePermitHolders == {a \in Actors : state[a] \in {"sent", "holding", "running"}}

PermitConservation ==
  available + SumNeed(ActivePermitHolders) = BudgetLimit

NoExecutionAfterOutage == ~ranAfterOutage

RECURSIVE FilterLive(_, _)
FilterLive(q, st) ==
  IF q = <<>> THEN <<>>
  ELSE IF st[Head(q)] = "queued"
       THEN <<Head(q)>> \o FilterLive(Tail(q), st)
       ELSE FilterLive(Tail(q), st)

DispatchOnce(avail, hq, nq, st) ==
  LET hq1 == FilterLive(hq, st)
      nq1 == FilterLive(nq, st)
  IN IF hq1 # <<>> /\ avail >= Need(Head(hq1))
     THEN [avail |-> avail - Need(Head(hq1)),
           hq |-> Tail(hq1),
           nq |-> nq1,
           st |-> [st EXCEPT ![Head(hq1)] = "sent"]]
     ELSE IF hq1 = <<>> /\ nq1 # <<>> /\ avail >= Need(Head(nq1))
     THEN [avail |-> avail - Need(Head(nq1)),
           hq |-> hq1,
           nq |-> Tail(nq1),
           st |-> [st EXCEPT ![Head(nq1)] = "sent"]]
     ELSE [avail |-> avail, hq |-> hq1, nq |-> nq1, st |-> st]

Dispatch(avail, hq, nq, st) ==
  LET r1 == DispatchOnce(avail, hq, nq, st)
  IN DispatchOnce(r1.avail, r1.hq, r1.nq, r1.st)

Init ==
  /\ available = BudgetLimit - 1
  /\ normalQueue = <<>>
  /\ highQueue = <<>>
  /\ state = [a \in Actors |-> IF a = "w1" THEN "running" ELSE "idle"]
  /\ suspect = FALSE
  /\ ranAfterOutage = FALSE

Admit(a) ==
  /\ a \in {"w2", "w3"}
  /\ state[a] = "idle"
  /\ IF suspect
     THEN state' = [state EXCEPT ![a] = "stopped"]
     ELSE state' = [state EXCEPT ![a] = "admitted"]
  /\ UNCHANGED <<available, normalQueue, highQueue, suspect, ranAfterOutage>>

AcquireOrEnqueue(a) ==
  /\ a \in {"w2", "w3"}
  /\ state[a] = "admitted"
  /\ IF a = "w3" /\ W2Need = 2 THEN state["w2"] # "idle" ELSE TRUE
  /\ LET hq0 == FilterLive(highQueue, state)
         nq0 == FilterLive(normalQueue, state)
     IN IF hq0 = <<>> /\ nq0 = <<>> /\ available >= Need(a)
        THEN /\ available' = available - Need(a)
             /\ highQueue' = hq0
             /\ normalQueue' = nq0
             /\ state' = [state EXCEPT ![a] = "holding"]
        ELSE /\ available' = available
             /\ highQueue' = hq0
             /\ normalQueue' = Append(nq0, a)
             /\ state' = [state EXCEPT ![a] = "queued"]
  /\ UNCHANGED <<suspect, ranAfterOutage>>

ReceivePermit(a) ==
  /\ state[a] = "sent"
  /\ state' = [state EXCEPT ![a] = "holding"]
  /\ UNCHANGED <<available, normalQueue, highQueue, suspect, ranAfterOutage>>

CancelBeforeSend ==
  /\ AllowCancel
  /\ state["w2"] = "queued"
  /\ LET st1 == [state EXCEPT !["w2"] = "cancelled"]
     IN IF DispatchOnWaiterDrop
        THEN LET res == Dispatch(available, highQueue, normalQueue, st1)
             IN /\ available' = res.avail
                /\ highQueue' = res.hq
                /\ normalQueue' = res.nq
                /\ state' = res.st
        ELSE /\ available' = available
             /\ highQueue' = highQueue
             /\ normalQueue' = normalQueue
             /\ state' = st1
  /\ UNCHANGED <<suspect, ranAfterOutage>>

CancelAfterSend ==
  /\ AllowCancel
  /\ state["w2"] = "sent"
  /\ LET st1 == [state EXCEPT !["w2"] = "cancelled"]
     IN IF ReturnPermitOnDropAfterSend
        THEN LET res == Dispatch(available + Need("w2"), highQueue, normalQueue, st1)
             IN /\ available' = res.avail
                /\ highQueue' = res.hq
                /\ normalQueue' = res.nq
                /\ state' = res.st
        ELSE /\ available' = available
             /\ highQueue' = highQueue
             /\ normalQueue' = normalQueue
             /\ state' = st1
  /\ UNCHANGED <<suspect, ranAfterOutage>>

EnterExecution(a) ==
  /\ state[a] = "holding"
  /\ IF suspect /\ RecheckOutageEnabled
     THEN LET st1 == [state EXCEPT ![a] = "stopped"]
              res == Dispatch(available + Need(a), highQueue, normalQueue, st1)
          IN /\ available' = res.avail
             /\ highQueue' = res.hq
             /\ normalQueue' = res.nq
             /\ state' = res.st
             /\ ranAfterOutage' = ranAfterOutage
     ELSE /\ state' = [state EXCEPT ![a] = "running"]
          /\ ranAfterOutage' = (ranAfterOutage \/ suspect)
          /\ UNCHANGED <<available, normalQueue, highQueue>>
  /\ UNCHANGED <<suspect>>

FinishRunning(a) ==
  /\ state[a] = "running"
  /\ IF a = "w1" /\ W1WaitsForW3 THEN state["w3"] \in {"done", "stopped"} ELSE TRUE
  /\ LET st1 == [state EXCEPT ![a] = "done"]
         res == Dispatch(available + Need(a), highQueue, normalQueue, st1)
     IN /\ available' = res.avail
        /\ highQueue' = res.hq
        /\ normalQueue' = res.nq
        /\ state' = res.st
  /\ UNCHANGED <<suspect, ranAfterOutage>>

FinishWithOutage ==
  /\ AllowOutage
  /\ state["w1"] = "running"
  /\ ~suspect
  /\ IF W1WaitsForW3 THEN state["w3"] \in {"done", "stopped"} ELSE TRUE
  /\ suspect' = TRUE
  /\ LET st1 == [state EXCEPT !["w1"] = "done"]
         res == Dispatch(available + Need("w1"), highQueue, normalQueue, st1)
     IN /\ available' = res.avail
        /\ highQueue' = res.hq
        /\ normalQueue' = res.nq
        /\ state' = res.st
  /\ UNCHANGED <<ranAfterOutage>>

Next ==
  \/ \E a \in {"w2", "w3"} : Admit(a)
  \/ \E a \in {"w2", "w3"} : AcquireOrEnqueue(a)
  \/ \E a \in Actors : ReceivePermit(a)
  \/ CancelBeforeSend
  \/ CancelAfterSend
  \/ \E a \in Actors : EnterExecution(a)
  \/ \E a \in Actors : FinishRunning(a)
  \/ FinishWithOutage

Spec ==
  /\ Init /\ [][Next]_vars
  /\ \A a \in {"w2", "w3"} : WF_vars(Admit(a))
  /\ \A a \in {"w2", "w3"} : WF_vars(AcquireOrEnqueue(a))
  /\ \A a \in Actors : WF_vars(ReceivePermit(a))
  /\ \A a \in Actors : WF_vars(EnterExecution(a))
  /\ \A a \in Actors : WF_vars(FinishRunning(a))

AllLiveActorsFinish ==
  <>(\A a \in Actors : state[a] \in {"done", "cancelled", "stopped"})

====
