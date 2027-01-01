---- MODULE PublicationWake ----
\* lean: EventDelivery.Watcher.offersPending, EventDelivery.Watcher.deliveredClaim, EventDelivery.Watcher.waitsForInterruptGrant, EventDelivery.Watcher.interruptClaim, AccessWake.listens
\* crates: gents-session, gents-shared-home, gents-host, gents-cli
EXTENDS LeanDecision_EventDelivery_Watcher, LeanDecision_AccessWake

\* On the successful account recovery path, HomeDesk activates the backup
\* after takeover. The CLI can receive the verified receipt before or after
\* the server publishes its default Agent for the expected GraphQL endpoint.
\* The client checks that runtime state after the receipt, then submits its
\* first prompt. The new session and request become readable at commit.
\*
\* A published request's session is readable. Its interrupt marker is
\* visible, genuinely missing, or waiting for a Vera parent grant. The
\* publication and grant are independent. A watcher takes a cooldown mark
\* on delivery. A separate claimant may enter once without the watcher.
\* Each observes the owner's debt and then reads the marker as the Agent.
\* The grant can settle between either pair of reads.
\*
\* Safeguards, each removed by one constant:
\*   OfferAwaited      offer a request whose publication is awaited
\*   OfferEarly        offer a live request waiting for its marker
\*   DropMarkerWake    omit the access wake when the grant settles
\*   IgnoreClaimGrant  disregard the claim's observed grant
\*   ReverseClaimReads read the marker before observing the grant

CONSTANTS OfferAwaited, OfferEarly, DropMarkerWake, IgnoreClaimGrant, ReverseClaimReads
VARIABLES home, receipt, ready, observed, provider, grant, deadline, committed,
          publication, wake, scan, sampled,
          sampledGrant, marked, delivered, direct, fromWatcher, claim, claimGrant, claimMarker,
          result, blocked, expired
vars == <<home, receipt, ready, observed, provider, grant, deadline, committed,
          publication, wake, scan, sampled,
          sampledGrant, marked, delivered, direct, fromWatcher, claim, claimGrant, claimMarker,
          result, blocked, expired>>
fixed == <<home, receipt, ready, observed, provider, deadline>>
watcher == <<scan, sampled, sampledGrant, marked, delivered>>
claimant == <<direct, fromWatcher, claim, claimGrant, claimMarker, result, blocked>>

Init ==
  /\ home \in {"ordinary", "backup"}
  /\ receipt = FALSE
  /\ ready = FALSE
  /\ observed = FALSE
  /\ provider \in {"node_store", "embedded_vera"}
  /\ grant = "none"
  /\ deadline \in BOOLEAN
  /\ home = "backup" => (provider = "embedded_vera" /\ ~deadline)
  /\ committed = FALSE
  /\ publication = "awaited"
  /\ wake = FALSE
  /\ scan = "idle"
  /\ sampled = "none"
  /\ sampledGrant = FALSE
  /\ marked = FALSE
  /\ delivered = FALSE
  /\ direct \in BOOLEAN
  /\ home = "backup" => ~direct
  /\ fromWatcher = FALSE
  /\ claim = "idle"
  /\ claimGrant = FALSE
  /\ claimMarker = "unreadable"
  /\ result = "pending"
  /\ blocked = FALSE
  /\ expired = FALSE

request == <<provider, deadline, grant, committed, publication, wake, watcher, claimant, expired>>

TakeOver ==
  /\ home = "backup"
  /\ home' = "active"
  /\ UNCHANGED <<receipt, ready, observed, request>>

ReceiveReceipt ==
  /\ home = "active" /\ ~receipt
  /\ receipt' = TRUE
  /\ UNCHANGED <<home, ready, observed, request>>

PublishAgent ==
  /\ home = "active" /\ ~ready
  /\ ready' = TRUE
  /\ UNCHANGED <<home, receipt, observed, request>>

ObserveAgent ==
  /\ receipt /\ ready /\ ~observed
  /\ observed' = TRUE
  /\ UNCHANGED <<home, receipt, ready, request>>

Commit ==
  /\ ~committed
  /\ home = "ordinary" \/ observed
  /\ grant' \in {"owed", "visible", "missing"}
  /\ grant' = "owed" => provider = "embedded_vera"
  /\ observed => grant' # "missing"
  /\ committed' = TRUE
  /\ wake' = TRUE
  /\ UNCHANGED <<fixed, publication, watcher, claimant, expired>>

Publish ==
  /\ committed /\ publication = "awaited"
  /\ publication' = "published"
  /\ wake' = TRUE
  /\ UNCHANGED <<fixed, grant, committed, watcher, claimant, expired>>

Grant ==
  /\ committed /\ grant = "owed"
  /\ grant' = "visible"
  /\ wake' = (wake \/ (~DropMarkerWake /\ listens(provider)))
  /\ UNCHANGED <<fixed, committed, publication, watcher, claimant, expired>>

Sample ==
  /\ scan = "idle" /\ wake
  /\ wake' = FALSE
  /\ sampled' = IF result = "pending" THEN publication ELSE "none"
  /\ sampledGrant' = (grant = "owed")
  /\ scan' = "reading"
  /\ UNCHANGED <<fixed, grant, committed, publication, marked, delivered, claimant, expired>>

Decide ==
  /\ scan = "reading"
  /\ LET offer == sampled # "none" /\ ~marked /\ result = "pending"
                   /\ (OfferAwaited \/ offersPending(deadline, sampled))
                   /\ (OfferEarly \/ ~waitsForInterruptGrant(deadline, sampledGrant, grant = "visible"))
     IN /\ marked' = (marked \/ offer)
        /\ delivered' = (delivered \/ offer)
  /\ scan' = "idle"
  /\ UNCHANGED <<fixed, grant, committed, publication, wake, sampled, sampledGrant, claimant, expired>>

StartClaim ==
  /\ claim = "idle" /\ result = "pending"
  /\ delivered \/ (direct /\ committed /\ publication = "published" /\ ~deadline)
  /\ direct' = (direct /\ delivered)
  /\ fromWatcher' = delivered
  /\ delivered' = FALSE
  /\ claim' = IF deadline THEN "expired"
              ELSE IF ~deliveredClaim(publication = "awaited") THEN "idle"
              ELSE IF ReverseClaimReads THEN "marker" ELSE "grant"
  /\ UNCHANGED <<fixed, grant, committed, publication, wake, scan, sampled,
                 sampledGrant, marked, claimGrant, claimMarker, result, blocked, expired>>

ReadGrant ==
  /\ claim = "grant"
  /\ claimGrant' = (grant = "owed")
  /\ claim' = IF ReverseClaimReads THEN "decide" ELSE "marker"
  /\ UNCHANGED <<fixed, grant, committed, publication, wake, watcher, direct, fromWatcher,
                 claimMarker, result, blocked, expired>>

ReadMarker ==
  /\ claim = "marker"
  /\ claimMarker' = IF grant = "visible" THEN "found" ELSE "unreadable"
  /\ claim' = IF ReverseClaimReads THEN "grant" ELSE "decide"
  /\ UNCHANGED <<fixed, grant, committed, publication, wake, watcher, direct, fromWatcher,
                 claimGrant, result, blocked, expired>>

FinishClaim ==
  /\ claim \in {"expired", "decide"}
  /\ LET action == IF claim = "expired" THEN "expired"
                   ELSE interruptClaim(~IgnoreClaimGrant /\ claimGrant, claimMarker, TRUE)
     IN /\ result' = IF action = "defer" THEN "pending" ELSE action
        /\ blocked' = (blocked \/ (action = "defer" /\ fromWatcher))
  /\ claim' = "idle"
  /\ UNCHANGED <<fixed, grant, committed, publication, wake, watcher, direct, fromWatcher,
                 claimGrant, claimMarker, expired>>

Step == TakeOver \/ ReceiveReceipt \/ PublishAgent \/ ObserveAgent
        \/ Commit \/ Publish \/ Grant \/ Sample \/ Decide
        \/ StartClaim \/ ReadGrant \/ ReadMarker \/ FinishClaim

Expire ==
  /\ ~ENABLED Step /\ result = "pending"
  /\ expired' = TRUE
  /\ marked' = FALSE
  /\ wake' = TRUE
  /\ UNCHANGED <<fixed, grant, committed, publication, scan, sampled, sampledGrant, delivered, claimant>>

Next == Step \/ Expire
Spec == Init /\ [][Next]_vars /\ WF_vars(Next)

FirstPrompt == home # "ordinary" => <> (observed /\ result = "record")
Covered == result = "uncovered" => grant = "missing"
Unmarked == ~blocked
ClaimedByEvents == ~expired
Claimed == <> (result = IF deadline THEN "expired" ELSE IF grant = "missing" THEN "uncovered" ELSE "record")
====
