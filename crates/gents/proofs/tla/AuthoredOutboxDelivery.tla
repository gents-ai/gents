---- MODULE AuthoredOutboxDelivery ----
\* lean: ClientAuthoredOutbox.acknowledge, ClientAuthoredOutbox.reserve, ClientAuthoredOutbox.withdraw
\* crates: gents-store, gents-desktop-bridge
\* A delivery holds the delivery lock from `Begin` until its reply arrives or is
\* lost: `flight`. It records the signed create (`prepared`) and sends it; the
\* create is on its way to the runtime (`wire`) until the runtime commits or
\* refuses it, whatever the client does meanwhile. Taking a saved send back waits
\* for the lock and decides on the record it then reads; WithdrawHoldsLock FALSE
\* is a withdrawal that does not wait. It may come before the message is saved
\* and leaves the identity taken back (`tombstone`), which a later save reads;
\* KeepTombstone FALSE leaves nothing. AskSent FALSE decides without knowing
\* whether a create was sent. `late` is a delivery that follows the withdrawal;
\* `doubted` is a withdrawal that said the message may still arrive.
EXTENDS Naturals, LeanDecision_ClientAuthoredOutbox
CONSTANTS StableIdentity, KeepJournal, RespectReceipt, WithdrawHoldsLock, KeepTombstone, AskSent
VARIABLES authored, pending, online, flight, prepared, wire, reply, nativeRows,
          takenBack, tombstone, doubted, late
vars == <<authored, pending, online, flight, prepared, wire, reply, nativeRows,
          takenBack, tombstone, doubted, late>>
Init == /\ authored = FALSE /\ pending = FALSE /\ online = FALSE
        /\ flight = FALSE /\ prepared = FALSE /\ wire = FALSE /\ reply = FALSE
        /\ nativeRows = 0 /\ takenBack = FALSE /\ tombstone = FALSE
        /\ doubted = FALSE /\ late = FALSE
Author == /\ ~authored
          /\ reserve(TRUE, TRUE, tombstone, FALSE, tombstone) = "insert"
          /\ authored' = TRUE /\ pending' = TRUE
          /\ UNCHANGED <<online, flight, prepared, wire, reply, nativeRows, takenBack, tombstone, doubted, late>>
Connect == /\ online' = ~online
           /\ UNCHANGED <<authored, pending, flight, prepared, wire, reply, nativeRows, takenBack, tombstone, doubted, late>>
Begin == /\ online /\ pending /\ ~flight /\ flight' = TRUE
         /\ UNCHANGED <<authored, pending, online, prepared, wire, reply, nativeRows, takenBack, tombstone, doubted, late>>
Send == /\ flight /\ ~wire /\ ~reply /\ prepared' = TRUE /\ wire' = TRUE
        /\ UNCHANGED <<authored, pending, online, flight, reply, nativeRows, takenBack, tombstone, doubted, late>>
Commit == /\ wire /\ ~reply /\ nativeRows < 2
          /\ nativeRows' = IF StableIdentity THEN 1 ELSE nativeRows + 1
          /\ late' = (late \/ (takenBack /\ nativeRows = 0))
          /\ wire' = FALSE /\ reply' = flight
          /\ UNCHANGED <<authored, pending, online, flight, prepared, takenBack, tombstone, doubted>>
Abort == /\ wire /\ wire' = FALSE /\ flight' = FALSE
         /\ UNCHANGED <<authored, pending, online, prepared, reply, nativeRows, takenBack, tombstone, doubted, late>>
Receive(binding) ==
    /\ online /\ pending /\ (reply \/ ~binding)
    /\ LET accepted == IF RespectReceipt THEN acknowledge(binding, nativeRows > 0) ELSE TRUE
       IN pending' = IF accepted THEN FALSE ELSE pending
    /\ flight' = FALSE /\ reply' = FALSE
    /\ UNCHANGED <<authored, online, prepared, wire, nativeRows, takenBack, tombstone, doubted, late>>
LoseReply == /\ reply /\ reply' = FALSE /\ flight' = FALSE
             /\ UNCHANGED <<authored, pending, online, prepared, wire, nativeRows, takenBack, tombstone, doubted, late>>
Reopen == /\ authored /\ (flight \/ pending)
          /\ pending' = IF KeepJournal THEN pending ELSE FALSE
          /\ flight' = FALSE /\ reply' = FALSE
          /\ UNCHANGED <<authored, online, prepared, wire, nativeRows, takenBack, tombstone, doubted, late>>
Withdraw == /\ ~takenBack
            /\ WithdrawHoldsLock => ~flight
            /\ LET answer == withdraw(TRUE, authored, pending, tombstone, AskSent /\ prepared)
               IN /\ answer \in {"withdrawn", "inDoubt"}
                  /\ doubted' = (answer = "inDoubt")
            /\ takenBack' = TRUE /\ tombstone' = KeepTombstone /\ pending' = FALSE
            /\ UNCHANGED <<authored, online, flight, prepared, wire, reply, nativeRows, late>>
Next == Author \/ Connect \/ Begin \/ Send \/ Commit \/ Abort \/ LoseReply \/ Reopen \/ Withdraw
        \/ (\E bound \in BOOLEAN : Receive(bound))
Spec == Init /\ [][Next]_vars
\* An authored message is saved until it is delivered or taken back.
NoLostIntent == (authored /\ nativeRows = 0) => (pending \/ takenBack)
CreatedOnce == nativeRows <= 1
\* Only a withdrawal that said the message may still arrive is followed by it.
TakenBackStaysBack == late => doubted
====
