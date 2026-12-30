---- MODULE McpTaskLifecycle ----
\* lean: ToolExecution.McpProtocol.decideMcpTaskPollStep
\* crates: gents-session, gents-tools, gents-toolcalls
\* models: Question.step?
\* Interleaving of foreground->background MCP task promotion, parent request
\* interruption, background polling, operator cancellation, deadline expiry,
\* remote tasks/cancel, the core Question an input request files (filed,
\* withdrawn and filed again on new text, answered by its addressee), a
\* process crash, and the recovery that settles the row and withdraws the
\* Question. A store write is one step: the poll loop withdraws before it
\* returns its outcome, the row records that outcome afterwards, and recovery
\* settles the row before it withdraws.
EXTENDS Naturals, LeanDecision_ToolExecution_McpProtocol

CONSTANTS DetachedPromotion, RetainQuestionUntilWithdrawn, CancelRemoteOnStop,
          RecoveryWithdraws, WithdrawOnlyOpen, SettleFallbackWithdraw

VARIABLES
    rowMode,          \* "foreground" | "background"
    rowState,         \* "running" | "completed" | "failed" | "cancelled" | "timed_out"
    pollerState,      \* "none" | "promoting" | "polling" | "stopped" | "lost"
    parentInterrupted,\* BOOLEAN
    localCancelled,   \* BOOLEAN
    deadlineExpired,  \* BOOLEAN
    questionState,    \* "absent" | "open" | "answered" | "withdrawn": the Question filed last
    trackedQuestion,  \* BOOLEAN (the in-memory handle holds the Question's document)
    earlierOpen,      \* BOOLEAN (a Question filed before the last one is still open)
    answerOverwritten,\* BOOLEAN (a withdrawal replaced an answered status)
    reasking,         \* BOOLEAN (the poll loop withdrew for new text and has not filed again)
    settling,         \* "none" | the outcome the poll loop returned and the row has not recorded
    recovery,         \* "idle" | "settled" | "done"
    remoteCancelSent, \* BOOLEAN
    stopRequested     \* BOOLEAN (local cancel, deadline, or fatal poll stop occurred)

vars == <<rowMode, rowState, pollerState, parentInterrupted, localCancelled,
          deadlineExpired, questionState, trackedQuestion, earlierOpen, answerOverwritten,
          reasking, settling, recovery, remoteCancelSent, stopRequested>>

questionVars == <<questionState, trackedQuestion, earlierOpen, answerOverwritten, reasking>>

Init ==
    /\ rowMode = "foreground"
    /\ rowState = "running"
    /\ pollerState = "promoting"
    /\ parentInterrupted = FALSE
    /\ localCancelled = FALSE
    /\ deadlineExpired = FALSE
    /\ questionState = "absent"
    /\ trackedQuestion = FALSE
    /\ earlierOpen = FALSE
    /\ answerOverwritten = FALSE
    /\ reasking = FALSE
    /\ settling = "none"
    /\ recovery = "idle"
    /\ remoteCancelSent = FALSE
    /\ stopRequested = FALSE

\* `Question.step? .withdraw`: only an open Question is withdrawn. Without
\* WithdrawOnlyOpen the write does not match on the open status.
Withdrawn(state) ==
    IF state = "open" \/ (state = "answered" /\ ~WithdrawOnlyOpen)
    THEN "withdrawn" ELSE state

WithdrawTracked ==
    /\ questionState' = IF trackedQuestion THEN Withdrawn(questionState) ELSE questionState
    /\ answerOverwritten' =
           (answerOverwritten \/ (trackedQuestion /\ questionState = "answered" /\ ~WithdrawOnlyOpen))
    /\ trackedQuestion' = FALSE

ParentInterrupt ==
    /\ ~parentInterrupted
    /\ parentInterrupted' = TRUE
    /\ IF ~DetachedPromotion /\ rowMode = "background" /\ pollerState = "promoting"
       THEN pollerState' = "none"
       ELSE pollerState' = pollerState
    /\ UNCHANGED <<rowMode, rowState, localCancelled, deadlineExpired, questionVars,
                   settling, recovery, remoteCancelSent, stopRequested>>

CommitPromotion ==
    /\ rowMode = "foreground"
    /\ rowState = "running"
    /\ pollerState = "promoting"
    /\ ~parentInterrupted
    /\ rowMode' = "background"
    /\ pollerState' = IF DetachedPromotion THEN "polling" ELSE "promoting"
    /\ UNCHANGED <<rowState, parentInterrupted, localCancelled, deadlineExpired,
                   questionVars, settling, recovery, remoteCancelSent, stopRequested>>

StartPollerAfterUnprotectedAwait ==
    /\ ~DetachedPromotion
    /\ rowMode = "background"
    /\ pollerState = "promoting"
    /\ ~parentInterrupted
    /\ pollerState' = "polling"
    /\ UNCHANGED <<rowMode, rowState, parentInterrupted, localCancelled, deadlineExpired,
                   questionVars, settling, recovery, remoteCancelSent, stopRequested>>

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
                   questionVars, settling, recovery>>

OperatorCancel ==
    /\ rowMode = "background"
    /\ rowState = "running"
    /\ ~localCancelled
    /\ localCancelled' = TRUE
    /\ UNCHANGED <<rowMode, rowState, pollerState, parentInterrupted, deadlineExpired,
                   questionVars, settling, recovery, remoteCancelSent, stopRequested>>

DeadlineElapses ==
    /\ rowMode = "background"
    /\ rowState = "running"
    /\ ~deadlineExpired
    /\ deadlineExpired' = TRUE
    /\ UNCHANGED <<rowMode, rowState, pollerState, parentInterrupted, localCancelled,
                   questionVars, settling, recovery, remoteCancelSent, stopRequested>>

PollerBetweenSteps ==
    /\ pollerState = "polling"
    /\ settling = "none"
    /\ ~reasking

\* The addressee answers the open Question; its claim matches on the open status.
Answer ==
    /\ questionState = "open"
    /\ questionState' = "answered"
    /\ UNCHANGED <<rowMode, rowState, pollerState, parentInterrupted, localCancelled,
                   deadlineExpired, trackedQuestion, earlierOpen, answerOverwritten, reasking,
                   settling, recovery, remoteCancelSent, stopRequested>>

\* A withdrawal fails while the task is still running: without
\* RetainQuestionUntilWithdrawn the handle forgets a Question that stays open.
TransientWithdrawFailure ==
    /\ PollerBetweenSteps
    /\ questionState = "open"
    /\ trackedQuestion
    /\ trackedQuestion' = IF RetainQuestionUntilWithdrawn THEN TRUE ELSE FALSE
    /\ UNCHANGED <<rowMode, rowState, pollerState, parentInterrupted, localCancelled,
                   deadlineExpired, questionState, earlierOpen, answerOverwritten, reasking,
                   settling, recovery, remoteCancelSent, stopRequested>>

File ==
    /\ questionState' = "open"
    /\ trackedQuestion' = TRUE
    /\ earlierOpen' = (earlierOpen \/ questionState = "open")
    /\ UNCHANGED answerOverwritten

Settle(outcome, localStop) ==
    /\ WithdrawTracked
    /\ settling' = outcome
    /\ remoteCancelSent' = IF localStop /\ CancelRemoteOnStop THEN TRUE ELSE remoteCancelSent
    /\ stopRequested' = (stopRequested \/ localStop)
    /\ UNCHANGED <<rowMode, rowState, pollerState, parentInterrupted, localCancelled,
                   deadlineExpired, earlierOpen, reasking, recovery>>

PollStep(obs, budgetExhausted, newText) ==
    /\ PollerBetweenSteps
    /\ LET action == decideMcpTaskPollStep(
               localCancelled,
               deadlineExpired,
               obs,
               trackedQuestion,
               budgetExhausted)
       IN CASE action = "continue_polling" ->
              UNCHANGED vars
          [] action = "open_or_update_attention_and_poll" ->
              /\ IF ~trackedQuestion
                 THEN File /\ UNCHANGED reasking
                 ELSE IF newText
                      THEN WithdrawTracked /\ reasking' = TRUE /\ UNCHANGED earlierOpen
                      ELSE UNCHANGED questionVars
              /\ UNCHANGED <<rowMode, rowState, pollerState, parentInterrupted,
                             localCancelled, deadlineExpired, settling, recovery,
                             remoteCancelSent, stopRequested>>
          [] action = "close_attention_and_poll" ->
              /\ WithdrawTracked
              /\ UNCHANGED <<rowMode, rowState, pollerState, parentInterrupted,
                             localCancelled, deadlineExpired, earlierOpen, reasking,
                             settling, recovery, remoteCancelSent, stopRequested>>
          [] action = "settle_completed" -> Settle("completed", FALSE)
          [] action = "settle_failed" -> Settle("failed", FALSE)
          [] action = "settle_cancelled" -> Settle("cancelled", FALSE)
          [] action = "cancel_remote_and_settle_failed" -> Settle("failed", TRUE)
          [] action = "cancel_remote_and_settle_cancelled" -> Settle("cancelled", TRUE)
          [] action = "cancel_remote_and_settle_timed_out" -> Settle("timed_out", TRUE)

\* The second write of asking again; `filed` is false when no addressee
\* resolves or the write fails.
FileAfterWithdraw(filed) ==
    /\ pollerState = "polling"
    /\ reasking
    /\ reasking' = FALSE
    /\ IF filed
       THEN File
       ELSE UNCHANGED <<questionState, trackedQuestion, earlierOpen, answerOverwritten>>
    /\ UNCHANGED <<rowMode, rowState, pollerState, parentInterrupted, localCancelled,
                   deadlineExpired, settling, recovery, remoteCancelSent, stopRequested>>

\* The poll loop is cancelled, dropped, or panics after `question::file()`
\* commits in DefraDB and before `open_question_doc_id` is recorded.
FileCommitInterrupted ==
    /\ pollerState = "polling"
    /\ settling = "none"
    /\ ~trackedQuestion
    /\ questionState' = "open"
    /\ earlierOpen' = (earlierOpen \/ questionState = "open")
    /\ reasking' = FALSE
    /\ settling' = "cancelled"
    /\ UNCHANGED <<rowMode, rowState, pollerState, parentInterrupted, localCancelled,
                   deadlineExpired, trackedQuestion, answerOverwritten, recovery,
                   remoteCancelSent, stopRequested>>

\* The background owner withdraws unconditionally before recording the outcome:
\* if `open_question_doc_id` is held, withdraw that document; if not (e.g.
\* interrupted between commit and recording), fall back to withdrawing open
\* questions by scope unless SettleFallbackWithdraw is FALSE.
SettleRow ==
    /\ pollerState = "polling"
    /\ settling # "none"
    /\ IF trackedQuestion
       THEN WithdrawTracked /\ UNCHANGED earlierOpen
       ELSE IF SettleFallbackWithdraw
            THEN /\ questionState' = Withdrawn(questionState)
                 /\ answerOverwritten' =
                        (answerOverwritten \/ (questionState = "answered" /\ ~WithdrawOnlyOpen))
                 /\ earlierOpen' = FALSE
                 /\ UNCHANGED trackedQuestion
            ELSE UNCHANGED <<questionState, trackedQuestion, earlierOpen, answerOverwritten>>
    /\ rowState' = IF rowState = "running" THEN settling ELSE rowState
    /\ pollerState' = "stopped"
    /\ settling' = "none"
    /\ UNCHANGED <<rowMode, parentInterrupted, localCancelled, deadlineExpired,
                   reasking, recovery, remoteCancelSent, stopRequested>>

\* The process dies: the poll loop and its handle are gone, the row and the
\* Question stay as stored.
Crash ==
    /\ rowMode = "background"
    /\ rowState = "running"
    /\ pollerState \in {"promoting", "polling"}
    /\ pollerState' = "lost"
    /\ trackedQuestion' = FALSE
    /\ reasking' = FALSE
    /\ settling' = "none"
    /\ UNCHANGED <<rowMode, rowState, parentInterrupted, localCancelled, deadlineExpired,
                   questionState, earlierOpen, answerOverwritten, recovery,
                   remoteCancelSent, stopRequested>>

\* Recovery settles a running background row whose poll loop is lost, or
\* stops a live one first; a live loop sees the stop as a local cancel.
RecoverySettle(outcome) ==
    /\ recovery = "idle"
    /\ rowMode = "background"
    /\ rowState = "running"
    /\ pollerState \in {"polling", "lost"}
    /\ rowState' = outcome
    /\ recovery' = "settled"
    /\ localCancelled' = (localCancelled \/ pollerState = "polling")
    /\ UNCHANGED <<rowMode, pollerState, parentInterrupted, deadlineExpired, questionVars,
                   settling, remoteCancelSent, stopRequested>>

\* Recovery withdraws every open Question the call filed in its request.
RecoveryWithdraw ==
    /\ recovery = "settled"
    /\ recovery' = "done"
    /\ IF RecoveryWithdraws
       THEN /\ questionState' = Withdrawn(questionState)
            /\ answerOverwritten' =
                   (answerOverwritten \/ (questionState = "answered" /\ ~WithdrawOnlyOpen))
            /\ earlierOpen' = FALSE
       ELSE UNCHANGED <<questionState, answerOverwritten, earlierOpen>>
    /\ UNCHANGED <<rowMode, rowState, pollerState, parentInterrupted, localCancelled,
                   deadlineExpired, trackedQuestion, reasking, settling, remoteCancelSent,
                   stopRequested>>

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
    \/ Answer
    \/ TransientWithdrawFailure
    \/ \E obs \in Observations, exhausted \in BOOLEAN, newText \in BOOLEAN :
           PollStep(obs, exhausted, newText)
    \/ \E filed \in BOOLEAN : FileAfterWithdraw(filed)
    \/ FileCommitInterrupted
    \/ SettleRow
    \/ Crash
    \/ \E outcome \in {"failed", "cancelled"} : RecoverySettle(outcome)
    \/ RecoveryWithdraw
    \/ (rowState # "running" /\ UNCHANGED vars)

\* Invariant 1: A committed background row while still running always has a poll loop,
\* or lost it to a crash that recovery settles.
NoOrphanedBackgroundTask ==
    (rowMode = "background" /\ rowState = "running") => pollerState # "none"

\* Invariant 2: Once the AgentToolCall is terminal and the poll loop and recovery have
\* finished their writes, no Question the call filed is open.
NoOpenQuestionOnceSettled ==
    (/\ rowState # "running"
     /\ pollerState \in {"none", "stopped", "lost"}
     /\ settling = "none"
     /\ recovery # "settled")
        => (questionState # "open" /\ ~earlierOpen)

\* Invariant 3: Whenever a local stop (cancel, deadline, or fatal poll error) settles the row,
\* best-effort tasks/cancel was requested.
RemoteCancelledOnLocalStop ==
    stopRequested => remoteCancelSent

\* Invariant 4: A withdrawal never replaces an answer.
AnswerIsKept ==
    ~answerOverwritten

\* Invariant 5: One call never leaves two Questions open at the same time.
NoConcurrentOpenQuestions ==
    ~earlierOpen

Spec == Init /\ [][Next]_vars
====
