---- MODULE MobilePreviewDrain ----
\* lean: none
\* crates: none
\* models: ClientSessionLoad.preview_asked_only_cold
\* paths: apps/gents-desktop/src/hooks/mobilePreviewQueue.ts, apps/gents-desktop/src/hooks/sessionReads.ts
(**************************************************************************
Each launch starts a full read; its preview is speculative. Native calls
survive replacement. Only the latest waiting preview takes a freed slot,
and only if the full read has not settled. ClientSessionLoad.landPreview
owns landing, not modelled here.
**************************************************************************)
EXTENDS Naturals, FiniteSets
CONSTANTS Last, Limit, Verify
VARIABLES latest, loading, pending, active, stale
vars == <<latest, loading, pending, active, stale>>
Init == /\ latest = 0 /\ loading = FALSE /\ pending = 0
        /\ active = {} /\ stale = FALSE
Launch == /\ latest < Last
          /\ latest' = latest + 1 /\ loading' = TRUE
          /\ IF ~Limit \/ Cardinality(active) < 2
                THEN /\ active' = active \cup {latest'} /\ pending' = 0
                ELSE /\ UNCHANGED active /\ pending' = latest'
          /\ UNCHANGED stale
Settle == /\ loading /\ loading' = FALSE
          /\ UNCHANGED <<latest, pending, active, stale>>
Release == \E old \in active:
           /\ pending' = 0
           /\ IF pending # 0 /\ (~Verify \/ loading)
                 THEN /\ active' = (active \ {old}) \cup {pending}
                      /\ stale' = (stale \/ ~loading \/ pending # latest)
                 ELSE /\ active' = active \ {old} /\ UNCHANGED stale
           /\ UNCHANGED <<latest, loading>>
Spec == Init /\ [][Launch \/ Settle \/ Release]_vars
Bounded == Cardinality(active) <= 2
Current == ~stale
NotBlocked == pending # 0 => Cardinality(active) = 2 /\ pending = latest
====
