---- MODULE ShellOptimisticLine ----
\* lean: none
\* crates: gents-shell, gents-cli
\* models: ClientOptimisticSend.step, ClientOptimisticSend.ownLine, ClientOptimisticSend.land, ClientOptimisticSend.reopen
(***************************************************************************)
(* The terminal shell's own line for a message it sends, from the key to  *)
(* the session's row that takes its place.                                *)
(*                                                                          *)
(* Actors and their atomic steps:                                          *)
(*  - App (`gents-shell`): at enter it picks the request identity, draws   *)
(*    its own line last in the tab and sends the intent; its deadline      *)
(*    fails a pending message; Retry resends the same identity and         *)
(*    Discard removes a failed line. It applies the source's updates one   *)
(*    at a time: the reply (`Turn`, or `StartFailed` naming the request)   *)
(*    sets the status (Lean `ClientOptimisticSend.step`), a published row  *)
(*    lands by identity (`land`), and `Opened` replaces the lines          *)
(*    (`reopen`); a failed message whose row it sees is confirmed          *)
(*    (`observe`).                                                         *)
(*  - Source (`gents-cli`): takes one intent at a time. The runtime's      *)
(*    create is idempotent on the identity: it commits and replies, or     *)
(*    commits and the reply is lost, or the create is dropped or refused.  *)
(*  - Runtime: publishes a held request's message when its turn starts,   *)
(*    in any order; the source's chat read tells its row.                  *)
(*  - The person reads the session again, which tells `Opened` with the   *)
(*    rows published so far, or switches to another node and back         *)
(*    (`App::switch_to`): the old node's source stops once its updates are *)
(*    applied, losing any intent it had not taken, the tab comes back with *)
(*    its lines and sends, and the new source tells `Opened`.             *)
(*                                                                          *)
(* Every message has equal text, so matching by text is distinguishable   *)
(* from matching by identity.                                              *)
(*                                                                          *)
(* GREEN `MCShellOptimisticLine`. RED, one per safeguard:                  *)
(*  `MatchText` (a row lands on the first own line of equal text),         *)
(*  `DropAtReply` (the reply removes the own line),                        *)
(*  `FreshRetry` (Retry sends under a new identity),                       *)
(*  `DropOnReopen` (`Opened` keeps only the rows),                         *)
(*  `DropOnSwitch` (the tab comes back without its sends).                 *)
(***************************************************************************)
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS
  Msgs,          \* the messages the person sends
  MaxRetries,    \* Retries per message
  Reopens,       \* times the person reads the session again
  MatchText,     \* a row replaces the first own line of equal text
  DropAtReply,   \* the reply removes the own line
  FreshRetry,    \* Retry picks a new identity
  KeepOnReopen,  \* `Opened` keeps the own lines its rows do not hold
  Switches,      \* times the person switches to another node and back
  KeepOnSwitch   \* the tab comes back with its sends

VARIABLES
  status,     \* per message: "none" | "pending" | "confirmed" | "failed" | "discarded"
  attempt,    \* per message: the identity is <<m, attempt[m]>>
  retries,    \* per message: Retries so far
  lines,      \* the tab: [kind |-> "own" | "row", id |-> identity], in order
  wire,       \* identities sent to the source, oldest first
  turns,      \* identities the runtime holds
  published,  \* identities whose row the runtime published, in order
  updates,    \* what the source told the app, oldest first
  reopened,   \* reads of the session so far
  switched    \* switches so far

vars == <<status, attempt, retries, lines, wire, turns, published, updates, reopened, switched>>

Statuses == {"none", "pending", "confirmed", "failed", "discarded"}

Range(s) == {s[i] : i \in DOMAIN s}

Id(m) == <<m, attempt[m]>>

Own(id) == [kind |-> "own", id |-> id]
Row(id) == [kind |-> "row", id |-> id]

\* The line takes the place of `shown`: the same identity, or with `MatchText`
\* any own line, every text being equal.
Matches(shown, line) ==
  \/ shown.id = line.id
  \/ MatchText /\ shown.kind = "own"

\* How many own lines end the transcript.
Waiting(ls) ==
  LET last(n) == \A i \in (Len(ls) - n + 1)..Len(ls) : ls[i].kind = "own"
  IN CHOOSE n \in 0..Len(ls) : last(n) /\ (n = Len(ls) \/ ~last(n + 1))

\* Lean `land`: in place of the first matching line, else before the own lines
\* that end the transcript.
Land(ls, line) ==
  IF \E i \in 1..Len(ls) : Matches(ls[i], line)
    THEN LET at == CHOOSE i \in 1..Len(ls) :
                     Matches(ls[i], line) /\ \A j \in 1..(i - 1) : ~Matches(ls[j], line)
         IN [ls EXCEPT ![at] = line]
    ELSE LET before == Len(ls) - Waiting(ls)
         IN SubSeq(ls, 1, before) \o <<line>> \o SubSeq(ls, before + 1, Len(ls))

RowLines(rows) == [i \in 1..Len(rows) |-> Row(rows[i])]

\* Lean `reopen`.
Reopen(rows, ls) ==
  RowLines(rows) \o
    IF KeepOnReopen
      THEN SelectSeq(ls, LAMBDA l : l.kind = "own" /\ l.id \notin Range(rows))
      ELSE <<>>

Without(ls, m) == SelectSeq(ls, LAMBDA l : ~(l.kind = "own" /\ l.id[1] = m))

\* Lean `onReply`.
Replied(s, ok) ==
  IF ok THEN IF s = "discarded" THEN s ELSE "confirmed"
  ELSE IF s = "pending" THEN "failed" ELSE s

\* Lean `onObserve`.
Observed(s) == IF s = "failed" THEN "confirmed" ELSE s

Init ==
  /\ status = [m \in Msgs |-> "none"]
  /\ attempt = [m \in Msgs |-> 0]
  /\ retries = [m \in Msgs |-> 0]
  /\ lines = <<>>
  /\ wire = <<>>
  /\ turns = {}
  /\ published = <<>>
  /\ updates = <<>>
  /\ reopened = 0
  /\ switched = 0

Enter(m) ==
  /\ status[m] = "none"
  /\ status' = [status EXCEPT ![m] = "pending"]
  /\ lines' = Append(lines, Own(Id(m)))
  /\ wire' = Append(wire, Id(m))
  /\ UNCHANGED <<attempt, retries, turns, published, updates, reopened, switched>>

Deadline(m) ==
  /\ status[m] = "pending"
  /\ status' = [status EXCEPT ![m] = "failed"]
  /\ UNCHANGED <<attempt, retries, lines, wire, turns, published, updates, reopened, switched>>

\* Offered on the failed message's own line (Lean `ownLine`).
Retry(m) ==
  /\ status[m] = "failed" /\ retries[m] < MaxRetries
  /\ \E i \in 1..Len(lines) : lines[i] = Own(Id(m))
  /\ LET next == IF FreshRetry THEN attempt[m] + 1 ELSE attempt[m]
         id == <<m, next>>
     IN /\ attempt' = [attempt EXCEPT ![m] = next]
        /\ lines' = [i \in 1..Len(lines) |->
                       IF lines[i] = Own(Id(m)) THEN Own(id) ELSE lines[i]]
        /\ wire' = Append(wire, id)
  /\ status' = [status EXCEPT ![m] = "pending"]
  /\ retries' = [retries EXCEPT ![m] = @ + 1]
  /\ UNCHANGED <<turns, published, updates, reopened, switched>>

Discard(m) ==
  /\ status[m] = "failed"
  /\ \E i \in 1..Len(lines) : lines[i] = Own(Id(m))
  /\ status' = [status EXCEPT ![m] = "discarded"]
  /\ lines' = Without(lines, m)
  /\ UNCHANGED <<attempt, retries, wire, turns, published, updates, reopened, switched>>

Commit ==
  /\ wire # <<>>
  /\ turns' = turns \cup {Head(wire)}
  /\ updates' = Append(updates, [kind |-> "turn", id |-> Head(wire)])
  /\ wire' = Tail(wire)
  /\ UNCHANGED <<status, attempt, retries, lines, published, reopened, switched>>

LoseReply ==
  /\ wire # <<>>
  /\ turns' = turns \cup {Head(wire)}
  /\ updates' = Append(updates, [kind |-> "failed", id |-> Head(wire)])
  /\ wire' = Tail(wire)
  /\ UNCHANGED <<status, attempt, retries, lines, published, reopened, switched>>

Drop ==
  /\ wire # <<>>
  /\ updates' = Append(updates, [kind |-> "failed", id |-> Head(wire)])
  /\ wire' = Tail(wire)
  /\ UNCHANGED <<status, attempt, retries, lines, turns, published, reopened, switched>>

Publish ==
  \E id \in turns \ Range(published) :
    /\ published' = Append(published, id)
    /\ updates' = Append(updates, [kind |-> "row", id |-> id])
    /\ UNCHANGED <<status, attempt, retries, lines, wire, turns, reopened, switched>>

ReadAgain ==
  /\ reopened < Reopens
  /\ updates' = Append(updates, [kind |-> "opened", rows |-> published])
  /\ reopened' = reopened + 1
  /\ UNCHANGED <<status, attempt, retries, lines, wire, turns, published, switched>>

Apply ==
  /\ updates # <<>>
  /\ LET u == Head(updates)
     IN CASE u.kind = "turn" ->
               LET m == u.id[1] IN
               /\ status' = [status EXCEPT ![m] = Replied(@, TRUE)]
               /\ lines' = IF DropAtReply THEN Without(lines, m) ELSE lines
          [] u.kind = "failed" ->
               /\ status' = [status EXCEPT ![u.id[1]] = Replied(@, FALSE)]
               /\ UNCHANGED lines
          [] u.kind = "row" ->
               /\ status' = [status EXCEPT ![u.id[1]] = Observed(@)]
               /\ lines' = Land(lines, Row(u.id))
          [] u.kind = "opened" ->
               /\ status' = [m \in Msgs |->
                               IF \E id \in Range(u.rows) : id[1] = m
                                 THEN Observed(status[m]) ELSE status[m]]
               /\ lines' = Reopen(u.rows, lines)
  /\ updates' = Tail(updates)
  /\ UNCHANGED <<attempt, retries, wire, turns, published, reopened, switched>>

\* Without `KeepOnSwitch` the tab comes back holding no send: each own line stays drawn, but
\* no deadline, Retry or Discard acts on it.
Switch ==
  /\ switched < Switches
  /\ updates = <<>>
  /\ switched' = switched + 1
  /\ wire' = <<>>
  /\ updates' = <<[kind |-> "opened", rows |-> published]>>
  /\ status' = IF KeepOnSwitch THEN status
               ELSE [m \in Msgs |-> IF status[m] \in {"pending", "failed"} THEN "none"
                                                                         ELSE status[m]]
  /\ UNCHANGED <<attempt, retries, lines, turns, published, reopened>>

Next ==
  \/ \E m \in Msgs : Enter(m) \/ Deadline(m) \/ Retry(m) \/ Discard(m)
  \/ Commit \/ LoseReply \/ Drop \/ Publish \/ ReadAgain \/ Switch \/ Apply

Spec == Init /\ [][Next]_vars

TypeOK ==
  /\ status \in [Msgs -> Statuses]
  /\ retries \in [Msgs -> 0..MaxRetries]
  /\ reopened \in 0..Reopens
  /\ switched \in 0..Switches
  /\ \A i \in 1..Len(lines) : lines[i].kind \in {"own", "row"}

LinesOf(m) == {i \in 1..Len(lines) : lines[i].id[1] = m}

\* Never two lines for one message: no duplicate, whatever the texts.
OneLinePerMessage == \A m \in Msgs : Cardinality(LinesOf(m)) <= 1

\* A message that is pending, confirmed or failed always has its line.
NoVanishedLine ==
  \A m \in Msgs : status[m] \in {"pending", "confirmed", "failed"} => LinesOf(m) # {}

\* The runtime holds at most one request per message.
AtMostOneTurn == \A m \in Msgs : Cardinality({id \in turns : id[1] = m}) <= 1

\* Every own line is a message the tab holds: a pending one its deadline fails, a failed one
\* Retry and Discard act on, or a confirmed one whose row lands.
OwnLinesAreHeld ==
  \A i \in 1..Len(lines) :
    lines[i].kind = "own" => status[lines[i].id[1]] \in {"pending", "confirmed", "failed"}
====
