---- MODULE AcpAdapterCoordinator ----
\* lean: AcpAdapter.admitRequest, AcpAdapter.resolvePermission
\* crates: gents-client-ops
EXTENDS LeanDecision_AcpAdapter, Naturals

\* Concurrent interleaving of the ACP stdio coordinator, a prompt turn task,
\* the IDE client (prompt, back-to-back prompt, cancel, permission reply, EOF),
\* and the local approval bridge.
\*
\* Safeguards, each removed by one constant:
\*   ReleaseBeforeReply     the coordinator clears `activeTurn` atomically when
\*                          receiving `(session_id, frame)` on `done_tx` before
\*                          delivering `PromptResult` to the client; removing it
\*                          lets the client observe `PromptResult` and send a
\*                          back-to-back prompt before `activeTurn` clears.
\*   CheckCancelBeforeGrant the approval bridge re-checks `cancelled` before
\*                          writing `approval::decide(allow)`, and cancels purge
\*                          pending permissions; removing it allows a racing
\*                          client `allow` to grant after `session/cancel`.
\*   AwaitCleanupOnEof      stdin EOF / stdout EPIPE marks active turns
\*                          cancelled, denies pending approvals, and runs
\*                          `cancel_request` before shutdown completes; removing
\*                          it lets the coordinator exit with orphaned work.

CONSTANTS ReleaseBeforeReply, CheckCancelBeforeGrant, AwaitCleanupOnEof

VARIABLES turnActive, turnDone, replyVisible, backToBackBusy,
          cancelled, permPending, permReply, permDecision, grantAfterCancel,
          eofSeen, interrupted, exited, eofUnsettled

vars == <<turnActive, turnDone, replyVisible, backToBackBusy,
          cancelled, permPending, permReply, permDecision, grantAfterCancel,
          eofSeen, interrupted, exited, eofUnsettled>>

Init ==
  /\ turnActive = FALSE
  /\ turnDone = FALSE
  /\ replyVisible = FALSE
  /\ backToBackBusy = FALSE
  /\ cancelled = FALSE
  /\ permPending = FALSE
  /\ permReply = "none"
  /\ permDecision = "none"
  /\ grantAfterCancel = FALSE
  /\ eofSeen = FALSE
  /\ interrupted = FALSE
  /\ exited = FALSE
  /\ eofUnsettled = FALSE

StartPrompt ==
  /\ ~exited /\ ~eofSeen /\ ~turnActive /\ ~replyVisible
  /\ admitRequest(TRUE, TRUE, "session_prompt", TRUE, turnActive) = "dispatch_prompt"
  /\ turnActive' = TRUE
  /\ turnDone' = FALSE
  /\ cancelled' = FALSE
  /\ permPending' = FALSE
  /\ permReply' = "none"
  /\ permDecision' = "none"
  /\ interrupted' = FALSE
  /\ UNCHANGED <<replyVisible, backToBackBusy, grantAfterCancel, eofSeen, exited, eofUnsettled>>

AskPermission ==
  /\ ~exited /\ ~eofSeen /\ turnActive /\ ~turnDone /\ ~permPending /\ permDecision = "none"
  /\ (~CheckCancelBeforeGrant \/ ~cancelled)
  /\ permPending' = TRUE
  /\ UNCHANGED <<turnActive, turnDone, replyVisible, backToBackBusy,
                 cancelled, permReply, permDecision, grantAfterCancel,
                 eofSeen, interrupted, exited, eofUnsettled>>

ClientAllowPermission ==
  /\ ~exited /\ ~eofSeen /\ permPending /\ permReply = "none"
  /\ permReply' = "selected_once"
  /\ UNCHANGED <<turnActive, turnDone, replyVisible, backToBackBusy,
                 cancelled, permPending, permDecision, grantAfterCancel,
                 eofSeen, interrupted, exited, eofUnsettled>>

ResolvePermission ==
  /\ ~exited /\ permPending /\ (permReply # "none" \/ cancelled \/ eofSeen)
  /\ LET outcome == IF CheckCancelBeforeGrant /\ (cancelled \/ eofSeen)
                    THEN "cancelled"
                    ELSE IF permReply = "none" THEN "cancelled" ELSE permReply
         decided == resolvePermission(outcome, TRUE)
     IN /\ permDecision' = decided
        /\ permPending' = FALSE
        /\ permReply' = "none"
        /\ grantAfterCancel' = (grantAfterCancel \/ ((cancelled \/ eofSeen) /\ decided # "deny"))
  /\ UNCHANGED <<turnActive, turnDone, replyVisible, backToBackBusy,
                 cancelled, eofSeen, interrupted, exited, eofUnsettled>>

ClientCancel ==
  /\ ~exited /\ ~eofSeen /\ turnActive /\ ~cancelled
  /\ admitRequest(TRUE, FALSE, "session_cancel", TRUE, turnActive) = "dispatch_cancel"
  /\ cancelled' = TRUE
  /\ interrupted' = TRUE
  /\ permReply' = IF CheckCancelBeforeGrant THEN "none" ELSE permReply
  /\ UNCHANGED <<turnActive, turnDone, replyVisible, backToBackBusy,
                 permPending, permDecision, grantAfterCancel, eofSeen, exited, eofUnsettled>>

TurnFinish ==
  /\ ~exited /\ ~eofSeen /\ turnActive /\ ~turnDone /\ ~permPending
  /\ turnDone' = TRUE
  /\ replyVisible' = (~ReleaseBeforeReply)
  /\ UNCHANGED <<turnActive, backToBackBusy, cancelled, permPending, permReply,
                 permDecision, grantAfterCancel, eofSeen, interrupted, exited, eofUnsettled>>

CoordinatorRelease ==
  /\ ~exited /\ turnActive /\ turnDone
  /\ turnActive' = FALSE
  /\ turnDone' = FALSE
  /\ replyVisible' = TRUE
  /\ UNCHANGED <<backToBackBusy, cancelled, permPending, permReply,
                 permDecision, grantAfterCancel, eofSeen, interrupted, exited, eofUnsettled>>

ClientBackToBackPrompt ==
  /\ ~exited /\ ~eofSeen /\ replyVisible
  /\ LET action == admitRequest(TRUE, TRUE, "session_prompt", TRUE, turnActive)
     IN /\ backToBackBusy' = (backToBackBusy \/ (action = "reject_busy"))
        /\ replyVisible' = FALSE
        /\ turnActive' = IF action = "dispatch_prompt" THEN TRUE ELSE turnActive
        /\ turnDone' = IF action = "dispatch_prompt" THEN FALSE ELSE turnDone
        /\ cancelled' = IF action = "dispatch_prompt" THEN FALSE ELSE cancelled
        /\ permDecision' = IF action = "dispatch_prompt" THEN "none" ELSE permDecision
        /\ interrupted' = IF action = "dispatch_prompt" THEN FALSE ELSE interrupted
  /\ UNCHANGED <<permPending, permReply, grantAfterCancel, eofSeen, exited, eofUnsettled>>

ClientEof ==
  /\ ~exited /\ ~eofSeen /\ turnActive
  /\ eofSeen' = TRUE
  /\ cancelled' = TRUE
  /\ UNCHANGED <<turnActive, turnDone, replyVisible, backToBackBusy,
                 permPending, permReply, permDecision, grantAfterCancel,
                 interrupted, exited, eofUnsettled>>

EofCleanupInterrupt ==
  /\ ~exited /\ eofSeen /\ turnActive /\ ~interrupted
  /\ interrupted' = TRUE
  /\ UNCHANGED <<turnActive, turnDone, replyVisible, backToBackBusy,
                 cancelled, permPending, permReply, permDecision,
                 grantAfterCancel, eofSeen, exited, eofUnsettled>>

CoordinatorExitOnEof ==
  /\ ~exited /\ eofSeen
  /\ (~AwaitCleanupOnEof \/ ((~turnActive \/ interrupted) /\ ~permPending))
  /\ exited' = TRUE
  /\ eofUnsettled' = (eofUnsettled \/ ((turnActive /\ ~interrupted) \/ permPending))
  /\ UNCHANGED <<turnActive, turnDone, replyVisible, backToBackBusy,
                 cancelled, permPending, permReply, permDecision,
                 grantAfterCancel, eofSeen, interrupted>>

Stutter ==
  /\ exited
  /\ UNCHANGED vars

Next ==
  \/ StartPrompt
  \/ AskPermission
  \/ ClientAllowPermission
  \/ ResolvePermission
  \/ ClientCancel
  \/ TurnFinish
  \/ CoordinatorRelease
  \/ ClientBackToBackPrompt
  \/ ClientEof
  \/ EofCleanupInterrupt
  \/ CoordinatorExitOnEof
  \/ Stutter

Spec == Init /\ [][Next]_vars

NoSpuriousBusyOnBackToBackPrompt == ~backToBackBusy
NoGrantAfterCancel == ~grantAfterCancel
CleanShutdownOnEof == ~eofUnsettled
====
