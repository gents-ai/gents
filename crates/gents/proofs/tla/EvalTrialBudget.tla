---- MODULE EvalTrialBudget ----
\* lean: none
\* crates: gents-eval
\* models: Eval.outageStep
(***************************************************************************)
(* Concurrent interleavings of `TrialBudget` (two-tier priority permit     *)
(* queue, RAII `TrialPermit`, and `BudgetAcquireFuture` drop-dispatch)     *)
(* with `ProviderGate` outage re-checking and re-admission in              *)
(* `execute_trial`:                                                        *)
(*                                                                         *)
(* 1. Priority queuing (`PooledPriorityRespected`): pooled actor `p1`      *)
(*    populates `highQueue` when permits are saturated and is served       *)
(*    ahead of `normalQueue` waiters when permits return.                  *)
(* 2. Permit conservation (`PermitConservation`): cancelling a queued      *)
(*    waiter before send (`CancelBeforeSend`) or after a permit is placed  *)
(*    into its oneshot (`CancelAfterSend`) never leaks permits when        *)
(*    `ReturnPermitOnDropAfterSend = TRUE`.                                *)
(* 3. Head-of-line waiter progress (`LiveActorsFinishAfterW2Cancel`):      *)
(*    dropping a cancelled multi-permit head waiter (`W2Need = 2`)         *)
(*    immediately dispatches permits to a smaller waiter behind it (`w3`,  *)
(*    `need = 1`) when `DispatchOnWaiterDrop = TRUE`, even while `w1`      *)
(*    waits for `w3`.                                                      *)
(* 4. Outage re-check, recovery, and stop (`NoExecutionAfterOutage`):      *)
(*    a waiter that passed `provider.admit` before `w1` suspected an       *)
(*    outage drops its newly-acquired permit and re-enters admission       *)
(*    (`state = "idle"`), either recovering to finish when the provider    *)
(*    probe succeeds (`ProviderRecover`) or stopping cleanly when outage   *)
(*    is confirmed (`ProviderConfirmDown`).                                *)
(***************************************************************************)
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS
  DispatchOnWaiterDrop,        \* TRUE: `BudgetAcquireFuture::drop` calls `dispatch()`
  ReturnPermitOnDropAfterSend, \* TRUE: dropped `TrialPermit` returns permits
  RecheckOutageEnabled,        \* TRUE: `execute_trial` re-checks `provider.is_suspected()`
  ReadmitOnSuspect,            \* TRUE: suspected permit holder returns to `idle` (`admit`) instead of `stopped`
  PooledPriorityEnabled,       \* TRUE: `highQueue` is served before `normalQueue`
  AllowOutage,                 \* TRUE: `w1` may suspect an outage before releasing permit
  AllowCancel,                 \* TRUE: `w2` may be cancelled before or after send
  IncludePooled,               \* TRUE: pooled actor `p1` participates via `highQueue`
  W2Need,                      \* 1 | 2 permits required by `w2`
  W1WaitsForW3                 \* TRUE: `w1` holds its permit until `w3` finishes

ASSUME /\ DispatchOnWaiterDrop \in BOOLEAN
       /\ ReturnPermitOnDropAfterSend \in BOOLEAN
       /\ RecheckOutageEnabled \in BOOLEAN
       /\ ReadmitOnSuspect \in BOOLEAN
       /\ PooledPriorityEnabled \in BOOLEAN
       /\ AllowOutage \in BOOLEAN
       /\ AllowCancel \in BOOLEAN
       /\ IncludePooled \in BOOLEAN
       /\ W2Need \in {1, 2}
       /\ W1WaitsForW3 \in BOOLEAN

Actors == {"w1", "w2", "w3", "p1"}
BudgetLimit == 2

Priority(a) == IF a = "p1" THEN "pooled" ELSE "normal"
Need(a) == IF a = "w2" THEN W2Need ELSE 1

VARIABLES
  available,
  normalQueue,
  highQueue,
  state,             \* "idle" | "admitted" | "queued" | "sent" | "holding" | "running" | "done" | "cancelled" | "stopped"
  providerStatus,    \* "healthy" | "suspected" | "down"
  outageTriggered,
  ranAfterOutage,
  normalBypassedPooled

vars == <<available, normalQueue, highQueue, state, providerStatus, outageTriggered, ranAfterOutage, normalBypassedPooled>>

TypeOK ==
  /\ available \in 0..BudgetLimit
  /\ normalQueue \in Seq(Actors)
  /\ highQueue \in Seq(Actors)
  /\ state \in [Actors -> {"idle", "admitted", "queued", "sent", "holding", "running", "done", "cancelled", "stopped"}]
  /\ providerStatus \in {"healthy", "suspected", "down"}
  /\ outageTriggered \in BOOLEAN
  /\ ranAfterOutage \in BOOLEAN
  /\ normalBypassedPooled \in BOOLEAN

RECURSIVE SumNeed(_)
SumNeed(S) ==
  IF S = {} THEN 0
  ELSE LET x == CHOOSE a \in S : TRUE
       IN Need(x) + SumNeed(S \ {x})

ActivePermitHolders == {a \in Actors : state[a] \in {"sent", "holding", "running"}}

PermitConservation ==
  available + SumNeed(ActivePermitHolders) = BudgetLimit

NoExecutionAfterOutage == ~ranAfterOutage

PooledPriorityRespected == ~normalBypassedPooled

RECURSIVE FilterLive(_, _)
FilterLive(q, st) ==
  IF q = <<>> THEN <<>>
  ELSE IF st[Head(q)] = "queued"
       THEN <<Head(q)>> \o FilterLive(Tail(q), st)
       ELSE FilterLive(Tail(q), st)

DispatchOnce(avail, hq, nq, st) ==
  LET hq1 == FilterLive(hq, st)
      nq1 == FilterLive(nq, st)
      pick ==
        IF PooledPriorityEnabled
        THEN IF hq1 # <<>> /\ avail >= Need(Head(hq1))
             THEN [who |-> Head(hq1), hq |-> Tail(hq1), nq |-> nq1]
             ELSE IF hq1 = <<>> /\ nq1 # <<>> /\ avail >= Need(Head(nq1))
             THEN [who |-> Head(nq1), hq |-> hq1, nq |-> Tail(nq1)]
             ELSE [who |-> "none", hq |-> hq1, nq |-> nq1]
        ELSE IF nq1 # <<>> /\ avail >= Need(Head(nq1))
             THEN [who |-> Head(nq1), hq |-> hq1, nq |-> Tail(nq1)]
             ELSE IF hq1 # <<>> /\ avail >= Need(Head(hq1))
             THEN [who |-> Head(hq1), hq |-> Tail(hq1), nq |-> nq1]
             ELSE [who |-> "none", hq |-> hq1, nq |-> nq1]
      eligiblePooled == hq1 # <<>> /\ avail >= Need(Head(hq1))
      bypassed == pick.who # "none" /\ Priority(pick.who) = "normal" /\ eligiblePooled
  IN IF pick.who = "none"
     THEN [avail |-> avail, hq |-> pick.hq, nq |-> pick.nq, st |-> st, bypassed |-> FALSE]
     ELSE [avail |-> avail - Need(pick.who),
           hq |-> pick.hq,
           nq |-> pick.nq,
           st |-> [st EXCEPT ![pick.who] = "sent"],
           bypassed |-> bypassed]

Dispatch(avail, hq, nq, st) ==
  LET r1 == DispatchOnce(avail, hq, nq, st)
      r2 == DispatchOnce(r1.avail, r1.hq, r1.nq, r1.st)
  IN [avail |-> r2.avail,
      hq |-> r2.hq,
      nq |-> r2.nq,
      st |-> r2.st,
      bypassed |-> r1.bypassed \/ r2.bypassed]

Init ==
  /\ available = BudgetLimit - 1
  /\ normalQueue = <<>>
  /\ highQueue = <<>>
  /\ state = [a \in Actors |->
       IF a = "w1" THEN "running"
       ELSE IF a = "p1" /\ ~IncludePooled THEN "done"
       ELSE "idle"]
  /\ providerStatus = "healthy"
  /\ outageTriggered = FALSE
  /\ ranAfterOutage = FALSE
  /\ normalBypassedPooled = FALSE

Admit(a) ==
  /\ a \in {"w2", "w3", "p1"}
  /\ state[a] = "idle"
  /\ providerStatus \in {"healthy", "down"}
  /\ IF providerStatus = "down"
     THEN state' = [state EXCEPT ![a] = "stopped"]
     ELSE state' = [state EXCEPT ![a] = "admitted"]
  /\ UNCHANGED <<available, normalQueue, highQueue, providerStatus, outageTriggered, ranAfterOutage, normalBypassedPooled>>

AcquireOrEnqueue(a) ==
  /\ a \in {"w2", "w3", "p1"}
  /\ state[a] = "admitted"
  /\ IF a = "w3" /\ W2Need = 2 THEN state["w2"] # "idle" ELSE TRUE
  /\ LET hq0 == FilterLive(highQueue, state)
         nq0 == FilterLive(normalQueue, state)
         canFast == IF Priority(a) = "pooled"
                    THEN hq0 = <<>> /\ available >= Need(a)
                    ELSE hq0 = <<>> /\ nq0 = <<>> /\ available >= Need(a)
     IN IF canFast
        THEN /\ available' = available - Need(a)
             /\ highQueue' = hq0
             /\ normalQueue' = nq0
             /\ state' = [state EXCEPT ![a] = "holding"]
             /\ normalBypassedPooled' = (normalBypassedPooled \/ (Priority(a) = "normal" /\ hq0 # <<>>))
        ELSE /\ available' = available
             /\ highQueue' = IF Priority(a) = "pooled" THEN Append(hq0, a) ELSE hq0
             /\ normalQueue' = IF Priority(a) = "normal" THEN Append(nq0, a) ELSE nq0
             /\ state' = [state EXCEPT ![a] = "queued"]
             /\ normalBypassedPooled' = normalBypassedPooled
  /\ UNCHANGED <<providerStatus, outageTriggered, ranAfterOutage>>

ReceivePermit(a) ==
  /\ state[a] = "sent"
  /\ state' = [state EXCEPT ![a] = "holding"]
  /\ UNCHANGED <<available, normalQueue, highQueue, providerStatus, outageTriggered, ranAfterOutage, normalBypassedPooled>>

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
                /\ normalBypassedPooled' = (normalBypassedPooled \/ res.bypassed)
        ELSE /\ available' = available
             /\ highQueue' = highQueue
             /\ normalQueue' = normalQueue
             /\ state' = st1
             /\ normalBypassedPooled' = normalBypassedPooled
  /\ UNCHANGED <<providerStatus, outageTriggered, ranAfterOutage>>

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
                /\ normalBypassedPooled' = (normalBypassedPooled \/ res.bypassed)
        ELSE /\ available' = available
             /\ highQueue' = highQueue
             /\ normalQueue' = normalQueue
             /\ state' = st1
             /\ normalBypassedPooled' = normalBypassedPooled
  /\ UNCHANGED <<providerStatus, outageTriggered, ranAfterOutage>>

EnterExecution(a) ==
  /\ state[a] = "holding"
  /\ IF providerStatus # "healthy" /\ RecheckOutageEnabled
     THEN LET nextState == IF ReadmitOnSuspect THEN "idle" ELSE "stopped"
              st1 == [state EXCEPT ![a] = nextState]
              res == Dispatch(available + Need(a), highQueue, normalQueue, st1)
          IN /\ available' = res.avail
             /\ highQueue' = res.hq
             /\ normalQueue' = res.nq
             /\ state' = res.st
             /\ ranAfterOutage' = ranAfterOutage
             /\ normalBypassedPooled' = (normalBypassedPooled \/ res.bypassed)
     ELSE /\ state' = [state EXCEPT ![a] = "running"]
          /\ ranAfterOutage' = (ranAfterOutage \/ providerStatus # "healthy")
          /\ UNCHANGED <<available, normalQueue, highQueue, normalBypassedPooled>>
  /\ UNCHANGED <<providerStatus, outageTriggered>>

FinishRunning(a) ==
  /\ state[a] = "running"
  /\ IF a = "w1" /\ W1WaitsForW3 THEN state["w3"] \in {"done", "stopped"} ELSE TRUE
  /\ LET st1 == [state EXCEPT ![a] = "done"]
         res == Dispatch(available + Need(a), highQueue, normalQueue, st1)
     IN /\ available' = res.avail
        /\ highQueue' = res.hq
        /\ normalQueue' = res.nq
        /\ state' = res.st
        /\ normalBypassedPooled' = (normalBypassedPooled \/ res.bypassed)
  /\ UNCHANGED <<providerStatus, outageTriggered, ranAfterOutage>>

FinishWithOutage ==
  /\ AllowOutage
  /\ state["w1"] = "running"
  /\ ~outageTriggered
  /\ providerStatus = "healthy"
  /\ IF W1WaitsForW3 THEN state["w3"] \in {"done", "stopped"} ELSE TRUE
  /\ providerStatus' = "suspected"
  /\ outageTriggered' = TRUE
  /\ LET st1 == [state EXCEPT !["w1"] = "done"]
         res == Dispatch(available + Need("w1"), highQueue, normalQueue, st1)
     IN /\ available' = res.avail
        /\ highQueue' = res.hq
        /\ normalQueue' = res.nq
        /\ state' = res.st
        /\ normalBypassedPooled' = (normalBypassedPooled \/ res.bypassed)
  /\ UNCHANGED <<ranAfterOutage>>

ProviderRecover ==
  /\ providerStatus = "suspected"
  /\ \E a \in Actors : state[a] = "idle"
  /\ providerStatus' = "healthy"
  /\ UNCHANGED <<available, normalQueue, highQueue, state, outageTriggered, ranAfterOutage, normalBypassedPooled>>

ProviderConfirmDown ==
  /\ providerStatus = "suspected"
  /\ \E a \in Actors : state[a] = "idle"
  /\ providerStatus' = "down"
  /\ UNCHANGED <<available, normalQueue, highQueue, state, outageTriggered, ranAfterOutage, normalBypassedPooled>>

Next ==
  \/ \E a \in {"w2", "w3", "p1"} : Admit(a)
  \/ \E a \in {"w2", "w3", "p1"} : AcquireOrEnqueue(a)
  \/ \E a \in Actors : ReceivePermit(a)
  \/ CancelBeforeSend
  \/ CancelAfterSend
  \/ \E a \in Actors : EnterExecution(a)
  \/ \E a \in Actors : FinishRunning(a)
  \/ FinishWithOutage
  \/ ProviderRecover
  \/ ProviderConfirmDown

Spec ==
  /\ Init /\ [][Next]_vars
  /\ \A a \in {"w2", "w3", "p1"} : WF_vars(Admit(a))
  /\ \A a \in {"w2", "w3", "p1"} : WF_vars(AcquireOrEnqueue(a))
  /\ \A a \in Actors : WF_vars(ReceivePermit(a))
  /\ \A a \in Actors : WF_vars(EnterExecution(a))
  /\ \A a \in Actors : WF_vars(FinishRunning(a))
  /\ WF_vars(ProviderRecover \/ ProviderConfirmDown)

AllLiveActorsFinish ==
  <>(\A a \in Actors : state[a] \in {"done", "cancelled", "stopped"})

RecoveredActorsFinishDone ==
  ([](providerStatus # "down")) =>
    <>(\A a \in Actors : state[a] \in {"done", "cancelled"})

LiveActorsFinishAfterW2Cancel ==
  (state["w2"] = "cancelled") ~> (\A a \in Actors : state[a] \in {"done", "cancelled", "stopped"})

====
