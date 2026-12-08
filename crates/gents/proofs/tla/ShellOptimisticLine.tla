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
(*    its own line last in the tab, shows the tab working and sends the    *)
(*    intent with the tab's session, none while the tab is new; a new tab  *)
(*    takes no other message until `Started` binds its session or the send *)
(*    is refused. Its deadline fails a pending message, and the tab stops  *)
(*    working unless a message is pending or a turn runs (Lean `working`). *)
(*    Retry resends the same identity, except on a tab still starting,     *)
(*    whose first send the source has yet to take: there it only waits    *)
(*    again. Discard removes a failed line. It applies the source's        *)
(*    updates one at a time: `Started` binds the tab's session once, the   *)
(*    reply (`Turn`, or `StartFailed` naming the request) sets the status  *)
(*    (Lean `ClientOptimisticSend.step`) and the turn the tab follows, a   *)
(*    published row lands by identity (`land`), and `Opened` replaces the  *)
(*    lines (`reopen`); a failed message whose row it sees is confirmed    *)
(*    (`observe`).                                                         *)
(*  - Source (`gents-cli`): takes one intent at a time, starting a new     *)
(*    session told as `Started` for an intent with none. The runtime's     *)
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
(*  `DropOnSwitch` (the tab comes back without its sends),                 *)
(*  `RetryUnbound` (Retry on a starting tab sends again with no session),  *)
(*  `KeepWorking` (the deadline leaves the tab working).                   *)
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
  KeepOnSwitch,  \* the tab comes back with its sends
  RetryUnbound,  \* Retry on a starting tab sends again with no session
  KeepWorking    \* the deadline leaves the tab working

VARIABLES
  status,     \* per message: "none" | "pending" | "confirmed" | "failed" | "discarded"
  attempt,    \* per message: the identity is <<m, attempt[m]>>
  retries,    \* per message: Retries so far
  lines,      \* the tab: [kind |-> "own" | "row", id |-> identity], in order
  wire,       \* intents sent to the source, oldest first: an identity and a session
  turns,      \* identities the runtime holds
  published,  \* identities whose row the runtime published, in order
  updates,    \* what the source told the app, oldest first
  reopened,   \* reads of the session so far
  switched,   \* switches so far
  bound,      \* the tab's session, 0 until `Started` binds one
  starting,   \* the tab sent with no session and has heard neither `Started` nor a refusal
  sessions,   \* sessions the source started
  following,  \* the tab shows its agent working
  turn        \* the identity whose turn the tab follows, or NoTurn

vars == <<status, attempt, retries, lines, wire, turns, published, updates, reopened, switched,
          bound, starting, sessions, following, turn>>

tab == <<bound, starting, sessions, following, turn>>

Statuses == {"none", "pending", "confirmed", "failed", "discarded"}

Range(s) == {s[i] : i \in DOMAIN s}

Id(m) == <<m, attempt[m]>>

NoTurn == <<>>

\* An intent for identity `id` on the tab's session.
Intent(id) == [id |-> id, session |-> bound]

\* Lean `working`: a message is pending or the tab follows a turn.
Working(t, st) == t # NoTurn \/ \E n \in Msgs : st[n] = "pending"

\* The source takes intent `e`: an intent with no session starts the next one, told first.
Started(e) == IF e.session = 0 THEN <<[kind |-> "started", session |-> sessions + 1]>> ELSE <<>>
Sessions(e) == IF e.session = 0 THEN sessions + 1 ELSE sessions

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
  /\ bound = 0
  /\ starting = FALSE
  /\ sessions = 0
  /\ following = FALSE
  /\ turn = NoTurn

Enter(m) ==
  /\ status[m] = "none"
  /\ ~starting
  /\ status' = [status EXCEPT ![m] = "pending"]
  /\ lines' = Append(lines, Own(Id(m)))
  /\ wire' = Append(wire, Intent(Id(m)))
  /\ starting' = (bound = 0)
  /\ following' = TRUE
  /\ UNCHANGED <<attempt, retries, turns, published, updates, reopened, switched,
                 bound, sessions, turn>>

Deadline(m) ==
  /\ status[m] = "pending"
  /\ status' = [status EXCEPT ![m] = "failed"]
  /\ following' = (following /\ (KeepWorking \/ Working(turn, status')))
  /\ UNCHANGED <<attempt, retries, lines, wire, turns, published, updates, reopened, switched,
                 bound, starting, sessions, turn>>

\* Offered on the failed message's own line (Lean `ownLine`).
Retry(m) ==
  /\ status[m] = "failed" /\ retries[m] < MaxRetries
  /\ \E i \in 1..Len(lines) : lines[i] = Own(Id(m))
  /\ LET next == IF FreshRetry THEN attempt[m] + 1 ELSE attempt[m]
         id == <<m, next>>
         resend == ~starting \/ RetryUnbound
     IN /\ attempt' = [attempt EXCEPT ![m] = next]
        /\ lines' = [i \in 1..Len(lines) |->
                       IF lines[i] = Own(Id(m)) THEN Own(id) ELSE lines[i]]
        /\ wire' = IF resend THEN Append(wire, Intent(id)) ELSE wire
        /\ starting' = IF resend THEN bound = 0 ELSE starting
  /\ status' = [status EXCEPT ![m] = "pending"]
  /\ retries' = [retries EXCEPT ![m] = @ + 1]
  /\ following' = TRUE
  /\ UNCHANGED <<turns, published, updates, reopened, switched, bound, sessions, turn>>

Discard(m) ==
  /\ status[m] = "failed"
  /\ \E i \in 1..Len(lines) : lines[i] = Own(Id(m))
  /\ status' = [status EXCEPT ![m] = "discarded"]
  /\ lines' = Without(lines, m)
  /\ UNCHANGED <<attempt, retries, wire, turns, published, updates, reopened, switched,
                 bound, starting, sessions, following, turn>>

Commit ==
  /\ wire # <<>>
  /\ turns' = turns \cup {Head(wire).id}
  /\ updates' = updates \o Started(Head(wire)) \o <<[kind |-> "turn", id |-> Head(wire).id]>>
  /\ sessions' = Sessions(Head(wire))
  /\ wire' = Tail(wire)
  /\ UNCHANGED <<status, attempt, retries, lines, published, reopened, switched,
                 bound, starting, following, turn>>

LoseReply ==
  /\ wire # <<>>
  /\ turns' = turns \cup {Head(wire).id}
  /\ updates' = updates \o Started(Head(wire)) \o <<[kind |-> "failed", id |-> Head(wire).id]>>
  /\ sessions' = Sessions(Head(wire))
  /\ wire' = Tail(wire)
  /\ UNCHANGED <<status, attempt, retries, lines, published, reopened, switched,
                 bound, starting, following, turn>>

Drop ==
  /\ wire # <<>>
  /\ updates' = updates \o Started(Head(wire)) \o <<[kind |-> "failed", id |-> Head(wire).id]>>
  /\ sessions' = Sessions(Head(wire))
  /\ wire' = Tail(wire)
  /\ UNCHANGED <<status, attempt, retries, lines, turns, published, reopened, switched,
                 bound, starting, following, turn>>

Publish ==
  \E id \in turns \ Range(published) :
    /\ published' = Append(published, id)
    /\ updates' = Append(updates, [kind |-> "row", id |-> id])
    /\ UNCHANGED <<status, attempt, retries, lines, wire, turns, reopened, switched>>
    /\ UNCHANGED tab

ReadAgain ==
  /\ reopened < Reopens
  /\ updates' = Append(updates, [kind |-> "opened", rows |-> published])
  /\ reopened' = reopened + 1
  /\ UNCHANGED <<status, attempt, retries, lines, wire, turns, published, switched>>
  /\ UNCHANGED tab

Apply ==
  /\ updates # <<>>
  /\ LET u == Head(updates)
     IN CASE u.kind = "started" ->
               /\ bound' = IF bound = 0 THEN u.session ELSE bound
               /\ starting' = FALSE
               /\ UNCHANGED <<status, lines, following, turn>>
          [] u.kind = "turn" ->
               LET m == u.id[1] IN
               /\ status' = [status EXCEPT ![m] = Replied(@, TRUE)]
               /\ lines' = IF DropAtReply THEN Without(lines, m) ELSE lines
               /\ turn' = u.id
               /\ UNCHANGED <<bound, starting, following>>
          [] u.kind = "failed" ->
               /\ status' = [status EXCEPT ![u.id[1]] = Replied(@, FALSE)]
               /\ starting' = FALSE
               /\ following' = FALSE
               /\ UNCHANGED <<lines, bound, turn>>
          [] u.kind = "row" ->
               /\ status' = [status EXCEPT ![u.id[1]] = Observed(@)]
               /\ lines' = Land(lines, Row(u.id))
               /\ UNCHANGED <<bound, starting, following, turn>>
          [] u.kind = "opened" ->
               /\ status' = [m \in Msgs |->
                               IF \E id \in Range(u.rows) : id[1] = m
                                 THEN Observed(status[m]) ELSE status[m]]
               /\ lines' = Reopen(u.rows, lines)
               /\ UNCHANGED <<bound, starting, following, turn>>
  /\ updates' = Tail(updates)
  /\ UNCHANGED <<attempt, retries, wire, turns, published, reopened, switched, sessions>>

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
  /\ starting' = FALSE
  /\ following' = FALSE
  /\ turn' = NoTurn
  /\ UNCHANGED <<attempt, retries, lines, turns, published, reopened, bound, sessions>>

Next ==
  \/ \E m \in Msgs : Enter(m) \/ Deadline(m) \/ Retry(m) \/ Discard(m)
  \/ Commit \/ LoseReply \/ Drop \/ Publish \/ ReadAgain \/ Switch \/ Apply

Spec == Init /\ [][Next]_vars

TypeOK ==
  /\ status \in [Msgs -> Statuses]
  /\ retries \in [Msgs -> 0..MaxRetries]
  /\ reopened \in 0..Reopens
  /\ switched \in 0..Switches
  /\ bound \in Nat /\ sessions \in Nat
  /\ starting \in BOOLEAN /\ following \in BOOLEAN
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

\* The tab never starts a second session: every send of its messages goes to one.
OneSession == sessions <= 1

\* The tab shows its agent working only while a message is pending or a turn runs, never for a
\* message its deadline failed.
WorkingIsJustified == following => Working(turn, status)
====
