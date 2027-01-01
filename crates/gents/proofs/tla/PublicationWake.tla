---- MODULE PublicationWake ----
\* lean: EventDelivery.Watcher.offersPending, EventDelivery.Watcher.deliveredClaim, EventDelivery.Watcher.waitsForInterruptGrant, AccessWake.listens
\* crates: gents-session
EXTENDS LeanDecision_EventDelivery_Watcher, LeanDecision_AccessWake

\* An Agent that delegates to itself, the watcher that reads as that Agent and
\* the claim of what the watcher delivers. The author commits the child request
\* with its publication awaited and clears the marker in a later commit; each
\* commit wakes the watcher. A scan reads the row, then decides. A delivered
\* request takes a cooldown mark, and its claim reads the marker in its own
\* transaction and leaves the request pending while publication is awaited. A
\* marked request is not delivered again until its mark expires.
\*
\* Safeguard, removed by its constant:
\*   OfferAwaited   a scan offers a request whose publication is awaited.

CONSTANTS OfferAwaited, OfferEarly, IgnoreClaimGrant, DropMarkerWake
VARIABLES visible, deadline, refused, blocked, sampledGrant
extra == <<visible, deadline, refused, blocked, sampledGrant>>

Offered(read) == OfferAwaited \/ offersPending(deadline, read)

VARIABLES committed, marker, wake, phase, sampled, marked, delivered, claimed, expired
vars == <<committed, marker, wake, phase, sampled, marked, delivered, claimed, expired, extra>>

Init ==
  /\ deadline \in BOOLEAN
  /\ visible \in BOOLEAN
  /\ refused = FALSE
  /\ blocked = FALSE
  /\ sampledGrant = FALSE
  /\ committed = FALSE
  /\ marker = "awaited"
  /\ wake = FALSE
  /\ phase = "waiting"
  /\ sampled = "none"
  /\ marked = FALSE
  /\ delivered = FALSE
  /\ claimed = FALSE
  /\ expired = FALSE

Commit ==
  /\ UNCHANGED extra
  /\ ~committed
  /\ committed' = TRUE
  /\ wake' = TRUE
  /\ UNCHANGED <<marker, phase, sampled, marked, delivered, claimed, expired>>

Publish ==
  /\ UNCHANGED extra
  /\ committed /\ marker = "awaited"
  /\ marker' = "published"
  /\ wake' = TRUE
  /\ UNCHANGED <<committed, phase, sampled, marked, delivered, claimed, expired>>

Grant ==
  /\ committed /\ ~visible
  /\ visible' = TRUE
  /\ wake' = (wake \/ (~DropMarkerWake /\ listens("embedded_vera")))
  /\ UNCHANGED <<committed, marker, phase, sampled, marked, delivered, claimed, expired,
                 deadline, refused, blocked, sampledGrant>>

Sample ==
  /\ sampledGrant' = ~visible
  /\ UNCHANGED <<visible, deadline, refused, blocked>>
  /\ phase = "waiting"
  /\ wake
  /\ wake' = FALSE
  /\ sampled' = IF committed /\ ~claimed THEN marker ELSE "none"
  /\ phase' = "reading"
  /\ UNCHANGED <<committed, marker, marked, delivered, claimed, expired>>

Decide ==
  /\ UNCHANGED extra
  /\ phase = "reading"
  /\ LET deliver == sampled # "none" /\ Offered(sampled) /\ ~marked
                     /\ (OfferEarly \/ ~waitsForInterruptGrant(deadline, sampledGrant, visible))
     IN /\ marked' = (marked \/ deliver)
        /\ delivered' = (delivered \/ deliver)
  /\ phase' = "waiting"
  /\ UNCHANGED <<committed, marker, wake, sampled, claimed, expired>>

Claim ==
  /\ delivered
  /\ delivered' = FALSE
  /\ LET wait == ~IgnoreClaimGrant /\ waitsForInterruptGrant(deadline, ~visible, visible)
         ready == deliveredClaim(marker = "awaited")
     IN /\ claimed' = (deadline \/ (ready /\ visible))
        /\ refused' = (refused \/ (~deadline /\ ready /\ ~wait /\ ~visible))
        /\ blocked' = (blocked \/ (ready /\ wait))
  /\ UNCHANGED <<visible, deadline, sampledGrant>>
  /\ UNCHANGED <<committed, marker, wake, phase, sampled, marked, expired>>

Step == Grant \/ Commit \/ Publish \/ Sample \/ Decide \/ Claim

\* The mark expires only once nothing else can happen.
Expire ==
  /\ UNCHANGED extra
  /\ ~ENABLED Step
  /\ ~claimed
  /\ expired' = TRUE
  /\ marked' = FALSE
  /\ wake' = TRUE
  /\ UNCHANGED <<committed, marker, phase, sampled, delivered, claimed>>

Next == Step \/ Expire
Spec == Init /\ [][Next]_vars /\ WF_vars(Next)

\* The published request is claimed without waiting out a mark.
Covered == ~refused
Unmarked == ~blocked
ClaimedByEvents == ~expired
Claimed == <> claimed
====
