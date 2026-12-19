---- MODULE McpTaskLifecycle ----
\* lean: ToolExecution.McpProtocol.decideMcpTaskPollStep
\* crates: gents-session, gents-tools, gents-toolcalls
\* Interleaving of foreground->background MCP task promotion, parent request
\* interruption, background polling, operator cancellation, deadline expiry,
\* remote tasks/cancel, and native MailboxItem attention open/close.
EXTENDS Naturals, LeanDecision_ToolExecution_McpProtocol

CONSTANTS DetachedPromotion, RetainAttentionUntilDismissed, CancelRemoteOnStop

VARIABLES
    rowMode,          \* "foreground" | "background"
    rowState,         \* "running" | "completed" | "failed" | "cancelled" | "timed_out"
    pollerState,      \* "none" | "promoting" | "polling" | "stopped"
    parentInterrupted,\* BOOLEAN
    localCancelled,   \* BOOLEAN
    deadlineExpired,  \* BOOLEAN
    mailboxState,     \* "absent" | "open" | "dismissed"
    trackedAttention, \* BOOLEAN (in-memory AttentionHandle holds open_doc_id)
    remoteCancelSent, \* BOOLEAN
    stopRequested     \* BOOLEAN (local cancel, deadline, or fatal poll stop occurred)

vars == <<rowMode, rowState, pollerState, parentInterrupted, localCancelled,
          deadlineExpired, mailboxState, trackedAttention, remoteCancelSent, stopRequested>>

Init ==
    /\ rowMode = "foreground"
    /\ rowState = "running"
    /\ pollerState = "promoting"
    /\ parentInterrupted = FALSE
    /\ localCancelled = FALSE
    /\ deadlineExpired = FALSE
    /\ mailboxState = "absent"
    /\ trackedAttention = FALSE
    /\ remoteCancelSent = FALSE
    /\ stopRequested = FALSE

ParentInterrupt ==
    /\ ~parentInterrupted
    /\ parentInterrupted' = TRUE
    /\ IF ~DetachedPromotion /\ rowMode = "background" /\ pollerState = "promoting"
       THEN pollerState' = "none"
       ELSE pollerState' = pollerState
    /\ UNCHANGED <<rowMode, rowState, localCancelled, deadlineExpired, mailboxState,
                   trackedAttention, remoteCancelSent, stopRequested>>

CommitPromotion ==
    /\ rowMode = "foreground"
    /\ rowState = "running"
    /\ pollerState = "promoting"
    /\ ~parentInterrupted
    /\ rowMode' = "background"
    /\ pollerState' = IF DetachedPromotion THEN "polling" ELSE "promoting"
    /\ UNCHANGED <<rowState, parentInterrupted, localCancelled, deadlineExpired,
                   mailboxState, trackedAttention, remoteCancelSent, stopRequested>>

StartPollerAfterUnprotectedAwait ==
    /\ ~DetachedPromotion
    /\ rowMode = "background"
    /\ pollerState = "promoting"
    /\ ~parentInterrupted
    /\ pollerState' = "polling"
    /\ UNCHANGED <<rowMode, rowState, parentInterrupted, localCancelled, deadlineExpired,
                   mailboxState, trackedAttention, remoteCancelSent, stopRequested>>

CancelBeforePromotion ==
    /\ rowMode = "foreground"
    /\ rowState = "running"
    /\ pollerState = "promoting"
    /\ parentInterrupted
    /\ rowState' = "cancelled"
    /\ pollerState' = "stopped"
    /\ remoteCancelSent' = IF CancelRemoteOnStop THEN TRUE ELSE remoteCancelSent
    /\ stopRequested' = TRUE
    /\ UNCHANGED <<rowMode, parentInterrupted, localCancelled, deadlineExpired,
                   mailboxState, trackedAttention>>

OperatorCancel ==
    /\ rowMode = "background"
    /\ rowState = "running"
    /\ ~localCancelled
    /\ localCancelled' = TRUE
    /\ UNCHANGED <<rowMode, rowState, pollerState, parentInterrupted, deadlineExpired,
                   mailboxState, trackedAttention, remoteCancelSent, stopRequested>>

DeadlineElapses ==
    /\ rowMode = "background"
    /\ rowState = "running"
    /\ ~deadlineExpired
    /\ deadlineExpired' = TRUE
    /\ UNCHANGED <<rowMode, rowState, pollerState, parentInterrupted, localCancelled,
                   mailboxState, trackedAttention, remoteCancelSent, stopRequested>>

\* Transient failure while trying to dismiss MailboxItem during a working transition:
\* without RetainAttentionUntilDismissed, the handle forgets its doc ID while the row stays open.
TransientMailboxDismissFailure ==
    /\ pollerState = "polling"
    /\ rowState = "running"
    /\ mailboxState = "open"
    /\ trackedAttention
    /\ trackedAttention' = IF RetainAttentionUntilDismissed THEN TRUE ELSE FALSE
    /\ UNCHANGED <<rowMode, rowState, pollerState, parentInterrupted, localCancelled,
                   deadlineExpired, mailboxState, remoteCancelSent, stopRequested>>

PollStep(obs, budgetExhausted) ==
    /\ pollerState = "polling"
    /\ rowState = "running"
    /\ LET action == decideMcpTaskPollStep(
               localCancelled,
               deadlineExpired,
               obs,
               trackedAttention,
               budgetExhausted)
       IN CASE action = "continue_polling" ->
              UNCHANGED vars
          [] action = "open_or_update_attention_and_poll" ->
              /\ mailboxState' = "open"
              /\ trackedAttention' = TRUE
              /\ UNCHANGED <<rowMode, rowState, pollerState, parentInterrupted,
                             localCancelled, deadlineExpired, remoteCancelSent, stopRequested>>
          [] action = "close_attention_and_poll" ->
              /\ mailboxState' = IF trackedAttention THEN "dismissed" ELSE mailboxState
              /\ trackedAttention' = FALSE
              /\ UNCHANGED <<rowMode, rowState, pollerState, parentInterrupted,
                             localCancelled, deadlineExpired, remoteCancelSent, stopRequested>>
          [] action = "settle_completed" ->
              /\ rowState' = "completed"
              /\ pollerState' = "stopped"
              /\ mailboxState' = IF trackedAttention /\ mailboxState = "open"
                                 THEN "dismissed" ELSE mailboxState
              /\ trackedAttention' = FALSE
              /\ UNCHANGED <<rowMode, parentInterrupted, localCancelled, deadlineExpired,
                             remoteCancelSent, stopRequested>>
          [] action = "settle_failed" ->
              /\ rowState' = "failed"
              /\ pollerState' = "stopped"
              /\ mailboxState' = IF trackedAttention /\ mailboxState = "open"
                                 THEN "dismissed" ELSE mailboxState
              /\ trackedAttention' = FALSE
              /\ UNCHANGED <<rowMode, parentInterrupted, localCancelled, deadlineExpired,
                             remoteCancelSent, stopRequested>>
          [] action = "settle_cancelled" ->
              /\ rowState' = "cancelled"
              /\ pollerState' = "stopped"
              /\ mailboxState' = IF trackedAttention /\ mailboxState = "open"
                                 THEN "dismissed" ELSE mailboxState
              /\ trackedAttention' = FALSE
              /\ UNCHANGED <<rowMode, parentInterrupted, localCancelled, deadlineExpired,
                             remoteCancelSent, stopRequested>>
          [] action = "cancel_remote_and_settle_failed" ->
              /\ rowState' = "failed"
              /\ pollerState' = "stopped"
              /\ mailboxState' = IF trackedAttention /\ mailboxState = "open"
                                 THEN "dismissed" ELSE mailboxState
              /\ trackedAttention' = FALSE
              /\ remoteCancelSent' = IF CancelRemoteOnStop THEN TRUE ELSE remoteCancelSent
              /\ stopRequested' = TRUE
              /\ UNCHANGED <<rowMode, parentInterrupted, localCancelled, deadlineExpired>>
          [] action = "cancel_remote_and_settle_cancelled" ->
              /\ rowState' = "cancelled"
              /\ pollerState' = "stopped"
              /\ mailboxState' = IF trackedAttention /\ mailboxState = "open"
                                 THEN "dismissed" ELSE mailboxState
              /\ trackedAttention' = FALSE
              /\ remoteCancelSent' = IF CancelRemoteOnStop THEN TRUE ELSE remoteCancelSent
              /\ stopRequested' = TRUE
              /\ UNCHANGED <<rowMode, parentInterrupted, localCancelled, deadlineExpired>>
          [] action = "cancel_remote_and_settle_timed_out" ->
              /\ rowState' = "timed_out"
              /\ pollerState' = "stopped"
              /\ mailboxState' = IF trackedAttention /\ mailboxState = "open"
                                 THEN "dismissed" ELSE mailboxState
              /\ trackedAttention' = FALSE
              /\ remoteCancelSent' = IF CancelRemoteOnStop THEN TRUE ELSE remoteCancelSent
              /\ stopRequested' = TRUE
              /\ UNCHANGED <<rowMode, parentInterrupted, localCancelled, deadlineExpired>>

Observations == {
    "working", "input_required", "completed", "failed", "cancelled",
    "poll_transient_failure", "poll_fatal_failure"
}

Next ==
    \/ ParentInterrupt
    \/ CommitPromotion
    \/ StartPollerAfterUnprotectedAwait
    \/ CancelBeforePromotion
    \/ OperatorCancel
    \/ DeadlineElapses
    \/ TransientMailboxDismissFailure
    \/ \E obs \in Observations, exhausted \in BOOLEAN : PollStep(obs, exhausted)
    \/ (rowState # "running" /\ UNCHANGED vars)

\* Invariant 1: A committed background row while still running always has a live poller.
NoOrphanedBackgroundTask ==
    (rowMode = "background" /\ rowState = "running") => pollerState # "none"

\* Invariant 2: Once the AgentToolCall reaches any terminal state, no MailboxItem remains open.
NoLeakedMailboxOnTerminal ==
    (rowState # "running") => mailboxState # "open"

\* Invariant 3: Whenever a local stop (cancel, deadline, or fatal poll error) settles the row,
\* best-effort tasks/cancel was requested.
RemoteCancelledOnLocalStop ==
    stopRequested => remoteCancelSent

Spec == Init /\ [][Next]_vars
====
