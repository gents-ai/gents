---- MODULE SessionSiblingContention ----
\* lean: TransactionReplay.disposition
\* crates: gents-session, gents-toolcalls, gents-store
\* models: Background.receiptContentionAttempts, SessionQueue.InterruptGeneration.markerReadFootprint
\* Contention between an in-turn or completion transaction and up to `Max`
\* running background children of the same session (`AgentSession` +
\* `AgentMessage` sequence = `"sess"`, `AgentRequest` = `"req"`).
\*
\* Each running background child commits TWO session-scoped transactions when it
\* finishes (`finish.rs`):
\*   1. `ChildComplete(c)` (`tool_call.complete_delivery`): terminalizes the
\*      child row and refreshes `AgentSession.observation` (bumps `"sess"`);
\*   2. `ChildNotify(c)` (`lifecycle.enqueue_background_completion`): appends
\*      the completion notification `AgentMessage` and touches `AgentSession`
\*      when creating a wake (bumps `"sess"`).
\* Meanwhile at most `Renewals` execution lease renewals (`"req"`) land within
\* one attempt series under the renewal cadence premise.
\*
\* The tracked caller transaction `op` is one of:
\*   - `"start"` (`tool_call.start_running_canonical`, Standard `StartAttempts`):
\*     fences on `AgentRequest` and the session's interrupt marker. When
\*     `StartReadsSession` is FALSE (`InterruptGeneration.markerReadFootprint`),
\*     `session_marker_in_txn` locates the marker by `(node_did, session_id)`
\*     without reading `AgentSession`, so `KeysOf("start") = {"req"}`. When TRUE
\*     (the bug where `read_for_session_in_txn` read `AgentSession` first),
\*     `"sess"` enters its read set and running children exhaust `StartAttempts`.
\*   - `"admit"` (`admit_spawned_background`, `complete_delivery`,
\*     `publish_provider_turn`): reads `"req"` and `"sess"`, budget `AdmitAttempts`
\*     (`Background.receiptContentionAttempts = 2 * Max + 2`).
\*   - `"notify"` (`lifecycle.enqueue_background_completion`): contends on
\*     `"sess"` with up to `Max` sibling children, budget `NotifyAttempts`
\*     (`2 * Max + 2` with `contend_with_request_siblings()`, vs 4 without it).
EXTENDS Naturals, FiniteSets, LeanDecision_TransactionReplay

CONSTANTS
  Max,                \* running sibling children (`maxBackgroundedPerParent`)
  Renewals,           \* lease renewal commits that can land in one attempt series
  StartReadsSession,  \* TRUE reproduces `read_for_session_in_txn` reading AgentSession
  StartAttempts,      \* Standard attempt budget (4)
  AdmitAttempts,      \* sibling-contended attempt budget (`2 * Max + 2` vs `Max + 2`)
  NotifyAttempts      \* completion-enqueue attempt budget (`2 * Max + 2` vs Standard 4)

ASSUME /\ Max \in Nat \ {0}
       /\ Renewals \in Nat
       /\ StartReadsSession \in BOOLEAN
       /\ StartAttempts \in Nat \ {0}
       /\ AdmitAttempts \in Nat \ {0}
       /\ NotifyAttempts \in Nat \ {0}

Children == 1..Max
Keys == {"req", "sess"}
Ops == {"start", "admit", "notify"}

VARIABLES
  op,      \* which caller transaction is tracked
  ver,     \* committed version of each key
  child,   \* "running" | "notifying" | "done"
  rCommits,\* renewals committed so far
  state,   \* "active" | "committed" | "lost"
  open,    \* an attempt of `op` is in flight
  snap,    \* key versions observed by the open attempt
  tries    \* attempts spent on `op`

vars == <<op, ver, child, rCommits, state, open, snap, tries>>

KeysOf ==
  CASE op = "start"  -> IF StartReadsSession THEN {"req", "sess"} ELSE {"req"}
    [] op = "admit"  -> {"req", "sess"}
    [] OTHER         -> {"sess"}

Budget ==
  CASE op = "start"  -> StartAttempts
    [] op = "admit"  -> AdmitAttempts
    [] OTHER         -> NotifyAttempts

Replays(spent, budget) ==
  disposition("conflict_retry", "commit", "conflict", FALSE, TRUE,
              spent < budget) = "retry"

TypeOK ==
  /\ op \in Ops
  /\ ver \in [Keys -> Nat]
  /\ child \in [Children -> {"running", "notifying", "done"}]
  /\ rCommits \in 0..Renewals
  /\ state \in {"active", "committed", "lost"}
  /\ open \in BOOLEAN
  /\ snap \in [Keys -> Nat]
  /\ tries \in Nat

Init ==
  /\ op \in Ops
  /\ ver = [k \in Keys |-> 0]
  /\ child = [c \in Children |-> "running"]
  /\ rCommits = 0
  /\ state = "active"
  /\ open = FALSE
  /\ snap = [k \in Keys |-> 0]
  /\ tries = 0

Begin ==
  /\ state = "active"
  /\ ~open
  /\ open' = TRUE
  /\ snap' = ver
  /\ tries' = tries + 1
  /\ UNCHANGED <<op, ver, child, rCommits, state>>

Conflicts == \E k \in KeysOf : ver[k] # snap[k]

Abort ==
  /\ state = "active"
  /\ open
  /\ Conflicts
  /\ open' = FALSE
  /\ state' = IF Replays(tries, Budget) THEN "active" ELSE "lost"
  /\ UNCHANGED <<op, ver, child, rCommits, snap, tries>>

Commit ==
  /\ state = "active"
  /\ open
  /\ ~Conflicts
  /\ open' = FALSE
  /\ state' = "committed"
  /\ UNCHANGED <<op, ver, child, rCommits, snap, tries>>

ChildComplete(c) ==
  /\ state = "active"
  /\ child[c] = "running"
  /\ child' = [child EXCEPT ![c] = "notifying"]
  /\ ver' = [ver EXCEPT !["sess"] = @ + 1]
  /\ UNCHANGED <<op, rCommits, state, open, snap, tries>>

ChildNotify(c) ==
  /\ state = "active"
  /\ child[c] = "notifying"
  /\ child' = [child EXCEPT ![c] = "done"]
  /\ ver' = [ver EXCEPT !["sess"] = @ + 1]
  /\ UNCHANGED <<op, rCommits, state, open, snap, tries>>

RenewCommit ==
  /\ state = "active"
  /\ rCommits < Renewals
  /\ rCommits' = rCommits + 1
  /\ ver' = [ver EXCEPT !["req"] = @ + 1]
  /\ UNCHANGED <<op, child, state, open, snap, tries>>

Next ==
  \/ Begin
  \/ Abort
  \/ Commit
  \/ \E c \in Children : ChildComplete(c) \/ ChildNotify(c)
  \/ RenewCommit

Spec ==
  /\ Init
  /\ [][Next]_vars
  /\ WF_vars(Begin)
  /\ WF_vars(Abort)
  /\ WF_vars(Commit)

NoConflictLoss == state # "lost"

EveryOpSettles == <>(state = "committed")

====
