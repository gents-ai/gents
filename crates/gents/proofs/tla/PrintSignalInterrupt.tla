---- MODULE PrintSignalInterrupt ----
\* lean: PrintSignal.signalAction, PrintSignal.postSendAction, PrintSignal.targetAction
\* crates: gents-cli, gents-session
EXTENDS Naturals, LeanDecision_PrintSignal

\* Interleaving of OS termination signals (SIGINT/SIGTERM), the `gents -p`
\* client (send, wait, successor following, interrupt, ack wait), and the
\* runtime executing or folding the request. Without `--detach`, a clean
\* acknowledged exit guarantees the active work (including any folded/replaced
\* successor) is terminal and a silent before-send exit never abandons a live
\* request. With `--detach`, the client never latches an interrupt and only
\* exits with the confirmed-send follow code once the request exists.
CONSTANTS AwaitSend, AwaitAck, FailOnUnconfirmedNotFound, FollowSuccessor
VARIABLES detach, phase, server, folded, succ, target, latched, pendingSig,
          signalsSent, exitKind, sendOutcome, postSendUnconfirmed,
          unconfirmedInFlight

vars == <<detach, phase, server, folded, succ, target, latched, pendingSig,
          signalsSent, exitKind, sendOutcome, postSendUnconfirmed,
          unconfirmedInFlight>>

activeState == IF folded THEN succ ELSE server

targetState == IF target = "orig" THEN server ELSE succ

targetObs ==
  IF targetState = "absent" THEN "missing"
  ELSE IF target = "orig" /\ server = "superseded" THEN "superseded_with_successor"
  ELSE IF targetState \in {"interrupted", "completed"} THEN "terminal"
  ELSE "active"

Init ==
  /\ detach \in {FALSE, TRUE}
  /\ phase = "before_send"
  /\ server = "absent"
  /\ folded = FALSE
  /\ succ = "absent"
  /\ target = "orig"
  /\ latched = FALSE
  /\ pendingSig = 0
  /\ signalsSent = 0
  /\ exitKind = "none"
  /\ sendOutcome = "none"
  /\ postSendUnconfirmed = FALSE
  /\ unconfirmedInFlight = FALSE

SignalArrives ==
  /\ signalsSent < 2
  /\ phase # "exited"
  /\ signalsSent' = signalsSent + 1
  /\ pendingSig' = pendingSig + 1
  /\ UNCHANGED <<detach, phase, server, folded, succ, target, latched, exitKind,
                 sendOutcome, postSendUnconfirmed, unconfirmedInFlight>>

StartSend ==
  /\ phase = "before_send"
  /\ phase' = "sending"
  /\ UNCHANGED <<detach, server, folded, succ, target, latched, pendingSig,
                 signalsSent, exitKind, sendOutcome, postSendUnconfirmed,
                 unconfirmedInFlight>>

ServerCommit ==
  /\ phase \in {"sending", "awaiting_send"} \/ unconfirmedInFlight
  /\ server = "absent"
  /\ server' = "pending"
  /\ unconfirmedInFlight' = FALSE
  /\ UNCHANGED <<detach, phase, folded, succ, target, latched, pendingSig,
                 signalsSent, exitKind, sendOutcome, postSendUnconfirmed>>

ServerFold ==
  /\ server = "pending"
  /\ ~folded
  /\ ~latched
  /\ server' = "superseded"
  /\ folded' = TRUE
  /\ succ' = "processing"
  /\ UNCHANGED <<detach, phase, target, latched, pendingSig, signalsSent,
                 exitKind, sendOutcome, postSendUnconfirmed,
                 unconfirmedInFlight>>

ServerStep ==
  /\ \/ /\ ~folded
        /\ \/ server = "pending" /\ ~latched /\ server' = "processing"
           \/ server = "pending" /\ latched /\ server' = "interrupted"
           \/ server = "processing" /\ latched /\ server' = "interrupted"
           \/ server = "processing" /\ ~latched /\ server' = "completed"
        /\ UNCHANGED succ
     \/ /\ folded
        /\ \/ succ = "processing" /\ latched /\ succ' = "interrupted"
           \/ succ = "processing" /\ ~latched /\ succ' = "completed"
        /\ UNCHANGED server
  /\ UNCHANGED <<detach, phase, folded, target, latched, pendingSig,
                 signalsSent, exitKind, sendOutcome, postSendUnconfirmed,
                 unconfirmedInFlight>>

SendSettlesNormal ==
  /\ phase = "sending"
  /\ sendOutcome = "none"
  /\ \/ /\ server # "absent"
        /\ phase' = "waiting"
        /\ exitKind' = "none"
        /\ unconfirmedInFlight' = unconfirmedInFlight
     \/ /\ server # "absent"
        /\ phase' = "exited"
        /\ exitKind' = "detach_follow"
        /\ unconfirmedInFlight' = unconfirmedInFlight
     \/ /\ server = "absent"
        /\ phase' = "exited"
        /\ exitKind' = "error"
        /\ unconfirmedInFlight' \in {FALSE, TRUE}
  /\ UNCHANGED <<detach, server, folded, succ, target, latched, pendingSig,
                 signalsSent, sendOutcome, postSendUnconfirmed>>

SendSettlesAwaiting ==
  /\ phase = "awaiting_send"
  /\ sendOutcome = "none"
  /\ \/ /\ server # "absent"
        /\ sendOutcome' \in {"confirmed", "receipt_unavailable", "unconfirmed"}
        /\ unconfirmedInFlight' = unconfirmedInFlight
     \/ /\ server = "absent"
        /\ sendOutcome' = "rejected"
        /\ unconfirmedInFlight' = FALSE
     \/ /\ server = "absent"
        /\ sendOutcome' = "unconfirmed"
        /\ unconfirmedInFlight' \in {FALSE, TRUE}
  /\ UNCHANGED <<detach, phase, server, folded, succ, target, latched,
                 pendingSig, signalsSent, exitKind, postSendUnconfirmed>>

HandlePostSend ==
  /\ phase = "awaiting_send"
  /\ sendOutcome # "none"
  /\ LET act == postSendAction(sendOutcome, detach)
     IN CASE act = "interrupt_and_await_ack" ->
               /\ phase' = "interrupting"
               /\ postSendUnconfirmed' = (sendOutcome = "unconfirmed")
               /\ exitKind' = "none"
          [] act = "detach_confirmed" ->
               /\ phase' = "exited"
               /\ exitKind' = "detach_follow"
               /\ UNCHANGED postSendUnconfirmed
          [] act = "report_send_error" ->
               /\ phase' = "exited"
               /\ exitKind' = "error"
               /\ UNCHANGED postSendUnconfirmed
  /\ UNCHANGED <<detach, server, folded, succ, target, latched, pendingSig,
                 signalsSent, sendOutcome, unconfirmedInFlight>>

ConsumeSignal ==
  /\ pendingSig > 0
  /\ phase # "exited"
  /\ pendingSig' = pendingSig - 1
  /\ LET act == signalAction(phase, detach)
     IN CASE act = "exit_immediately" ->
               /\ phase' = "exited"
               /\ exitKind' = IF phase = "before_send" THEN "before_send"
                              ELSE IF phase = "terminal" THEN "acknowledged"
                              ELSE "forced"
          [] act = "detach" ->
               /\ phase' = "exited"
               /\ exitKind' = "detach_follow"
          [] act \in {"await_send_then_interrupt", "await_send_then_detach"} ->
               IF AwaitSend
                 THEN /\ phase' = "awaiting_send"
                      /\ exitKind' = "none"
                 ELSE /\ phase' = "exited"
                      /\ exitKind' = "before_send"
          [] act = "interrupt_and_await_ack" ->
               /\ phase' = "interrupting"
               /\ exitKind' = "none"
  /\ UNCHANGED <<detach, server, folded, succ, target, latched, signalsSent,
                 sendOutcome, postSendUnconfirmed, unconfirmedInFlight>>

WaitObserveTerminal ==
  /\ phase = "waiting"
  /\ activeState \in {"interrupted", "completed"}
  /\ phase' = "terminal"
  /\ UNCHANGED <<detach, server, folded, succ, target, latched, pendingSig,
                 signalsSent, exitKind, sendOutcome, postSendUnconfirmed,
                 unconfirmedInFlight>>

FinishTerminal ==
  /\ phase = "terminal"
  /\ phase' = "exited"
  /\ exitKind' = "ok"
  /\ UNCHANGED <<detach, server, folded, succ, target, latched, pendingSig,
                 signalsSent, sendOutcome, postSendUnconfirmed,
                 unconfirmedInFlight>>

InterruptLatch ==
  /\ phase = "interrupting"
  /\ ~latched
  /\ LET act == IF ~FollowSuccessor /\ targetObs = "superseded_with_successor"
                THEN "already_terminal"
                ELSE targetAction(targetObs)
     IN CASE act = "follow_successor" ->
               /\ target' = "succ"
               /\ UNCHANGED <<phase, server, succ, latched, exitKind>>
          [] act = "already_terminal" ->
               /\ phase' = "exited"
               /\ exitKind' = "acknowledged"
               /\ UNCHANGED <<server, succ, target, latched>>
          [] act = "interrupt_target" ->
               IF targetState = "absent" THEN
                 /\ UNCHANGED <<server, succ, target, latched>>
                 /\ phase' = "exited"
                 /\ exitKind' = IF postSendUnconfirmed /\ ~FailOnUnconfirmedNotFound
                                THEN "before_send"
                                ELSE "error"
               ELSE
                 /\ latched' = TRUE
                 /\ server' = IF target = "orig" /\ server = "pending"
                              THEN "interrupted" ELSE server
                 /\ UNCHANGED <<succ, target>>
                 /\ IF AwaitAck
                      THEN /\ phase' = "interrupting"
                           /\ exitKind' = "none"
                      ELSE /\ phase' = "exited"
                           /\ exitKind' = "acknowledged"
  /\ UNCHANGED <<detach, folded, pendingSig, signalsSent, sendOutcome,
                 postSendUnconfirmed, unconfirmedInFlight>>

InterruptObserveAck ==
  /\ phase = "interrupting"
  /\ latched
  /\ \/ /\ activeState \in {"interrupted", "completed"}
        /\ phase' = "exited"
        /\ exitKind' = "acknowledged"
     \/ /\ phase' = "exited"
        /\ exitKind' = "error"
  /\ UNCHANGED <<detach, server, folded, succ, target, latched, pendingSig,
                 signalsSent, sendOutcome, postSendUnconfirmed,
                 unconfirmedInFlight>>

Next ==
  \/ SignalArrives
  \/ StartSend
  \/ ServerCommit
  \/ ServerFold
  \/ ServerStep
  \/ SendSettlesNormal
  \/ SendSettlesAwaiting
  \/ HandlePostSend
  \/ ConsumeSignal
  \/ WaitObserveTerminal
  \/ FinishTerminal
  \/ InterruptLatch
  \/ InterruptObserveAck

Spec == Init /\ [][Next]_vars

CleanAckImpliesTerminal ==
  exitKind = "acknowledged" => activeState \in {"interrupted", "completed"}

DetachNeverInterrupts ==
  detach => ~latched

DetachExit4MeansCommitted ==
  exitKind = "detach_follow" => server # "absent"

NoSilentExitOnLiveRequest ==
  exitKind = "before_send" => server = "absent"
====
