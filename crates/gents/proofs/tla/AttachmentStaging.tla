---- MODULE AttachmentStaging ----
\* lean: AttachmentStaging.decide, TransactionReplay.disposition
\* crates: gents-session, gents-store, gents-desktop-bridge
\* models: TransactionFence.a_unique_index_fences_twin_arrivals, SessionFork.copyPrefix
\* One file attached in one session by two sends at once, named by a writer that
\* brings no bytes, copied by a fork and sent again by an app that restarted.
\*
\* A signed request names the file by digest. The transaction that publishes the
\* request also settles the file: it reads whether the session holds the digest
\* and takes `AttachmentStaging.decide`. `Open` is that read and `Land` the
\* commit of the request with the file it creates, so a message and its file
\* become visible together.
\*
\* Store premise (Lean `TransactionFence.a_unique_index_fences_twin_arrivals`):
\* the unique index on the session and the digest aborts a create whose key
\* another transaction committed since the read. The User's signed transaction is
\* then rebuilt (Lean `TransactionReplay.disposition`) and reads the file as held.
\* One send meets this at most once, because a file stays.
\*
\* Premise: nothing deletes a session's documents, so a file once read as held is
\* held at the commit.
\*
\* `first` and `twin` are sends an app saved with their bytes. The app may stop
\* before the runtime commits (`Restart`) or after it, before the reply arrives
\* (`LandUnheard`); it then sends the saved request again, and the runtime
\* answers an identity it holds without writing. `bare` is a writer that brings a
\* reference alone: a retry, a steered message or a path that lost the bytes.
\*
\* A fork reads the messages it keeps and their file in one snapshot and commits
\* the copies in a new session.
\*
\* REDs: without `Rebuild` a lost race is not retried; without `KeepBytes` the
\* saved send keeps only its references; without `Refuses` a reference with no
\* file is accepted; without `ForkCopiesFile` the fork copies the messages alone.
EXTENDS Naturals, LeanDecision_AttachmentStaging, LeanDecision_TransactionReplay

CONSTANTS Rebuild, KeepBytes, Refuses, ForkCopiesFile,
          MaxRestarts  \* app restarts in one behavior

ASSUME /\ Rebuild \in BOOLEAN
       /\ KeepBytes \in BOOLEAN
       /\ Refuses \in BOOLEAN
       /\ ForkCopiesFile \in BOOLEAN
       /\ MaxRestarts \in Nat

Senders == {"first", "twin"}
Writers == Senders \cup {"bare"}

VARIABLES
  client,    \* what each writer knows of its request
  bytes,     \* the writer still has the file's bytes
  txn,       \* its open transaction, by what it read: "none" | "absent" | "held"
  rows,      \* writers whose request the session holds
  stored,    \* the session holds the file
  snapshot,  \* what the fork read: its messages and whether their file was held
  child,     \* what the forked session holds, in the same terms
  restarts

vars == <<client, bytes, txn, rows, stored, snapshot, child, restarts>>

Nothing == [rows |-> {}, stored |-> FALSE]

Init ==
  /\ client = [w \in Writers |-> "idle"]
  /\ bytes = [w \in Writers |-> w \in Senders]
  /\ txn = [w \in Writers |-> "none"]
  /\ rows = {}
  /\ stored = FALSE
  /\ snapshot = Nothing
  /\ child = Nothing
  /\ restarts = 0

Author(w) ==
  /\ client[w] = "idle"
  /\ client' = [client EXCEPT ![w] = "saved"]
  /\ UNCHANGED <<bytes, txn, rows, stored, snapshot, child, restarts>>

\* The runtime answers a request it holds, and reads the file for a new one.
Open(w) ==
  /\ client[w] = "saved"
  /\ txn[w] = "none"
  /\ IF w \in rows
       THEN client' = [client EXCEPT ![w] = "landed"] /\ UNCHANGED txn
       ELSE txn' = [txn EXCEPT ![w] = IF stored THEN "held" ELSE "absent"] /\ UNCHANGED client
  /\ UNCHANGED <<bytes, rows, stored, snapshot, child, restarts>>

Decision(w) == decide(txn[w] = "held", bytes[w])

\* The unique index refuses this commit.
Conflicts(w) == Decision(w) = "create" /\ stored

Publishes(w) ==
  /\ txn[w] # "none"
  /\ ~Conflicts(w)
  /\ Decision(w) # "refuse" \/ ~Refuses
  /\ rows' = rows \cup {w}
  /\ stored' = (stored \/ Decision(w) = "create")
  /\ txn' = [txn EXCEPT ![w] = "none"]

Land(w) ==
  /\ Publishes(w)
  /\ client' = [client EXCEPT ![w] = "landed"]
  /\ UNCHANGED <<bytes, snapshot, child, restarts>>

Rebuilt ==
  disposition(IF Rebuild THEN "signed_conflict_rebuild" ELSE "conflict_retry",
              "commit", "conflict", TRUE, TRUE, TRUE) = "retry"

LoseRace(w) ==
  /\ txn[w] # "none"
  /\ Conflicts(w)
  /\ IF Rebuilt
       THEN txn' = [txn EXCEPT ![w] = "held"] /\ UNCHANGED client
       ELSE /\ txn' = [txn EXCEPT ![w] = "none"]
            /\ client' = [client EXCEPT ![w] = "lost"]
  /\ UNCHANGED <<bytes, rows, stored, snapshot, child, restarts>>

Refuse(w) ==
  /\ txn[w] # "none"
  /\ Decision(w) = "refuse"
  /\ Refuses
  /\ txn' = [txn EXCEPT ![w] = "none"]
  /\ client' = [client EXCEPT ![w] = "refused"]
  /\ UNCHANGED <<bytes, rows, stored, snapshot, child, restarts>>

Reopened(w) ==
  /\ restarts < MaxRestarts
  /\ restarts' = restarts + 1
  /\ bytes' = [bytes EXCEPT ![w] = bytes[w] /\ KeepBytes]

\* The app stops before the runtime commits, and reads its saved send again.
Restart(w) ==
  /\ client[w] = "saved"
  /\ Reopened(w)
  /\ txn' = [txn EXCEPT ![w] = "none"]
  /\ UNCHANGED <<client, rows, stored, snapshot, child>>

\* The app stops after the commit and before the reply.
LandUnheard(w) ==
  /\ Publishes(w)
  /\ Reopened(w)
  /\ UNCHANGED <<client, snapshot, child>>

ForkRead ==
  /\ snapshot = Nothing
  /\ rows # {}
  /\ snapshot' = [rows |-> rows, stored |-> stored]
  /\ UNCHANGED <<client, bytes, txn, rows, stored, child, restarts>>

ForkCommit ==
  /\ snapshot # Nothing
  /\ child = Nothing
  /\ child' = [snapshot EXCEPT !.stored = snapshot.stored /\ ForkCopiesFile]
  /\ UNCHANGED <<client, bytes, txn, rows, stored, snapshot, restarts>>

Next ==
  \/ \E w \in Writers : Author(w)
  \/ \E w \in Writers : Open(w)
  \/ \E w \in Writers : Land(w)
  \/ \E w \in Writers : LoseRace(w)
  \/ \E w \in Writers : Refuse(w)
  \/ \E w \in Senders : Restart(w)
  \/ \E w \in Senders : LandUnheard(w)
  \/ ForkRead
  \/ ForkCommit

Spec ==
  /\ Init
  /\ [][Next]_vars
  /\ \A w \in Senders : WF_vars(Open(w)) /\ WF_vars(Land(w) \/ LoseRace(w) \/ Refuse(w))

TypeOK ==
  /\ client \in [Writers -> {"idle", "saved", "landed", "refused", "lost"}]
  /\ bytes \in [Writers -> BOOLEAN]
  /\ txn \in [Writers -> {"none", "absent", "held"}]
  /\ rows \subseteq Writers
  /\ stored \in BOOLEAN
  /\ snapshot \in [rows : SUBSET Writers, stored : BOOLEAN]
  /\ child \in [rows : SUBSET Writers, stored : BOOLEAN]
  /\ restarts \in 0..MaxRestarts

\* A session that holds a message holds the file the message names.
EveryReferenceHasItsFile ==
  /\ rows # {} => stored
  /\ child.rows # {} => child.stored

\* Two sends of one file never cost one of them.
NoSendLosesToItsTwin == \A w \in Senders : client[w] # "lost"

\* A saved send arrives, whatever restarts and twins come between.
SavedSendIsDelivered ==
  \A w \in Senders : (client[w] = "saved") ~> (client[w] = "landed")
====
