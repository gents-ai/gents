---- MODULE PairingLocks ----
\* lean: none
\* crates: gents-shared-home
\* The enrollment worker holds MembershipChanges while installing its local
\* transport binding under HomeDesk.switching. An address refresh (direct
\* or relayed) also needs both locks while applying the new device roster.
\* Both must acquire membership before switching. Locks are released when
\* each operation completes or is cancelled.
CONSTANT MembershipFirst

Actors == {"enrollment", "refresh"}
Locks == {"membership", "switching"}

First(actor) == IF actor = "enrollment" \/ MembershipFirst
                  THEN "membership" ELSE "switching"
Second(actor) == CHOOSE lock \in Locks : lock # First(actor)

VARIABLES phase, owner
vars == <<phase, owner>>

Init ==
  /\ phase = [actor \in Actors |-> "idle"]
  /\ owner = [lock \in Locks |-> "free"]

AcquireFirst(actor) ==
  /\ phase[actor] = "idle"
  /\ owner[First(actor)] = "free"
  /\ phase' = [phase EXCEPT ![actor] = "waiting"]
  /\ owner' = [owner EXCEPT ![First(actor)] = actor]

AcquireSecond(actor) ==
  /\ phase[actor] = "waiting"
  /\ owner[Second(actor)] = "free"
  /\ phase' = [phase EXCEPT ![actor] = "working"]
  /\ owner' = [owner EXCEPT ![Second(actor)] = actor]

Complete(actor) ==
  /\ phase[actor] = "working"
  /\ phase' = [phase EXCEPT ![actor] = "done"]
  /\ owner' = [lock \in Locks |-> IF owner[lock] = actor THEN "free" ELSE owner[lock]]

Next == \E actor \in Actors : AcquireFirst(actor) \/ AcquireSecond(actor) \/ Complete(actor)

Spec == Init /\ [][Next]_vars

NoCircularWait == ~ (\A actor \in Actors : phase[actor] = "waiting"
                                         /\ owner[Second(actor)] # "free")
====
