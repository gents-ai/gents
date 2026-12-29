---- MODULE SessionAccessConcurrency ----
\* lean: TransactionReplay.disposition
\* crates: gents-session, gents-store
\* Interleaving of concurrent `session.access.grant` (`grant_local`) and
\* `session.access.revoke` (`revoke_local`) transactions targeting the same
\* `(AgentSession, subject_did, role)`.
\*
\* Both transactions update two pieces of state: the `SessionAccessGrant`
\* projection row and the native ACP relationship on `AgentSession`. DefraDB
\* local ACP stages a relationship deletion only when the relationship existed
\* at the transaction's snapshot (`snapRel`).
\*
\* When `grant` observes an already-active `SessionAccessGrant` row
\* (`snapRow = "active"`), `grant_in_txn` skips writing `SessionAccessGrant` and
\* executes `add_actor_relationship`. If a concurrent `revoke` observes that
\* active grant (`snapRow = "active"`, `snapRel = TRUE`) and commits first
\* (`grantRow = "revoked"`, `relPresent = FALSE`):
\*   - `FenceSession = TRUE` (production): both `grant` and `revoke` write
\*     `AgentSession.observation` (`touch_session_in_txn`,
\*     `TransactionFence.commonWrite`). DefraDB MVCC aborts the second writer at
\*     commit, `TransactionReplay.disposition` retries it on a fresh snapshot,
\*     and `SessionAccessGrant` stays consistent with the native ACP relation.
\*   - `FenceSession = FALSE` (unfenced): `grant` has no document write
\*     conflicting with `revoke`'s `SessionAccessGrant` update, commits its ACP
\*     tuple addition, and leaves `grantRow = "revoked"` with a live ACP
\*     relationship (`relPresent = TRUE`).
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
  snapRel,      \* native ACP relationship observed by actor's open attempt
  snapRowVer,   \* SessionAccessGrant version observed by actor's open attempt
  tries         \* attempts spent by each actor

vars == <<sessionVer, grantRow, rowVer, relPresent, phase, snapSession, snapRow, snapRel, snapRowVer, tries>>

TypeOK ==
  /\ sessionVer \in Nat
  /\ grantRow \in RowStates
  /\ rowVer \in Nat
  /\ relPresent \in BOOLEAN
  /\ phase \in [Actors -> Phases]
  /\ snapSession \in [Actors -> Nat]
  /\ snapRow \in [Actors -> RowStates]
  /\ snapRel \in [Actors -> BOOLEAN]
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
  /\ \/ (grantRow = "none" /\ relPresent = FALSE)
     \/ (grantRow = "active" /\ relPresent = TRUE)
     \/ (grantRow = "revoked" /\ relPresent = FALSE)
  /\ rowVer = 0
  /\ phase = [a \in Actors |-> "idle"]
  /\ snapSession = [a \in Actors |-> 0]
  /\ snapRow = [a \in Actors |-> grantRow]
  /\ snapRel = [a \in Actors |-> relPresent]
  /\ snapRowVer = [a \in Actors |-> 0]
  /\ tries = [a \in Actors |-> 0]

Open(a) ==
  /\ phase[a] \in {"idle", "retry"}
  /\ tries[a] < MaxAttempts
  /\ phase' = [phase EXCEPT ![a] = "open"]
  /\ snapSession' = [snapSession EXCEPT ![a] = sessionVer]
  /\ snapRow' = [snapRow EXCEPT ![a] = grantRow]
  /\ snapRel' = [snapRel EXCEPT ![a] = relPresent]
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
         /\ UNCHANGED <<sessionVer, grantRow, rowVer, relPresent, snapSession, snapRow, snapRel, snapRowVer, tries>>
     ELSE
       /\ sessionVer' = IF FenceSession THEN sessionVer + 1 ELSE sessionVer
       /\ grantRow' =
            IF a = "grant" THEN
              IF snapRow[a] # "active" THEN "active" ELSE grantRow
            ELSE IF snapRow[a] = "active" THEN "revoked"
            ELSE grantRow
       /\ rowVer' = IF WritesRow(a) THEN rowVer + 1 ELSE rowVer
       /\ relPresent' =
            IF a = "grant" THEN TRUE
            ELSE IF snapRel[a] THEN FALSE
            ELSE relPresent
       /\ phase' = [phase EXCEPT ![a] = "done"]
       /\ UNCHANGED <<snapSession, snapRow, snapRel, snapRowVer, tries>>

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
