---- MODULE SessionReadWithdrawal ----
\* lean: none
\* crates: none
\* models: ClientObservationOrdering.accepts, ClientSessionLoad.finish, ClientSessionLoad.landPreview, ClientSessionLoad.withdrawal_fences_reads
\* paths: apps/gents-desktop/src/hooks/sessionReads.ts, apps/gents-desktop/src/hooks/desktopApp.ts
(***************************************************************************
One selected target. Launch captures the presentation generation. A cold
refresh forks a preview; a warm refresh can overlap live, history and a
reload. A synchronous publication retires that generation, even when followed
by the identical grant. Permission denial by the history read can retire it
too. Completion is one JS turn: commit (including recent), return a page,
or launch the follow-up read. Fresh reads advance the refresh sequence, not
the run epoch. The older refresh cannot then win even without withdrawal.
***************************************************************************)
EXTENDS Naturals
CONSTANTS Retire, FenceRefresh, FenceRun, RememberWithdrawal
VARIABLES grant, pending, shown, recent, phase, refreshed, leaked
vars == <<grant, pending, shown, recent, phase, refreshed, leaked>>

Init ==
  /\ grant = "initial" /\ refreshed = FALSE /\ leaked = FALSE
  /\ \/ /\ pending = {"full", "preview"} /\ phase = "loading"
        /\ shown = FALSE /\ recent = FALSE
     \/ /\ pending = {"full", "live", "page", "reload"} /\ phase = "loaded"
        /\ shown = TRUE /\ recent = TRUE

Withdraw ==
  /\ grant = "initial" /\ grant' = "withdrawn"
  /\ pending' \in {pending, pending \ {"page"}}
  /\ recent' = FALSE
  /\ IF Retire THEN /\ phase' = "failed" /\ shown' = FALSE
                ELSE UNCHANGED <<phase, shown>>
  /\ UNCHANGED <<refreshed, leaked>>

Regrant ==
  /\ grant = "withdrawn" /\ grant' = "restored"
  /\ UNCHANGED <<pending, shown, recent, phase, refreshed, leaked>>

Fresh ==
  /\ grant = "restored" /\ ~refreshed /\ refreshed' = TRUE
  /\ phase' = "loading"
  /\ UNCHANGED <<grant, pending, shown, recent, leaked>>

FreshSuccess ==
  /\ refreshed /\ phase = "loading"
  /\ phase' = "loaded" /\ shown' = TRUE /\ recent' = TRUE
  /\ UNCHANGED <<grant, pending, refreshed, leaked>>

\* ClientObservationOrdering.accepts on the captured refresh or run epoch.
SameEpoch == grant = "initial" \/ (~RememberWithdrawal /\ grant = "restored")
Current(k) ==
  IF k \in {"page", "reload"} THEN ~FenceRun \/ SameEpoch
  ELSE ~refreshed /\ (~FenceRefresh \/ SameEpoch)

Complete ==
  /\ \E k \in pending:
       LET commits == Current(k) /\ (k # "preview" \/ phase = "loading")
                                /\ (k # "live" \/ shown)
       IN /\ pending' = pending \ {k}
          /\ leaked' = (leaked \/ (commits /\ grant # "initial"))
          /\ IF commits /\ k \in {"full", "live"}
             THEN /\ shown' = TRUE /\ recent' = TRUE /\ phase' = "loaded"
             ELSE /\ UNCHANGED <<shown, recent>>
                  /\ phase' = IF commits /\ k = "preview" THEN "preview" ELSE phase
  /\ UNCHANGED <<grant, refreshed>>

Next == Withdraw \/ Regrant \/ Fresh \/ FreshSuccess \/ Complete
Spec == Init /\ [][Next]_vars
Cleared == grant = "withdrawn" => ~shown /\ ~recent /\ phase = "failed"
NoLateSuccess == ~leaked
====
