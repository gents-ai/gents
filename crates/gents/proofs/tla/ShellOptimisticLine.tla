---- MODULE ShellOptimisticLine ----
\* lean: none
\* crates: gents-shell, gents-cli
\* models: ClientOptimisticSend.onReply, ClientOptimisticSend.onObserve, ClientOptimisticSend.ownLine, ClientOptimisticSend.inStrip, ClientOptimisticSend.working, ClientOptimisticSend.replyOf, ClientOptimisticSend.followsTurn, ClientOptimisticSend.land, ClientOptimisticSend.reopen, ClientOptimisticSend.endOwn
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
(*    reply (`Turn`, `Accepted`, or `StartFailed` naming the request) sets *)
(*    the status (Lean `onReply`); `Accepted` keeps the tab working only   *)
(*    while a reason remains (Lean `working`), and a `Turn` sets the turn  *)
(*    the tab follows, working when the turn is its own (Lean              *)
(*    `followsTurn`: it answers a send, or starts a message whose reply    *)
(*    was `Accepted`). A published row lands by identity (`land`), and     *)
(*    `Opened` replaces the lines (`reopen`); a failed message whose row   *)
(*    it sees is confirmed (`observe`). `Ended` marks the line of a        *)
(*    request ended unclaimed (Lean `ownLine`) and makes it no own line    *)
(*    (`endOwn`): no reply or Retry changes it, later lines land after it, *)
(*    a reopen drops it. A message the last told queue lists, or a failed  *)
(*    one, is a strip row and its own line draws nothing (Lean `inStrip`,  *)
(*    `ownLine`); Retry and Discard are offered on that row. A queue that  *)
(*    lists a failed message confirms it (`observe`).                      *)
(*  - Source (`gents-cli`): takes one intent at a time, starting a new     *)
(*    session told as `Started` for an intent with none. The runtime's     *)
(*    create is idempotent on the identity: it commits and replies, or     *)
(*    commits and the reply is lost, or the create is dropped or refused.  *)
(*    The reply is `Accepted` for a message the send queued after a       *)
(*    running request, unless it is the turn the source follows, else      *)
(*    `Turn` (Lean `replyOf`). A reread tells the turn of an accepted      *)
(*    message once it starts and the source follows no other.              *)
(*  - Runtime: runs one turn per session, holding a message created while *)
(*    a turn runs or messages wait behind them, in order; the send records *)
(*    the request it queued after only when one runs                       *)
(*    (`queued_after_request_id`). A turn ends once its message is         *)
(*    published or its request ended, and then the first held one starts. *)
(*    It publishes a started request's message, in any order; the source's *)
(*    chat read tells its row. It may instead end a held request before    *)
(*    claiming it, which publishes nothing under its own request (a folded *)
(*    request's text is the head's row).                                   *)
(*    The source reads the requests it sent again with each reread and    *)
(*    tells `Ended` for one ended unclaimed, and tells the requests it     *)
(*    holds behind the running turn as the session's queue when they      *)
(*    changed since it last told them.                                     *)
(*  - The person reads the session again, which tells `Opened` with the   *)
(*    rows published so far, or switches to another node and back         *)
(*    (`App::switch_to`): the old node's source stops once its updates are *)
(*    applied, losing any intent it had not taken, the tab comes back with *)
(*    its lines and sends, tells the new source the requests of its own    *)
(*    lines to read (`Intent::Watch`), and the new source tells `Opened`.  *)
(*                                                                          *)
(* Every message has equal text, so matching by text is distinguishable   *)
(* from matching by identity.                                              *)
(*                                                                          *)
(* GREEN `MCShellOptimisticLine`. RED, one per safeguard:                  *)
(*  `MatchText` (a row lands on the first own line of equal text),         *)
(*  `DropAtReply` (the reply removes the own line),                        *)
(*  `FreshRetry` (Retry sends under a new identity),                       *)
(*  `DropOnReopen` (`Opened` keeps only the rows),                         *)
(*  `DropOnSwitch` (the tab comes back without its send records),         *)
(*  `RetryUnbound` (Retry on a starting tab sends again with no session),  *)
(*  `KeepWorking` (the deadline leaves the tab working),                   *)
(*  `LateReplyIdle` (a reply after the deadline leaves the tab idle),      *)
(*  `ClearOnRefusal` (a refusal stops the tab working under a turn),       *)
(*  `ClearAtTurnEnd` (a turn's end stops the tab working, sends pending),  *)
(*  `KeepEnded` (the line of a request ended unclaimed still looks sent),  *)
(*  `ForgetOnSwitch` (the new source never reads the tab's sent requests), *)
(*  `TurnAtQueuedReply` (a held message's reply is its turn),              *)
(*  `KeepOnAccepted` (an `Accepted` reply leaves an idle tab working),     *)
(*  `IdleQueuedTurn` (an accepted message's turn is not the tab's own),    *)
(*  `DropWhenListed` (a listed message's own line is removed, not hidden), *)
(*  `FailedOffStrip` (the strip shows no failed message).                  *)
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
  KeepOnSwitch,  \* the tab comes back with its send records
  RetryUnbound,  \* Retry on a starting tab sends again with no session
  KeepWorking,   \* the deadline leaves the tab working
  FollowTurn,    \* the reply to each send shows the tab working
  KeepOnRefusal, \* a refusal leaves the tab working while another reason remains
  ClearAtTurnEnd, \* a turn's end stops the tab working whatever else remains
  MarkEnded,     \* the app marks a line whose request ended unclaimed
  WatchOnSwitch, \* the tab tells the new source the requests of its own lines
  TurnAtQueuedReply, \* the reply to a message held behind a running turn is its turn
  KeepOnAccepted, \* an `Accepted` reply leaves the tab working whatever remains
  FollowAccepted, \* the turn of a message whose reply was `Accepted` shows the tab working
  DropWhenListed, \* a queue that lists a message removes its own line instead of hiding it
  FailedOffStrip \* the strip shows no failed message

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
  turn,       \* the identity whose turn the tab follows, or NoTurn
  ended,      \* identities whose request the runtime ended before claiming it
  unended,    \* identities whose end the source reads
  records,    \* messages whose send the app holds (`App::sent`)
  told,       \* the identity whose turn the source told last and not ended, or NoTurn
  behind,     \* identities the runtime holds behind the running turn, in the order it runs them
  queued,     \* identities the send queued after an active request (its receipt says so)
  accepted,   \* identities whose reply the app took as `Accepted` (`App::accepted`)
  listing     \* identities the queue the app was last told lists (`Tab::queued`)

vars == <<status, attempt, retries, lines, wire, turns, published, updates, reopened, switched,
          bound, starting, sessions, following, turn, ended, unended, records, told, behind,
          queued, accepted, listing>>

tab == <<bound, starting, sessions, following, turn>>

Statuses == {"none", "pending", "confirmed", "failed", "discarded", "ended"}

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
\* Lean `endOwn`: no longer an own line, so later lines land after it and a reopen drops it.
Ended(id) == [kind |-> "ended", id |-> id]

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

\* The queue the app was last told lists a request of message `m`.
Listed(m) == \E id \in listing : id[1] = m

\* Lean `inStrip`: a message no row or ended line stands for, listed or failed, is a strip row.
InStrip(m) ==
  /\ \A i \in 1..Len(lines) : lines[i].id[1] = m => lines[i].kind = "own"
  /\ Listed(m) \/ (status[m] = "failed" /\ ~FailedOffStrip)

\* Lean `ownLine` of an own line: drawn unless its message is in the strip (listed or failed).
OwnDrawn(m) == ~Listed(m) /\ status[m] \notin {"failed", "discarded"}

\* Lean `onReply`.
Replied(s, ok) ==
  IF s = "ended" THEN s
  ELSE IF ok THEN IF s = "discarded" THEN s ELSE "confirmed"
  ELSE IF s = "pending" THEN "failed" ELSE s

\* Lean `onObserve`.
Observed(s) == IF s = "failed" THEN "confirmed" ELSE s

\* A request whose turn ended: its message is published or the request ended.
Done(id) == id \in Range(published) \cup ended

\* The requests whose turn runs: started and not done. At most one (`OneRunningTurn`).
Running == turns \ (Range(behind) \cup {id \in turns : Done(id)})

\* The runtime holds a new request `id` behind the turn it runs or the messages it holds.
HeldBehind(id) == id \notin turns /\ (Running # {} \/ behind # <<>>)

\* The runtime holds `id` (`Commit`, `LoseReply`): it runs it, holds it, or already holds it.
\* The send records the request it queued after only when that request was claimed or running
\* (`queue_user_message_input` reads `RequestLifecycleState::unsettled_execution`).
Hold(id) ==
  /\ turns' = turns \cup {id}
  /\ behind' = IF HeldBehind(id) THEN Append(behind, id) ELSE behind
  /\ queued' = IF id \notin turns /\ Running # {} THEN queued \cup {id} ELSE queued

\* Lean `replyOf`, on what the runtime holds once it holds `id` and the turn the source follows.
ReplyOf(id) ==
  IF told # id /\ id \in queued' /\ ~TurnAtQueuedReply THEN "accepted" ELSE "turn"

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
  /\ ended = {}
  /\ unended = {}
  /\ records = {}
  /\ told = NoTurn
  /\ behind = <<>>
  /\ queued = {}
  /\ accepted = {}
  /\ listing = {}

Enter(m) ==
  /\ UNCHANGED listing
  /\ status[m] = "none"
  /\ ~starting
  /\ status' = [status EXCEPT ![m] = "pending"]
  /\ lines' = Append(lines, Own(Id(m)))
  /\ wire' = Append(wire, Intent(Id(m)))
  /\ starting' = (bound = 0)
  /\ following' = TRUE
  /\ UNCHANGED <<attempt, retries, turns, published, updates, reopened, switched,
                 bound, sessions, turn>>
  /\ UNCHANGED <<ended, unended>>
  /\ records' = records \cup {m}
  /\ UNCHANGED <<told, behind, queued, accepted>>

Deadline(m) ==
  /\ UNCHANGED listing
  /\ status[m] = "pending"
  /\ m \in records
  /\ status' = [status EXCEPT ![m] = "failed"]
  /\ following' = (following /\ (KeepWorking \/ Working(turn, status')))
  /\ UNCHANGED <<attempt, retries, lines, wire, turns, published, updates, reopened, switched,
                 bound, starting, sessions, turn>>
  /\ UNCHANGED <<ended, unended>>
  /\ UNCHANGED <<records, told, behind, queued, accepted>>

\* Offered on the failed message's strip row (Lean `inStrip`).
Retry(m) ==
  /\ UNCHANGED listing
  /\ status[m] = "failed" /\ retries[m] < MaxRetries
  /\ m \in records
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
  /\ UNCHANGED <<ended, unended>>
  /\ UNCHANGED <<records, told, behind, queued, accepted>>

Discard(m) ==
  /\ UNCHANGED listing
  /\ status[m] = "failed"
  /\ m \in records
  /\ \E i \in 1..Len(lines) : lines[i] = Own(Id(m))
  /\ status' = [status EXCEPT ![m] = "discarded"]
  /\ lines' = Without(lines, m)
  /\ UNCHANGED <<attempt, retries, wire, turns, published, updates, reopened, switched,
                 bound, starting, sessions, following, turn>>
  /\ UNCHANGED <<ended, unended>>
  /\ UNCHANGED <<records, told, behind, queued, accepted>>

Commit ==
  /\ UNCHANGED listing
  /\ wire # <<>>
  /\ LET id == Head(wire).id
         reply == ReplyOf(id)
     IN /\ Hold(id)
        /\ updates' = updates \o Started(Head(wire)) \o <<[kind |-> reply, id |-> id]>>
        /\ told' = IF reply = "turn" THEN id ELSE told
        /\ unended' = unended \cup {id}
  /\ sessions' = Sessions(Head(wire))
  /\ wire' = Tail(wire)
  /\ UNCHANGED <<status, attempt, retries, lines, published, reopened, switched,
                 bound, starting, following, turn>>
  /\ UNCHANGED ended
  /\ UNCHANGED <<records, accepted>>

LoseReply ==
  /\ UNCHANGED listing
  /\ wire # <<>>
  /\ Hold(Head(wire).id)
  /\ updates' = updates \o Started(Head(wire)) \o <<[kind |-> "failed", id |-> Head(wire).id]>>
  /\ sessions' = Sessions(Head(wire))
  /\ wire' = Tail(wire)
  /\ UNCHANGED <<status, attempt, retries, lines, published, reopened, switched,
                 bound, starting, following, turn>>
  /\ unended' = unended \cup {Head(wire).id}
  /\ UNCHANGED ended
  /\ UNCHANGED <<records, told, accepted>>

Drop ==
  /\ UNCHANGED listing
  /\ wire # <<>>
  /\ updates' = updates \o Started(Head(wire)) \o <<[kind |-> "failed", id |-> Head(wire).id]>>
  /\ sessions' = Sessions(Head(wire))
  /\ wire' = Tail(wire)
  /\ UNCHANGED <<status, attempt, retries, lines, turns, published, reopened, switched,
                 bound, starting, following, turn>>
  /\ unended' = unended \cup {Head(wire).id}
  /\ UNCHANGED ended
  /\ UNCHANGED <<records, told, behind, queued, accepted>>

Publish ==
  /\ UNCHANGED listing
  /\ \E id \in turns \ (Range(published) \cup ended \cup Range(behind)) :
    /\ published' = Append(published, id)
    /\ updates' = Append(updates, [kind |-> "row", id |-> id])
    /\ UNCHANGED <<status, attempt, retries, lines, wire, turns, reopened, switched>>
    /\ UNCHANGED tab
    /\ UNCHANGED <<ended, unended>>
    /\ UNCHANGED <<records, told, behind, queued, accepted>>

ReadAgain ==
  /\ UNCHANGED listing
  /\ reopened < Reopens
  /\ updates' = Append(updates, [kind |-> "opened", rows |-> published])
  /\ reopened' = reopened + 1
  /\ UNCHANGED <<status, attempt, retries, lines, wire, turns, published, switched>>
  /\ UNCHANGED tab
  /\ UNCHANGED <<ended, unended>>
  /\ UNCHANGED <<records, told, behind, queued, accepted>>

Apply ==
  /\ updates # <<>>
  /\ LET u == Head(updates)
     IN CASE u.kind = "started" ->
               /\ bound' = IF bound = 0 THEN u.session ELSE bound
               /\ starting' = FALSE
               /\ UNCHANGED <<status, lines, following, turn>>
          [] u.kind = "turn" ->
               LET m == u.id[1]
                   own == IF u.id \in accepted THEN FollowAccepted ELSE FollowTurn
               IN /\ status' = [status EXCEPT ![m] = Replied(@, TRUE)]
                  /\ lines' = IF DropAtReply THEN Without(lines, m) ELSE lines
                  /\ turn' = u.id
                  /\ following' = (own \/ following)
                  /\ UNCHANGED <<bound, starting>>
          [] u.kind = "accepted" ->
               LET m == u.id[1]
                   replied == [status EXCEPT ![m] = Replied(@, TRUE)]
               IN /\ status' = replied
                  /\ lines' = IF DropAtReply THEN Without(lines, m) ELSE lines
                  /\ following' = (following /\ (KeepOnAccepted \/ Working(turn, replied)))
                  /\ UNCHANGED <<bound, starting, turn>>
          [] u.kind = "failed" ->
               LET refused == [status EXCEPT ![u.id[1]] = Replied(@, FALSE)] IN
               /\ status' = refused
               /\ starting' = FALSE
               /\ following' = (KeepOnRefusal /\ following /\ Working(turn, refused))
               /\ UNCHANGED <<lines, bound, turn>>
          [] u.kind = "turnEnded" ->
               LET after == IF turn = u.id THEN NoTurn ELSE turn IN
               /\ turn' = after
               /\ following' = (following /\ ~(ClearAtTurnEnd /\ turn = u.id)
                                          /\ Working(after, status))
               /\ UNCHANGED <<status, lines, bound, starting>>
          [] u.kind = "row" ->
               /\ status' = [status EXCEPT ![u.id[1]] = Observed(@)]
               /\ lines' = Land(lines, Row(u.id))
               /\ UNCHANGED <<bound, starting, following, turn>>
          [] u.kind = "ended" ->
               LET m == u.id[1]
                   marked == [status EXCEPT ![m] =
                                IF MarkEnded /\ @ # "discarded" THEN "ended" ELSE @]
               IN /\ status' = marked
                  /\ following' = (following /\ Working(turn, marked))
                  /\ lines' = IF MarkEnded
                               THEN [i \in 1..Len(lines) |->
                                       IF lines[i] = Own(u.id) THEN Ended(u.id) ELSE lines[i]]
                               ELSE lines
                  /\ UNCHANGED <<bound, starting, turn>>
          [] u.kind = "opened" ->
               /\ status' = [m \in Msgs |->
                               IF \E id \in Range(u.rows) : id[1] = m
                                 THEN Observed(status[m]) ELSE status[m]]
               /\ lines' = Reopen(u.rows, lines)
               /\ UNCHANGED <<bound, starting, following, turn>>
  /\ accepted' = LET u == Head(updates) IN
                   CASE u.kind = "accepted" -> accepted \cup {u.id}
                     [] u.kind = "turn" -> accepted \ {u.id}
                     [] OTHER -> accepted
  /\ updates' = Tail(updates)
  /\ UNCHANGED listing
  /\ UNCHANGED <<attempt, retries, wire, turns, published, reopened, switched, sessions>>
  /\ UNCHANGED <<ended, unended>>
  /\ UNCHANGED <<records, told, behind, queued>>

\* Without `KeepOnSwitch` the tab comes back holding no send record: each own line stays drawn,
\* but no deadline, Retry or Discard acts on it.
Switch ==
  /\ switched < Switches
  /\ updates = <<>>
  /\ switched' = switched + 1
  /\ wire' = <<>>
  /\ updates' = <<[kind |-> "opened", rows |-> published]>>
  /\ records' = IF KeepOnSwitch THEN records ELSE {}
  /\ told' = NoTurn
  /\ starting' = FALSE
  /\ following' = FALSE
  /\ turn' = NoTurn
  /\ unended' = IF WatchOnSwitch /\ bound # 0
                  THEN {lines[i].id : i \in {j \in 1..Len(lines) : lines[j].kind = "own"}}
                  ELSE {}
  /\ listing' = {}
  /\ UNCHANGED <<status, attempt, retries, lines, turns, published, reopened, bound, sessions,
                 ended, behind, queued, accepted>>

\* The runtime ends a request it holds before claiming it, which publishes nothing under its own
\* request (a folded request's text is the head's own row, which the model leaves out).
End ==
  /\ UNCHANGED listing
  /\ \E id \in turns \ (Range(published) \cup ended) :
    /\ ended' = ended \cup {id}
    /\ behind' = SelectSeq(behind, LAMBDA held : held # id)
    /\ UNCHANGED <<status, attempt, retries, lines, wire, turns, published, updates, reopened,
                   switched, unended>>
    /\ UNCHANGED tab
    /\ UNCHANGED <<records, told, queued, accepted>>

\* A reread of the requests the source sent finds one ended unclaimed (`Update::Ended`).
TellEnded ==
  /\ UNCHANGED listing
  /\ \E id \in unended \cap ended :
    /\ unended' = unended \ {id}
    /\ updates' = Append(updates, [kind |-> "ended", id |-> id])
    /\ UNCHANGED <<status, attempt, retries, lines, wire, turns, published, reopened, switched,
                   ended>>
    /\ UNCHANGED tab
    /\ UNCHANGED <<records, told, behind, queued, accepted>>

\* The source tells the turn it told last ended once its request ran or ended (`TurnEnded`).
\* An earlier turn's end changes nothing: the app already follows the later one. Telling it
\* only once the app applied every earlier update orders the app's updates as any other time.
EndTurn ==
  /\ UNCHANGED listing
  /\ updates = <<>>
  /\ told \in Range(published) \cup ended
  /\ told' = NoTurn
  /\ updates' = Append(updates, [kind |-> "turnEnded", id |-> told])
  /\ UNCHANGED <<status, attempt, retries, lines, wire, turns, published, reopened, switched,
                 ended, unended, records>>
  /\ UNCHANGED tab
  /\ UNCHANGED <<behind, queued, accepted>>

\* Once no turn runs, the runtime starts the first message it holds.
Start ==
  /\ UNCHANGED listing
  /\ Running = {}
  /\ behind # <<>>
  /\ behind' = Tail(behind)
  /\ UNCHANGED <<status, attempt, retries, lines, wire, turns, published, updates, reopened,
                 switched, ended, unended, records, told, queued, accepted>>
  /\ UNCHANGED tab

\* A reread finds the turn of a message accepted behind another running while the source
\* follows none and tells it (`tell_turns`). The model tells no turn of a message whose reply was
\* lost and not retried: the app does not follow it, a gap this spec leaves out.
TellQueuedTurn ==
  /\ UNCHANGED listing
  /\ updates = <<>>
  /\ told = NoTurn
  /\ \E id \in Running \cap accepted :
       /\ told' = id
       /\ updates' = <<[kind |-> "turn", id |-> id]>>
  /\ UNCHANGED <<status, attempt, retries, lines, wire, turns, published, reopened, switched,
                 ended, unended, records, behind, queued, accepted>>
  /\ UNCHANGED tab

\* A reread of the session reads the requests the runtime holds behind its running turn and tells
\* them as the queue when they changed (`Update::Queue`); the app takes it as the queue it lists,
\* and a listed failed message is confirmed (`observe`). Told, as `EndTurn` is, once the app
\* applied every earlier update.
TellQueue ==
  /\ updates = <<>>
  /\ Range(behind) # listing
  /\ listing' = Range(behind)
  /\ status' = [m \in Msgs |->
                  IF \E id \in Range(behind) : id[1] = m THEN Observed(status[m]) ELSE status[m]]
  /\ lines' = IF DropWhenListed
                THEN SelectSeq(lines, LAMBDA l : ~(l.kind = "own" /\ l.id \in Range(behind)))
                ELSE lines
  /\ UNCHANGED <<attempt, retries, wire, turns, published, updates, reopened, switched,
                 ended, unended, records, told, behind, queued, accepted>>
  /\ UNCHANGED tab

Next ==
  \/ \E m \in Msgs : Enter(m) \/ Deadline(m) \/ Retry(m) \/ Discard(m)
  \/ Commit \/ LoseReply \/ Drop \/ Publish \/ ReadAgain \/ Switch \/ Apply
  \/ End \/ TellEnded \/ EndTurn \/ Start \/ TellQueuedTurn \/ TellQueue

Spec == Init /\ [][Next]_vars

TypeOK ==
  /\ status \in [Msgs -> Statuses]
  /\ retries \in [Msgs -> 0..MaxRetries]
  /\ reopened \in 0..Reopens
  /\ switched \in 0..Switches
  /\ bound \in Nat /\ sessions \in Nat
  /\ starting \in BOOLEAN /\ following \in BOOLEAN
  /\ \A i \in 1..Len(lines) : lines[i].kind \in {"own", "row", "ended"}

LinesOf(m) == {i \in 1..Len(lines) : lines[i].id[1] = m}

\* Never two lines for one message: no duplicate, whatever the texts.
OneLinePerMessage == \A m \in Msgs : Cardinality(LinesOf(m)) <= 1

\* A message that is pending, confirmed or failed always shows: a row or ended line, its own line
\* drawn, or its strip row.
NoVanishedLine ==
  \A m \in Msgs : status[m] \in {"pending", "confirmed", "failed"} =>
    \/ \E i \in LinesOf(m) : lines[i].kind # "own" \/ OwnDrawn(m)
    \/ InStrip(m)

\* The runtime holds at most one request per message.
AtMostOneTurn == \A m \in Msgs : Cardinality({id \in turns : id[1] = m}) <= 1

\* Every own line is a message the tab holds: a pending one its deadline fails and a failed one
\* Retry and Discard act on keep their send record; a confirmed one waits for its row.
OwnLinesAreHeld ==
  \A i \in 1..Len(lines) :
    LET m == lines[i].id[1] IN
    lines[i].kind = "own" =>
      /\ status[m] \in {"pending", "confirmed", "failed"}
      /\ status[m] \in {"pending", "failed"} => m \in records

\* The tab never starts a second session: every send of its messages goes to one.
OneSession == sessions <= 1

\* The tab shows its agent working only while a message is pending or a turn runs, never for a
\* message its deadline failed.
WorkingIsJustified == following => Working(turn, status)

\* The running turn of a message the tab sent shows the agent working, whenever its reply came.
RunningTurnIsWorking == turn # NoTurn => following

\* The tab follows, and Stop stops, a turn that runs or ran: never a message the runtime still
\* holds behind another (`InterruptControl.target`).
FollowsRunningTurn == turn # NoTurn => turn \notin Range(behind)

\* The runtime runs at most one turn of the session.
OneRunningTurn == Cardinality(Running) <= 1

\* A pending message shows the agent working, whatever turn ends meanwhile. A switch back comes
\* back idle (`App::switch_to`), so this holds until the first switch.
PendingIsWorking ==
  switched = 0 /\ (\E m \in Msgs : status[m] = "pending") => following

\* A line whose request ended unclaimed stays an own line that looks sent only while the end is
\* yet to reach the tab: the source still reads it or the end is on its way. Then it shows the
\* end until a reopen drops it.
EndIsShown ==
  \A i \in 1..Len(lines) :
    LET id == lines[i].id IN
    lines[i].kind = "own" /\ id \in ended =>
      \/ id \in unended
      \/ [kind |-> "ended", id |-> id] \in Range(updates)
====
