---- MODULE InterruptGrantWake ----
\* lean: EventDelivery.Watcher.waitsForInterruptGrant, EventDelivery.Watcher.deliveredClaim
\* crates: gents-store, gents-session
EXTENDS LeanDecision_EventDelivery_Watcher

\* A client commits one request, session and marker. The Vera provider applies
\* the three grants independently, each making an access-change wake. A scan
\* can see both the request and session before it sees the marker's parent.
\* The claim reads the marker as its Agent. A delivered request takes a mark,
\* so an early offer spends its chance to wake on the grant.
CONSTANTS OfferEarly, DropMarkerWake, IgnoreClaimGrant
VARIABLES committed, request, session, marker, wake, scan, owed, delivered, outcome
vars == <<committed, request, session, marker, wake, scan, owed, delivered, outcome>>

Init ==
  /\ committed = FALSE
  /\ request = FALSE
  /\ session = FALSE
  /\ marker = FALSE
  /\ wake = FALSE
  /\ scan = "idle"
  /\ owed = FALSE
  /\ delivered = FALSE
  /\ outcome = "pending"

Commit ==
  /\ ~committed
  /\ committed' = TRUE
  /\ wake' = TRUE
  /\ UNCHANGED <<request, session, marker, scan, owed, delivered, outcome>>

ExposeRequest ==
  /\ committed /\ ~request
  /\ request' = TRUE
  /\ wake' = TRUE
  /\ UNCHANGED <<committed, session, marker, scan, owed, delivered, outcome>>

ExposeSession ==
  /\ committed /\ ~session
  /\ session' = TRUE
  /\ wake' = TRUE
  /\ UNCHANGED <<committed, request, marker, scan, owed, delivered, outcome>>

GrantMarker ==
  /\ committed /\ ~marker
  /\ marker' = TRUE
  /\ wake' = (wake \/ ~DropMarkerWake)
  /\ UNCHANGED <<committed, request, session, scan, owed, delivered, outcome>>

Read ==
  /\ scan = "idle" /\ wake
  /\ wake' = FALSE
  /\ scan' = IF request /\ session THEN "grant" ELSE "hidden"
  /\ UNCHANGED <<committed, request, session, marker, owed, delivered, outcome>>

ObserveGrant ==
  /\ scan = "grant"
  /\ owed' = ~marker
  /\ scan' = "marker"
  /\ UNCHANGED <<committed, request, session, marker, wake, delivered, outcome>>

Offer ==
  /\ scan \in {"hidden", "marker"}
  /\ scan' = "idle"
  /\ delivered' = (delivered \/ (outcome = "pending" /\ scan # "hidden" /\
                     (OfferEarly \/ ~waitsForInterruptGrant(FALSE, owed, marker))))
  /\ UNCHANGED <<committed, request, session, marker, wake, owed, outcome>>

Claim ==
  /\ delivered
  /\ delivered' = FALSE
  /\ outcome' = IF ~IgnoreClaimGrant /\ waitsForInterruptGrant(FALSE, ~marker, marker)
                THEN "blocked"
                ELSE IF marker /\ deliveredClaim(FALSE) THEN "claimed" ELSE "refused"
  /\ UNCHANGED <<committed, request, session, marker, wake, scan, owed>>

Next == Commit \/ ExposeRequest \/ ExposeSession \/ GrantMarker \/ Read \/ ObserveGrant \/ Offer \/ Claim
Spec == Init /\ [][Next]_vars /\ WF_vars(Next)

Covered == outcome # "refused"
Unmarked == outcome # "blocked"
Claimed == <> (outcome = "claimed")
====
