---- MODULE SessionAccessConcurrency ----
\* lean: TransactionReplay.disposition
\* crates: gents-session, gents-store
\* Interleaving of concurrent `session.access.grant` (`grant_local`) and
\* `session.access.revoke` (`revoke_local`) transactions targeting the same
\* `(AgentSession, subject_did, role)`.
\*
\* Both transactions update two pieces of state: the `SessionAccessGrant`
\* projection row and the native ACP relationship on `AgentSession`.
\*
\* When `revoke` observes no active `SessionAccessGrant` row at its snapshot,
\* it executes `delete_session_grant` without writing `SessionAccessGrant`.
\* If a concurrent `grant` commits between `revoke`'s snapshot and commit:
\*   - `FenceSession = TRUE` (production): both `grant` and `revoke` write
\*     `AgentSession.observation` (`touch_session_doc_in_txn`,
\*     `TransactionFence.commonWrite`). DefraDB MVCC aborts the second writer at
\*     commit, `TransactionReplay.disposition` retries it on a fresh snapshot,
\*     and `SessionAccessGrant` stays consistent with the native ACP relation.
\*   - `FenceSession = FALSE` (unfenced): `revoke` has no conflicting document
\*     write with `grant`, commits `delete_session_grant`, and leaves an active
\*     `SessionAccessGrant` row with no live ACP relationship.
EXTENDS Naturals, LeanDecision_TransactionReplay

CONSTANTS
  MaxAttempts,    \* bounded conflict-retry budget per operation
  FenceSession    \* TRUE = CommonWrite(AgentSession); FALSE = unfenced

ASSUME /\ MaxAttempts \in Nat \ {0}
       /\ FenceSession \in BOOLEAN

Actors == {"grant", "revoke"}
RowStates == {"none", "active", "revoked"}
Phases == {"idle", "open", "retry", "done", "failed"}

VARIABLES
  sessionVer,   \* committed version of AgentSession
  grantRow,     \* committed SessionAccessGrant row state
  rowVer,       \* committed version of SessionAccessGrant
  relPresent,   \* committed native ACP relationship on AgentSession
  phase,        \* per-actor lifecycle phase
  snapSession,  \* AgentSession version observed by actor's open attempt
  snapRow,      \* SessionAccessGrant state observed by actor's open attempt
  snapRowVer,   \* SessionAccessGrant version observed by actor's open attempt
  tries         \* attempts spent by each actor

vars == <<sessionVer, grantRow, rowVer, relPresent, phase, snapSession, snapRow, snapRowVer, tries>>

TypeOK ==
  /\ sessionVer \in Nat
  /\ grantRow \in RowStates
  /\ rowVer \in Nat
  /\ relPresent \in BOOLEAN
  /\ phase \in [Actors -> Phases]
  /\ snapSession \in [Actors -> Nat]
  /\ snapRow \in [Actors -> RowStates]
  /\ snapRowVer \in [Actors -> Nat]
  /\ tries \in [Actors -> 0..MaxAttempts]

WritesRow(a) ==
  \/ (a = "grant" /\ snapRow[a] # "active")
  \/ (a = "revoke" /\ snapRow[a] = "active")

CommitConflicts(a) ==
  IF FenceSession THEN
    snapSession[a] # sessionVer
  ELSE
    WritesRow(a) /\ snapRowVer[a] # rowVer

Init ==
  /\ sessionVer = 0
  /\ grantRow = "none"
  /\ rowVer = 0
  /\ relPresent = FALSE
  /\ phase = [a \in Actors |-> "idle"]
  /\ snapSession = [a \in Actors |-> 0]
  /\ snapRow = [a \in Actors |-> "none"]
  /\ snapRowVer = [a \in Actors |-> 0]
  /\ tries = [a \in Actors |-> 0]

Open(a) ==
  /\ phase[a] \in {"idle", "retry"}
  /\ tries[a] < MaxAttempts
  /\ phase' = [phase EXCEPT ![a] = "open"]
  /\ snapSession' = [snapSession EXCEPT ![a] = sessionVer]
  /\ snapRow' = [snapRow EXCEPT ![a] = grantRow]
  /\ snapRowVer' = [snapRowVer EXCEPT ![a] = rowVer]
  /\ tries' = [tries EXCEPT ![a] = @ + 1]
  /\ UNCHANGED <<sessionVer, grantRow, rowVer, relPresent>>

Commit(a) ==
  /\ phase[a] = "open"
  /\ IF CommitConflicts(a) THEN
       LET decision ==
             disposition("conflict_retry", "commit", "conflict", FALSE, TRUE, tries[a] < MaxAttempts)
       IN
         /\ phase' = [phase EXCEPT ![a] = IF decision = "retry" THEN "retry" ELSE "failed"]
         /\ UNCHANGED <<sessionVer, grantRow, rowVer, relPresent, snapSession, snapRow, snapRowVer, tries>>
     ELSE
       /\ sessionVer' = IF FenceSession THEN sessionVer + 1 ELSE sessionVer
       /\ grantRow' =
            IF a = "grant" THEN "active"
            ELSE IF snapRow[a] = "active" THEN "revoked"
            ELSE grantRow
       /\ rowVer' = IF WritesRow(a) THEN rowVer + 1 ELSE rowVer
       /\ relPresent' = (a = "grant")
       /\ phase' = [phase EXCEPT ![a] = "done"]
       /\ UNCHANGED <<snapSession, snapRow, snapRowVer, tries>>

Next ==
  \E a \in Actors : Open(a) \/ Commit(a)

Spec == Init /\ [][Next]_vars /\ WF_vars(Next)

GrantRelationshipConsistent ==
  (grantRow = "active") <=> relPresent

NoExhaustion ==
  \A a \in Actors : phase[a] # "failed"

AllFinish ==
  <>(\A a \in Actors : phase[a] = "done")

====
