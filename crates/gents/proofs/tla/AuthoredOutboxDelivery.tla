---- MODULE AuthoredOutboxDelivery ----
\* lean: ClientAuthoredOutbox.acknowledge, ClientAuthoredOutbox.withdraw
\* crates: gents-store, gents-desktop-bridge
\* A delivery holds the delivery lock from `Begin` until its reply arrives or is
\* lost: `flight`. Taking a saved send back waits for the lock and decides on the
\* record it then reads; WithdrawHoldsLock FALSE is a withdrawal that does not
\* wait. A send whose reply was lost is still pending, so it can be taken back
\* after it was delivered; `late` is the other order, a delivery that follows the
\* withdrawal.
EXTENDS Naturals, LeanDecision_ClientAuthoredOutbox
CONSTANTS StableIdentity, KeepJournal, RespectReceipt, WithdrawHoldsLock
VARIABLES authored, pending, online, flight, reply, nativeRows, takenBack, late
vars == <<authored, pending, online, flight, reply, nativeRows, takenBack, late>>
Init == /\ authored = FALSE /\ pending = FALSE /\ online = FALSE
        /\ flight = FALSE /\ reply = FALSE /\ nativeRows = 0
        /\ takenBack = FALSE /\ late = FALSE
Author == /\ ~authored /\ authored' = TRUE /\ pending' = TRUE
          /\ UNCHANGED <<online, flight, reply, nativeRows, takenBack, late>>
Connect == /\ online' = ~online /\ UNCHANGED <<authored, pending, flight, reply, nativeRows, takenBack, late>>
Begin == /\ online /\ pending /\ ~flight /\ flight' = TRUE
         /\ UNCHANGED <<authored, pending, online, reply, nativeRows, takenBack, late>>
Commit == /\ online /\ flight /\ ~reply /\ nativeRows < 2
          /\ nativeRows' = IF StableIdentity THEN 1 ELSE nativeRows + 1
          /\ late' = (late \/ (takenBack /\ nativeRows = 0))
          /\ reply' = TRUE /\ UNCHANGED <<authored, pending, online, flight, takenBack>>
Receive(binding) ==
    /\ online /\ pending /\ (reply \/ ~binding)
    /\ LET accepted == IF RespectReceipt THEN acknowledge(binding, nativeRows > 0) ELSE TRUE
       IN pending' = IF accepted THEN FALSE ELSE pending
    /\ flight' = FALSE /\ reply' = FALSE
    /\ UNCHANGED <<authored, online, nativeRows, takenBack, late>>
LoseReply == /\ reply /\ reply' = FALSE /\ flight' = FALSE
             /\ UNCHANGED <<authored, pending, online, nativeRows, takenBack, late>>
Reopen == /\ authored /\ (flight \/ pending)
          /\ pending' = IF KeepJournal THEN pending ELSE FALSE
          /\ flight' = FALSE /\ reply' = FALSE
          /\ UNCHANGED <<authored, online, nativeRows, takenBack, late>>
Withdraw == /\ authored /\ ~takenBack
            /\ WithdrawHoldsLock => ~flight
            /\ withdraw(TRUE, TRUE, pending) = "withdrawn"
            /\ takenBack' = TRUE /\ pending' = FALSE
            /\ UNCHANGED <<authored, online, flight, reply, nativeRows, late>>
Next == Author \/ Connect \/ Begin \/ Commit \/ LoseReply \/ Reopen \/ Withdraw
        \/ (\E bound \in BOOLEAN : Receive(bound))
Spec == Init /\ [][Next]_vars
\* An authored message is saved until it is delivered or taken back.
NoLostIntent == (authored /\ nativeRows = 0) => (pending \/ takenBack)
CreatedOnce == nativeRows <= 1
TakenBackStaysBack == ~late
====
