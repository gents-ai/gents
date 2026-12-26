import Proofs.Clients.ClientShell.ObservationOrdering

/-!
Selected-session load presentation and its follow-up obligation.

The desktop reads a selected session from its runtime over authenticated HTTP.
Store and pairing-health notices are the only pushed wakes; a session whose
row has not reached its owner yet (`projectionPending`) can have no further
notice at all, because the runtime holds no replica here. So every status the shell shows for the selected session must
either be making progress on its own (a read in flight, a read queued, or a
re-read scheduled) or name its cause and offer an action. Nothing waits on a
notice that may never come.

The projection mirrors `projectSessionLoadingStatus` in the desktop's
`lib/loadingStatus.ts`. The follow-up machine mirrors `createSessionReads`
(`hooks/sessionReads.ts`), which owns the load, its re-read streak and the
refresh fence, and the observer's drain loop (`hooks/projectionController.ts`
and `hooks/clientObservation.ts`), which starts the reads that notices,
selection changes and the re-read timer request, one at a time. Both are
replayed against production by `Conformance.ClientSessionLoad`. The
operational admission blocker is projected verbatim from the
operational owner, whose own model carries its exits. A failed load whose
runtime refuses this app shows the runtime connection's refusal in place of
the read's failure: reading again cannot help until access is restored.

The shell keeps the last few sessions it read in memory, so reopening one
shows that read at once in phase `cached` while it is read again. The copy is
on screen only while its read is on the way, and the read settles the screen
as it would have without the copy: a confirmed read keeps it, any other
outcome clears it, and a refused read also forgets it.

A first read of a session not on screen also asks for the session's newest
rows alone, which come back long before the whole session. While that read
runs they are drawn in phase `preview`, apart from the session: nothing that
needs the session (sending, stopping, the queue, the Goal) is offered, and the
read replaces them as it would have settled without them.
-/
namespace ClientSessionLoad

inductive Phase where
  | idle | loading | pending | loaded | failed
  /-- a recent read of the selection is shown while its read runs or is owed -/
  | cached
  /-- the selection's newest rows are drawn while its first read runs -/
  | preview
  deriving DecidableEq, Repr

/-- A phase that waits on the runtime rather than on a read the shell runs:
the selected request has not reached its owner. This is the phase a re-read
must follow. The desktop reads its runtime directly, so there is no
message-delivery phase between a written request and its session. -/
def Phase.isWaiting (p : Phase) : Bool := p == .pending

inductive Layer where
  | localDatabase | sessionSync | sync | runtime | inference
  deriving DecidableEq, Repr

inductive Action where
  | retryLocal | reloadSession | configureInference
  deriving DecidableEq, Repr

inductive StatusPhase where
  | loading | blocked | failed
  deriving DecidableEq, Repr

structure Status where
  layer : Layer
  phase : StatusPhase
  title : String
  detail : String
  action : Option Action
  deriving DecidableEq, Repr

inductive OperationalLayer where
  | client | selection | sync | route | runtime | inference | reconcile
  deriving DecidableEq, Repr

inductive OperationalKind where
  | ready | working | waiting | syncing | blocked
  deriving DecidableEq, Repr

/-- The operational owner's admission blocker: a chat refusal, the runtime
connection's status or, once the runtime is connected, the agent's readiness.
Its label, detail and action are that owner's; this projection only places
it. -/
structure Blocker where
  layer : OperationalLayer
  kind : OperationalKind
  /-- the status's reason is `refused`: on the runtime layer only the runtime
  connection gives it, as the runtime's own answer that it does not accept
  this app's credentials -/
  refused : Bool
  label : String
  detail : String
  configureInference : Bool
  deriving DecidableEq, Repr

/-- `matches` is the shared selection match: the same session, and the same
node unless either side does not name one. -/
def matchesSelection (selectedSession target : Nat) (selectedNode targetNode : Option Nat) :
    Bool :=
  selectedSession == target &&
    (selectedNode.isNone || targetNode.isNone || selectedNode == targetNode)

structure Input where
  selected : Bool
  sessionMatches : Bool
  loadMatches : Bool
  phase : Phase
  error : Option String
  /-- `some false`: the runtime answered that the session does not exist. -/
  found : Option Bool
  /-- A read of this load is running or scheduled (`SessionLoadState.reread`). -/
  reread : Bool
  blocker : Option Blocker
  deriving DecidableEq, Repr

def operationalStatus (b : Blocker) : Status :=
  { layer :=
      match b.layer with
      | .route => .runtime
      | .sync => .sync
      | .inference => .inference
      | _ => .runtime
    phase := if b.kind == .blocked then .blocked else .loading
    title := b.label
    detail := b.detail
    action := if b.configureInference then some .configureInference else none }

/-- With no read running or scheduled, a waiting phase offers the narrowest
recovery the shell has: read the selected session again. Its wording and
whether it should instead reopen the session are a product decision; until
then the existing title stays and only the action is added. -/
def followUpAction (reread : Bool) : Option Action :=
  if reread then none else some .retryLocal

def waitingStatus (reread : Bool) : Status :=
  { layer := .sessionSync, phase := .loading, title := "Waiting for session update"
    detail := "Waiting for the latest conversation update."
    action := followUpAction reread }

def retryingStatus (sessionMatches : Bool) : Status :=
  { layer := .localDatabase, phase := .loading, title := "Retrying conversation update"
    detail := if sessionMatches
      then "The last update failed. Displayed messages may be out of date."
      else "The last read failed. Retrying this conversation."
    action := none }

def loadingStatus : Status :=
  { layer := .localDatabase, phase := .loading, title := "Loading session"
    detail := "Reading saved messages from the runtime.", action := none }

def failedStatus (error : Option String) : Status :=
  { layer := .localDatabase, phase := .failed, title := "Couldn’t load this session"
    detail := error.getD "The runtime read failed.", action := some .retryLocal }

/-- The blocker is the runtime connection's refusal of this app. No other
blocked runtime status counts: an unavailable agent or an incompatible
runtime also blocks on the runtime layer, and a read that failed beside one
of those may succeed when read again. -/
def Blocker.refusesApp (b : Blocker) : Bool :=
  b.layer == .runtime && b.kind == .blocked && b.refused

/-- A failed load of a session whose runtime refuses this app shows the
runtime connection's refusal: a retry would ask the same runtime, which
refuses again until access is restored. Any other failed load, one behind an
agent-readiness or inference blocker included, names the read's failure and
offers the retry. -/
def failedLoadStatus (error : Option String) (blocker : Option Blocker) : Status :=
  match blocker with
  | some b => if b.refusesApp then operationalStatus b else failedStatus error
  | none => failedStatus error

/-- A recent read of the selection is shown while it is read again: the shown
copy is not claimed current until that read lands. -/
def cachedStatus : Status :=
  { layer := .localDatabase, phase := .loading, title := "Updating session"
    detail := "Showing the last read of this session while it is read again."
    action := none }

/-- The selection's newest rows are drawn while the session is read; the
session itself is not shown, so the status stands where the composer would. -/
def previewStatus : Status :=
  { layer := .localDatabase, phase := .loading, title := "Loading session"
    detail := "Showing the newest messages while the rest is read.", action := none }

def openingStatus : Status :=
  { layer := .localDatabase, phase := .loading, title := "Opening session"
    detail := "Preparing the runtime session read.", action := none }

/-- The selected session's load names it, no read is running, and yet the
session is not shown (a writer dropped the shown session without moving the
selection). No read follows on its own, so it offers one. -/
def unshownStatus : Status :=
  { layer := .localDatabase, phase := .loading, title := "Loading session"
    detail := "Reading the session from its runtime.", action := some .retryLocal }

def project (i : Input) : Option Status :=
  if !i.selected then none
  else if i.loadMatches && i.phase == .pending && !i.sessionMatches then
    some (waitingStatus i.reread)
  else if i.loadMatches && i.phase == .loading && i.error.isSome then
    some (retryingStatus i.sessionMatches)
  else if i.loadMatches && i.phase == .loading && !i.sessionMatches then
    some loadingStatus
  else if i.loadMatches && i.phase == .cached then
    some (if i.sessionMatches then cachedStatus else loadingStatus)
  else if i.loadMatches && i.phase == .preview then
    some previewStatus
  else if i.loadMatches && i.phase == .failed then
    some (failedLoadStatus i.error i.blocker)
  else if !i.loadMatches && !i.sessionMatches then
    some openingStatus
  else if !i.sessionMatches then
    if i.loadMatches && i.phase == .loaded && i.found == some false then none
    else some unshownStatus
  else i.blocker.map operationalStatus

/-- What a status without an action relies on to move. -/
inductive Exit where
  /-- the selected load's read (of a `loading`, `cached` or `preview` load) is
  running or owed and will settle its phase -/
  | readRunning
  /-- the load names another target; the read for the selection is queued -/
  | readQueued
  /-- a waiting phase's re-read is running or scheduled -/
  | reread
  /-- the operational owner's blocker over a shown session, or the runtime
  connection's refusal in place of a failed load; that owner's model carries
  the exits -/
  | operational
  deriving DecidableEq, Repr

/-- Every status the projection shows without an action falls into one of the
`Exit` classes, read off its input. The last two cases are both
`Exit.operational`: the blocker over a shown session, and the runtime
connection's refusal in place of a failed load, which shows nothing. -/
theorem actionless_status_has_exit (i : Input) (s : Status)
    (h : project i = some s) (hn : s.action = none) :
    (i.loadMatches = true ∧ (i.phase = .loading ∨ i.phase = .cached ∨ i.phase = .preview)) ∨
      i.loadMatches = false ∨
      (i.phase.isWaiting = true ∧ i.reread = true) ∨
      (i.sessionMatches = true ∧ i.blocker.isSome) ∨
      (i.loadMatches = true ∧ i.phase = .failed ∧
        ∃ b, i.blocker = some b ∧ b.refusesApp = true) := by
  unfold project at h
  cases hs : i.selected
  · simp [hs] at h
  simp only [hs, Bool.not_true, Bool.false_eq_true, ↓reduceIte] at h
  · by_cases h1 : (i.loadMatches && i.phase == .pending && !i.sessionMatches) = true
    · rw [if_pos h1] at h
      cases h
      simp only [waitingStatus, followUpAction] at hn
      split at hn
      · simp only [Bool.and_eq_true, beq_iff_eq] at h1
        exact Or.inr (Or.inr (Or.inl ⟨by simp [Phase.isWaiting, h1.1.2], by assumption⟩))
      · cases hn
    rw [if_neg h1] at h
    by_cases h3 : (i.loadMatches && i.phase == .loading && i.error.isSome) = true
    · simp only [Bool.and_eq_true, beq_iff_eq] at h3
      exact Or.inl ⟨h3.1.1, Or.inl h3.1.2⟩
    rw [if_neg h3] at h
    by_cases h4 : (i.loadMatches && i.phase == .loading && !i.sessionMatches) = true
    · simp only [Bool.and_eq_true, beq_iff_eq] at h4
      exact Or.inl ⟨h4.1.1, Or.inl h4.1.2⟩
    rw [if_neg h4] at h
    by_cases hc : (i.loadMatches && i.phase == .cached) = true
    · simp only [Bool.and_eq_true, beq_iff_eq] at hc
      exact Or.inl ⟨hc.1, Or.inr (Or.inl hc.2)⟩
    rw [if_neg hc] at h
    by_cases hp : (i.loadMatches && i.phase == .preview) = true
    · simp only [Bool.and_eq_true, beq_iff_eq] at hp
      exact Or.inl ⟨hp.1, Or.inr (Or.inr hp.2)⟩
    rw [if_neg hp] at h
    by_cases h5 : (i.loadMatches && i.phase == .failed) = true
    · rw [if_pos h5] at h
      cases h
      simp only [Bool.and_eq_true, beq_iff_eq] at h5
      cases hb : i.blocker with
      | none => simp [failedLoadStatus, hb, failedStatus] at hn
      | some b =>
          cases hr : b.refusesApp with
          | false => simp [failedLoadStatus, hb, hr, failedStatus] at hn
          | true => exact Or.inr (Or.inr (Or.inr (Or.inr ⟨h5.1, h5.2, b, rfl, hr⟩)))
    rw [if_neg h5] at h
    by_cases h6 : (!i.loadMatches && !i.sessionMatches) = true
    · simp only [Bool.and_eq_true, Bool.not_eq_true'] at h6
      exact Or.inr (Or.inl h6.1)
    rw [if_neg h6] at h
    by_cases h7 : (!i.sessionMatches) = true
    · rw [if_pos h7] at h
      split at h
      · cases h
      · cases h
        simp [unshownStatus] at hn
    rw [if_neg h7] at h
    simp only [Bool.not_eq_true', Bool.not_eq_false] at h7
    cases hb : i.blocker with
    | none => simp [hb] at h
    | some b => exact Or.inr (Or.inr (Or.inr (Or.inl ⟨h7, by simp⟩)))

/-! ## Follow-up machine

One selected session at a time. Targets are abstract session numbers; two
targets are the same when `matchesSelection` holds, so a read whose node
override narrows the selection's node is a read of the selection, and only a
reply naming another session is a mismatch. The observer's drain loop starts
one read at a time. The shell's retry action and the other direct callers of
`refreshSession` may start one beside it, so `reading` holds only the latest
refresh: an older read's result fails the refresh fence and is dropped. -/

/-- The re-read budget a waiting phase is given. The production delays back off
and are capped; only their number is modeled. -/
def rereadBudget : Nat := 5

/-- A waiting outcome arms a re-read while budget remains. -/
def rereadArmed (budget : Nat) : Bool := decide (0 < budget)

/-- How many recently read sessions the shell keeps. They are held in memory
for the app run only, keyed by node and session; a target here stands for
both. -/
def cacheBound : Nat := 8

/-- Drops a target's recent read. -/
def forgetRecent (t : Nat) (recent : List Nat) : List Nat := recent.filter (· != t)

/-- Keeps a target's latest read, most recent first, within the bound. -/
def rememberRecent (t : Nat) (recent : List Nat) : List Nat :=
  (t :: forgetRecent t recent).take cacheBound

structure State where
  selected : Nat
  /-- the target the load state names; `none` is the idle load -/
  load : Option Nat
  phase : Phase
  shown : Option Nat
  found : Option Bool
  /-- the load carries an error: its last read failed or reported a waiting cause -/
  errored : Bool
  /-- the latest refresh's target while it runs -/
  reading : Option Nat
  /-- the drain loop owes a read of the selection -/
  queued : Bool
  /-- the owed read starts a new re-read streak: something other than the
  re-read timer asked for it -/
  fresh : Bool
  /-- a waiting phase's re-read is scheduled -/
  timer : Bool
  /-- the re-read timer fired and the read it asked for has not started: it
  waits out the drain loop's burst window, and the load still says a re-read
  follows -/
  fired : Bool
  budget : Nat
  /-- the observer runs: the client is running, so its listener, drain loop and
  re-read timer are live -/
  running : Bool
  /-- the targets whose last read is kept, most recent first -/
  recent : List Nat
  /-- the drain loop runs a pass: its read of the selection is on the way -/
  busy : Bool
  /-- the drain loop waits out its burst window before its next pass -/
  window : Bool
  /-- the target whose newest rows are drawn, apart from the session -/
  rows : Option Nat
  /-- the latest read's request for its target's newest rows, while it is
  unanswered -/
  previewing : Option Nat
  deriving DecidableEq, Repr

inductive Outcome where
  | found
  | missing
  | waiting (phase : Phase) (h : phase.isWaiting = true)
  | failed
  /-- the runtime refused the read (`permissionDenied`): access was withdrawn -/
  | refused
  /-- the reply names another session than the read asked for -/
  | mismatch

/-- The runtime withdrew access to the target. -/
def Outcome.withdraws : Outcome → Bool
  | .refused => true
  | _ => false

/-- When a request reaches the drain loop, the pass that reads it starts as
follows. While a pass runs, the request waits for it, and the next pass starts
as soon as that pass ends: it opens no window and never joins the running
pass, whose read may have been taken before the request. An idle loop opens
its burst window, so that the requests of the next moment (a reconnect's
notices, a turn's events) are read by one pass; a request made while the
window is open joins it. The window's length is the product's (`BURST_MS`);
time is abstract, so the window ends at the `elapse` step. -/
def opensWindow (busy window : Bool) : Bool := window || !busy

/-- A request for a read of the selection: the read is owed, and the drain loop
decides when its pass starts (`opensWindow`). -/
def State.owe (s : State) : State :=
  { s with queued := true, window := opensWindow s.busy s.window }

/-- The load names the selection, read and shown: a read of it refreshes what
is already on screen rather than loading it. -/
def State.refreshes (s : State) : Bool :=
  s.load == some s.selected && s.phase == .loaded && s.shown == some s.selected

/-- A load whose drawn rows are dropped is a load still being read. -/
def State.unpreviewed (s : State) : Phase := if s.phase == .preview then .loading else s.phase

/-- The user selects target `n`. While the observer runs, its selection
subscription requests the read and shows a recent read of `n`, if one is kept,
in phase `cached` until that read lands. Without one, `drop` is a writer
dropping the shown session with the move. -/
def selectTarget (s : State) (n : Nat) (drop : Bool) : State :=
  if s.running && s.recent.contains n then
    { s.owe with selected := n, fresh := true, timer := false, shown := some n,
                 load := some n, phase := .cached, found := none, errored := false,
                 rows := none }
  else if s.running then
    { s.owe with selected := n, fresh := true, shown := if drop then none else s.shown,
                 rows := none, phase := s.unpreviewed }
  else
    { s with selected := n, timer := false, shown := if drop then none else s.shown,
             rows := none, phase := s.unpreviewed }

/-- The phase a read that takes over the load gives it. -/
def State.launchPhase (s : State) : Phase :=
  if s.load == some s.selected &&
      (s.phase.isWaiting || s.phase == .cached || s.phase == .preview) then s.phase
  else .loading

/-- A read of the selection starts and takes over the load. A waiting phase of
the same target stays while it is read again, as does a shown recent read,
which says it is not current until the read lands; and a shown session stays
`loaded` while it is refreshed: store notices re-read the open session on
activity anywhere on its node, and each such read reporting `loading` would
reload the whole session view for a read that usually finds nothing new. Its
load is left as it was, so the read is carried by the refresh fence alone. Any
read cancels the scheduled re-read. A drawn preview stays while its session is
read again. Only a read that starts a `loading` load of a session not on
screen, while the observer runs, asks for the newest rows: the observer's
selection subscription is what drops them when the selection moves. -/
def launch (s : State) : State :=
  if s.refreshes then
    { s with reading := some s.selected, timer := false, fired := false, previewing := none }
  else
    let same := s.load == some s.selected
    { s with
      reading := some s.selected
      load := some s.selected
      phase := s.launchPhase
      found := if same && s.found == some false then some false else none
      errored := same && s.errored
      timer := false
      fired := false
      previewing :=
        if s.running && s.launchPhase == .loading && s.shown != some s.selected then
          some s.selected
        else none }

/-- The drain loop starts a pass for the owed read; a read the timer alone
asked for continues its streak. -/
def beginRead (s : State) : State :=
  { launch s with queued := false, fresh := false, busy := true,
                  budget := if s.fresh then rereadBudget else s.budget }

/-- What stays on screen when a read settles without confirming it: a shown
recent read is cleared, so the screen is what it would be without the copy. -/
def State.unconfirmed (s : State) : Option Nat :=
  if s.phase == .cached then none else s.shown

def finish (s : State) (target : Nat) (o : Outcome) : State :=
  if target ≠ s.selected then
    /- The selection moved while the read ran: the answer is dropped, and the
       selection subscription has already queued the moved selection's read
       (`moved_read_leaves_read_queued`). A refusal still withdraws the
       target's recent read. -/
    { s with reading := none, busy := false,
             recent := if o.withdraws then forgetRecent target s.recent else s.recent }
  else
    let s := { s with reading := none, busy := false, load := some target, rows := none }
    match o with
    | .found =>
        { s with shown := some target, phase := .loaded, found := some true,
                 errored := false, budget := rereadBudget,
                 recent := rememberRecent target s.recent }
    | .missing =>
        { s with shown := none, phase := .loaded, found := some false, errored := false,
                 budget := rereadBudget, recent := forgetRecent target s.recent }
    | .waiting p _ =>
        { s with shown := s.unconfirmed, phase := p, found := none, errored := true,
                 timer := s.running && rereadArmed s.budget, budget := s.budget - 1 }
    | .failed =>
        { s with shown := s.unconfirmed, phase := .failed, found := none, errored := true }
    /- Access was withdrawn: nothing of the session stays on screen or in
       memory. -/
    | .refused =>
        { s with shown := none, phase := .failed, found := none, errored := true,
                 recent := forgetRecent target s.recent }
    /- A reply for another session cannot be shown, and reading again would ask
       the same runtime the same question. It fails visibly instead of leaving
       the load in `loading` with no read behind it. -/
    | .mismatch =>
        { s with shown := s.unconfirmed, phase := .failed, found := none, errored := true }

/-- The load's phase says its read is running or owed. -/
def State.reads (s : State) : Bool :=
  s.phase == .loading || s.phase == .cached || s.phase == .preview

/-- The client stops: the observer drops its reads and timer. Nothing will
settle the held load, so a load being read fails visibly, a shown recent read
and drawn rows are cleared, and a waiting phase loses its re-read, which
offers the retry action. -/
def stopObserver (s : State) : State :=
  { s with running := false, reading := none, queued := false, fresh := false,
           timer := false, fired := false, busy := false, window := false,
           shown := s.unconfirmed, rows := none, previewing := none,
           phase := if s.reads then .failed else s.phase,
           errored := s.errored || s.reads }

/-- The newest rows of `t` arrive (`ok`) or fail. They are drawn only while
they are still the selection's, its read has not settled, and the session is
not on screen; otherwise the answer changes nothing. A failed or refused
answer changes nothing either: the session's own read decides. -/
def landPreview (s : State) (t : Nat) (ok : Bool) : State :=
  let s := { s with previewing := none }
  if ok && t == s.selected && s.phase == .loading && s.load == some t && s.shown != some t then
    { s with phase := .preview, rows := some t }
  else s

inductive Step : State → State → Prop where
  /-- the user selects another session; while the observer runs, its selection
  subscription requests the read -/
  | select (s : State) (n : Nat) (drop : Bool) (h : n ≠ s.selected) :
      Step s (selectTarget s n drop)
  /-- a store or health notice, the listener's registration, or a foreground
  refresh. A store notice while the selection is shown is paced: any write on
  the node sends one, so its read waits out the gap since the last read
  (longer once reads keep finding nothing new) and, while the window is
  hidden, waits for the window to show, which reads in full. The read stays
  owed and is never dropped; the gap is not modeled, so it is owed at once. -/
  | notice (s : State) (h : s.running = true) : Step s { s.owe with fresh := true }
  /-- the drain loop starts a pass once the previous one has ended and its
  burst window has passed -/
  | begin (s : State) (h : s.queued = true) (hb : s.busy = false) (hw : s.window = false) :
      Step s (beginRead s)
  | complete (s : State) (t : Nat) (o : Outcome) (h : s.reading = some t) :
      Step s (finish s t o)
  | fire (s : State) (h : s.timer = true) : Step s { s with timer := false, fired := true }.owe
  /-- the drain loop's burst window passes -/
  | elapse (s : State) (h : s.window = true) : Step s { s with window := false }
  /-- the shell's retry action reads directly, with a fresh streak -/
  | retry (s : State) : Step s { launch s with budget := rereadBudget }
  /-- a writer drops the shown session without moving the selection -/
  | drop (s : State) : Step s { s with shown := none }
  | stop (s : State) (h : s.running = true) : Step s (stopObserver s)
  /-- the client runs again; the observer reads the selection at once -/
  | restart (s : State) (h : s.running = false) :
      Step s { s with running := true, fresh := true }.owe
  /-- A withdrawn target can still be held behind the new selection until its
  read lands. Evict both copies without disturbing that new read. Withdrawal of
  the active target also retires its generation (`withdrawal_fences_reads`). -/
  | forget (s : State) (t : Nat) : Step s
      { s with recent := forgetRecent t s.recent,
               shown := if s.shown = some t then none else s.shown }
  /-- the latest read's request for the newest rows is answered -/
  | preview (s : State) (t : Nat) (ok : Bool) (h : s.previewing = some t) :
      Step s (landPreview s t ok)

/-- The observer owes the selection a read from the start. Its listener's
registration requests it; until a registration succeeds, a rejection or a
deadline (`UNREGISTERED_READ_MS`) requests it without the listener, so the first
read never waits on a registration that may not resolve. The TLA model
`DesktopUpdateListener` (`StartupRead`, `NoRegistration`) checks that race. The
request finds the drain loop idle, so it opens the burst window. -/
def initial (selected : Nat) : State :=
  { selected, load := none, phase := .idle, shown := none, found := none,
    errored := false, reading := none, queued := true, fresh := true, timer := false,
    fired := false,
    budget := rereadBudget, running := true, recent := [], busy := false, window := true,
    rows := none, previewing := none }

inductive Reachable : State → Prop where
  | init (n : Nat) : Reachable (initial n)
  | step {s t : State} : Reachable s → Step s t → Reachable t

/-- What the load's `reread` says: a read of the load is running; a shown
recent read's read is running or owed (`cached_has_exit`); or a re-read is
scheduled or, once its timer fired, owed. A refresh of a shown session leaves
its `loaded` load untouched, so a read running under it is not on the load. -/
def State.loadReread (s : State) : Bool :=
  (s.reading.isSome && s.phase != .loaded) || s.phase == .cached || s.timer || s.fired

def input (s : State) (blocker : Option Blocker) : Input :=
  { selected := true
    sessionMatches := s.shown == some s.selected
    loadMatches := s.load == some s.selected
    phase := s.phase
    error := if s.errored then some "read failed" else none
    found := s.found
    reread := s.loadReread
    blocker }

/-- The machine's invariant: a named load has left `idle`. While the observer
runs, a `loading`, `cached` or `preview` load is being read or owed a read, a
load naming another target is owed a read for the selection, and a read whose
selection moved leaves the moved selection's read owed. The recent reads stay
within their bound. Rows are drawn exactly in phase `preview`, and only the
selection's, for its load, while its session is not on screen. -/
def Invariant (s : State) : Prop :=
  (s.load.isSome = true → s.phase ≠ .idle) ∧
  (s.running = true → (s.phase = .loading ∨ s.phase = .cached ∨ s.phase = .preview) →
      s.reading.isSome = true ∨ s.queued = true) ∧
  (s.running = true → s.load ≠ some s.selected → s.queued = true ∨ s.reading.isSome = true) ∧
  (s.running = true → ∀ t, s.reading = some t → t ≠ s.selected → s.queued = true) ∧
  s.recent.length ≤ cacheBound ∧
  (∀ t, s.rows = some t →
      t = s.selected ∧ s.phase = .preview ∧ s.load = some t ∧ s.shown ≠ some t) ∧
  (s.phase = .preview → s.rows.isSome = true)

theorem forgetRecent_length (t : Nat) (l : List Nat) : (forgetRecent t l).length ≤ l.length :=
  List.length_filter_le _ _

theorem rememberRecent_length (t : Nat) (l : List Nat) :
    (rememberRecent t l).length ≤ cacheBound := by
  unfold rememberRecent
  rw [List.length_take]
  exact Nat.min_le_left _ _

theorem not_mem_forgetRecent (t : Nat) (l : List Nat) : t ∉ forgetRecent t l := by
  simp [forgetRecent]

theorem launch_reading (s : State) : (launch s).reading = some s.selected := by
  unfold launch; split <;> rfl

theorem launch_selected (s : State) : (launch s).selected = s.selected := by
  unfold launch; split <;> rfl

theorem launch_recent (s : State) : (launch s).recent = s.recent := by
  unfold launch; split <;> rfl

theorem launch_load (s : State) : (launch s).load = some s.selected := by
  unfold launch
  split
  · rename_i h
    simp only [State.refreshes, Bool.and_eq_true, beq_iff_eq] at h
    exact h.1.1
  · rfl

theorem launch_phase_ne_idle (s : State) : (launch s).phase ≠ .idle := by
  unfold launch
  split
  · rename_i h
    simp only [State.refreshes, Bool.and_eq_true, beq_iff_eq] at h
    simp [h.1.2]
  · simp only [State.launchPhase]
    split
    · rename_i h
      intro hp
      simp only [Bool.and_eq_true, Bool.or_eq_true, beq_iff_eq] at h
      rcases h.2 with (h2 | h2) | h2 <;> simp [hp, Phase.isWaiting] at h2
    · simp

theorem launch_rows (s : State) : (launch s).rows = s.rows := by
  unfold launch; split <;> rfl

theorem launch_shown (s : State) : (launch s).shown = s.shown := by
  unfold launch; split <;> rfl

/-- A read leaves phase `preview` only as it found it. -/
theorem launch_preview (s : State) (h : (launch s).phase = .preview) : s.phase = .preview := by
  unfold launch at h
  split at h
  · exact h
  · simp only [State.launchPhase] at h
    split at h
    · exact h
    · cases h

/-- A read of a load showing rows keeps them drawn. -/
theorem launch_keeps_preview (s : State) (h : s.phase = .preview)
    (hl : s.load = some s.selected) : (launch s).phase = .preview := by
  unfold launch
  split
  · rename_i hr
    simp only [State.refreshes, Bool.and_eq_true, beq_iff_eq] at hr
    rw [h] at hr; cases hr.1.2
  · simp only [State.launchPhase]
    split
    · exact h
    · rename_i hn
      simp [h, hl] at hn

theorem unpreviewed_ne_idle (s : State) (h : s.phase ≠ .idle) : s.unpreviewed ≠ .idle := by
  unfold State.unpreviewed; split <;> simp_all

theorem unpreviewed_ne_preview (s : State) : s.unpreviewed ≠ .preview := by
  unfold State.unpreviewed; split <;> simp_all

theorem landPreview_eq (s : State) (t : Nat) (ok : Bool) :
    landPreview s t ok = { s with previewing := none } ∨
      ((ok && t == s.selected && s.phase == .loading && s.load == some t &&
          s.shown != some t) = true ∧
        landPreview s t ok = { s with previewing := none, phase := .preview, rows := some t }) := by
  unfold landPreview
  dsimp only
  split
  · rename_i h; exact Or.inr ⟨h, rfl⟩
  · exact Or.inl rfl

theorem invariant_initial (n : Nat) : Invariant (initial n) := by
  refine ⟨?_, ?_, ?_, ?_, ?_, ?_, ?_⟩ <;> simp [initial]

theorem invariant_step {s t : State} (hs : Invariant s) (step : Step s t) : Invariant t := by
  obtain ⟨hi, hl, ho, hm, hb, hr, hp⟩ := hs
  cases step with
  | select n drop h =>
      unfold selectTarget
      split
      · exact ⟨fun _ => by simp, fun _ _ => Or.inr rfl, fun _ _ => Or.inl rfl,
          fun _ _ _ _ => rfl, hb, fun _ h => by simp at h, fun h => by simp at h⟩
      · split
        · refine ⟨fun hs => unpreviewed_ne_idle s (hi hs), ?_, ?_, ?_, hb,
            fun _ h => by simp at h, fun h => absurd h (unpreviewed_ne_preview s)⟩ <;>
            intros <;> simp [State.owe]
        · rename_i hrun
          refine ⟨fun hs => unpreviewed_ne_idle s (hi hs), ?_, ?_, ?_, hb,
            fun _ h => by simp at h, fun h => absurd h (unpreviewed_ne_preview s)⟩ <;>
            intro hr <;> simp_all
  | notice h =>
      refine ⟨hi, ?_, ?_, ?_, hb, hr, hp⟩ <;> intros <;> simp [State.owe]
  | begin h =>
      refine ⟨?_, ?_, ?_, ?_, ?_, ?_, ?_⟩
      · intro _; exact launch_phase_ne_idle s
      · intros; simp [beginRead, launch_reading]
      · intros; simp [beginRead, launch_reading]
      · intro _ t ht hne
        simp only [beginRead, launch_reading, launch_selected, Option.some.injEq] at ht hne
        exact absurd ht.symm hne
      · simp only [beginRead, launch_recent]; exact hb
      · intro t ht
        simp only [beginRead, launch_rows] at ht
        obtain ⟨h1, h2, h3, h4⟩ := hr t ht
        simp only [beginRead, launch_selected, launch_load, launch_shown]
        exact ⟨h1, launch_keeps_preview s h2 (by rw [h3, h1]), by rw [h1], h4⟩
      · intro h
        simp only [beginRead, launch_rows] at h ⊢
        exact hp (launch_preview s h)
  | complete target o h =>
      unfold finish
      by_cases hsel : target ≠ s.selected
      · simp only [hsel, ↓reduceIte, ne_eq, not_false_eq_true]
        refine ⟨fun hs => hi hs, ?_, ?_, fun _ _ h => by simp at h, ?_, hr, hp⟩
        · intro hrun _; exact Or.inr (hm hrun target h hsel)
        · intro hrun _; exact Or.inl (hm hrun target h hsel)
        · split
          · exact Nat.le_trans (forgetRecent_length _ _) hb
          · exact hb
      · have heq : target = s.selected := by simpa using hsel
        simp only [hsel, ↓reduceIte]
        subst heq
        cases o with
        | found =>
            exact ⟨fun _ => by simp, fun _ h => by simp at h, fun _ hne => absurd rfl hne,
              fun _ _ h => by simp at h, rememberRecent_length _ _, fun _ h => by simp at h,
              fun h => by simp at h⟩
        | missing =>
            exact ⟨fun _ => by simp, fun _ h => by simp at h, fun _ hne => absurd rfl hne,
              fun _ _ h => by simp at h, Nat.le_trans (forgetRecent_length _ _) hb,
              fun _ h => by simp at h, fun h => by simp at h⟩
        | waiting p hwp =>
            refine ⟨fun _ hpi => ?_, fun _ hpl => ?_, fun _ hne => absurd rfl hne,
              fun _ _ h => by simp at h, hb, fun _ h => by simp at h, fun hpp => ?_⟩
            · simp only at hpi; subst hpi; simp [Phase.isWaiting] at hwp
            · simp only at hpl
              rcases hpl with hpl | hpl | hpl <;> subst hpl <;>
                simp [Phase.isWaiting] at hwp
            · simp only at hpp; subst hpp; simp [Phase.isWaiting] at hwp
        | failed =>
            exact ⟨fun _ => by simp, fun _ h => by simp at h, fun _ hne => absurd rfl hne,
              fun _ _ h => by simp at h, hb, fun _ h => by simp at h, fun h => by simp at h⟩
        | refused =>
            exact ⟨fun _ => by simp, fun _ h => by simp at h, fun _ hne => absurd rfl hne,
              fun _ _ h => by simp at h, Nat.le_trans (forgetRecent_length _ _) hb,
              fun _ h => by simp at h, fun h => by simp at h⟩
        | mismatch =>
            exact ⟨fun _ => by simp, fun _ h => by simp at h, fun _ hne => absurd rfl hne,
              fun _ _ h => by simp at h, hb, fun _ h => by simp at h, fun h => by simp at h⟩
  | fire h =>
      refine ⟨hi, ?_, ?_, ?_, hb, hr, hp⟩ <;> intros <;> simp [State.owe]
  | elapse h =>
      exact ⟨hi, hl, ho, hm, hb, hr, hp⟩
  | retry =>
      refine ⟨?_, ?_, ?_, ?_, ?_, ?_, ?_⟩
      · intro _; exact launch_phase_ne_idle s
      · intros; simp [launch_reading]
      · intros; simp [launch_reading]
      · intro _ t ht hne
        simp only [launch_reading, launch_selected, Option.some.injEq] at ht hne
        exact absurd ht.symm hne
      · simp only [launch_recent]; exact hb
      · intro t ht
        simp only [launch_rows] at ht
        obtain ⟨h1, h2, h3, h4⟩ := hr t ht
        simp only [launch_selected, launch_load, launch_shown]
        exact ⟨h1, launch_keeps_preview s h2 (by rw [h3, h1]), by rw [h1], h4⟩
      · intro h
        simp only [launch_rows] at h ⊢
        exact hp (launch_preview s h)
  | drop =>
      exact ⟨hi, hl, ho, hm, hb,
        fun t h => ⟨(hr t h).1, (hr t h).2.1, (hr t h).2.2.1, by simp⟩, hp⟩
  | stop h =>
      refine ⟨fun hs => ?_, fun h => by simp [stopObserver] at h,
        fun h => by simp [stopObserver] at h, fun h => by simp [stopObserver] at h, hb,
        fun _ h => by simp [stopObserver] at h, fun h => ?_⟩
      · have := hi hs
        simp only [stopObserver] at this ⊢
        split <;> simp_all
      · simp only [stopObserver] at h
        split at h
        · cases h
        · rename_i hn; simp [State.reads, h] at hn
  | restart h =>
      refine ⟨hi, ?_, ?_, ?_, hb, hr, hp⟩ <;> intros <;> simp [State.owe]
  | forget t =>
      refine ⟨hi, hl, ho, hm, Nat.le_trans (forgetRecent_length _ _) hb, ?_, hp⟩
      intro u hu
      obtain ⟨hs, hp, hl, hn⟩ := hr u hu
      exact ⟨hs, hp, hl, by simp [hn]⟩
  | preview t ok h =>
      rcases landPreview_eq s t ok with he | ⟨hg, he⟩ <;> rw [he]
      · exact ⟨hi, hl, ho, hm, hb, hr, hp⟩
      · simp only [Bool.and_eq_true, beq_iff_eq, bne_iff_ne, ne_eq] at hg
        obtain ⟨⟨⟨⟨_, hsel⟩, hload⟩, hld⟩, hsh⟩ := hg
        refine ⟨fun _ => by simp, fun hrun _ => hl hrun (Or.inl hload), ho, hm, hb, ?_,
          fun _ => by simp⟩
        intro t' ht'
        simp only [Option.some.injEq] at ht'
        subst ht'
        exact ⟨hsel, rfl, hld, hsh⟩

theorem reachable_invariant {s : State} (h : Reachable s) : Invariant s := by
  induction h with
  | init n => exact invariant_initial n
  | step _ st ih => exact invariant_step ih st

/-! ## The drain loop's passes -/

theorem launch_busy (s : State) : (launch s).busy = s.busy := by
  unfold launch; split <;> rfl

theorem launch_window (s : State) : (launch s).window = s.window := by
  unfold launch; split <;> rfl

/-- A pass never runs with the burst window open: a request made during a pass
opens none, and a pass starts only once the window has passed. -/
def DrainInvariant (s : State) : Prop := s.busy = true → s.window = false

theorem owe_keeps_drain_invariant (s : State) (h : DrainInvariant s) : DrainInvariant s.owe := by
  intro hb
  simp only [State.owe, opensWindow] at hb ⊢
  simp [h hb, hb]

theorem drain_invariant_step {s t : State} (hs : DrainInvariant s) (step : Step s t) :
    DrainInvariant t := by
  cases step with
  | select n drop h =>
      unfold selectTarget
      split
      · exact owe_keeps_drain_invariant s hs
      · split
        · exact owe_keeps_drain_invariant s hs
        · exact hs
  | notice h => exact owe_keeps_drain_invariant s hs
  | begin h hb hw =>
      intro _
      simp [beginRead, launch_window, hw]
  | complete target o h =>
      intro hb
      unfold finish at hb
      split at hb
      · cases hb
      · cases o <;> cases hb
  | fire h => exact owe_keeps_drain_invariant _ hs
  | elapse h => intro _; rfl
  | retry =>
      intro hb
      simp only [launch_busy, launch_window] at hb ⊢
      exact hs hb
  | drop => exact hs
  | stop h => intro hb; simp [stopObserver] at hb
  | restart h => exact owe_keeps_drain_invariant _ hs
  | forget t => exact hs
  | preview t ok h =>
      rcases landPreview_eq s t ok with he | ⟨_, he⟩ <;> rw [he] <;> exact hs

theorem reachable_drain_invariant {s : State} (h : Reachable s) : DrainInvariant s := by
  induction h with
  | init n => intro hb; simp [initial] at hb
  | step _ st ih => exact drain_invariant_step ih st

/-- A request made while a pass runs does not join it: the read stays owed and
no window opens, so the pass that reads it starts as soon as the running pass
ends. -/
theorem request_during_pass_waits_for_it {s : State} (hs : Reachable s) (hb : s.busy = true) :
    s.owe.queued = true ∧ s.owe.window = false := by
  have := reachable_drain_invariant hs hb
  simp [State.owe, opensWindow, this, hb]

/-- An idle drain loop answers a request by opening its burst window: the read
waits for the window, which later requests join. -/
theorem request_while_idle_opens_window (s : State) (hb : s.busy = false) :
    s.owe.queued = true ∧ s.owe.window = true := by
  simp [State.owe, opensWindow, hb]

theorem launch_queued (s : State) : (launch s).queued = s.queued := by
  unfold launch; split <;> rfl

theorem landPreview_queued (s : State) (t : Nat) (ok : Bool) :
    (landPreview s t ok).queued = s.queued := by
  rcases landPreview_eq s t ok with he | ⟨_, he⟩ <;> rw [he]

theorem landPreview_fired (s : State) (t : Nat) (ok : Bool) :
    (landPreview s t ok).fired = s.fired := by
  rcases landPreview_eq s t ok with he | ⟨_, he⟩ <;> rw [he]

theorem finish_queued (s : State) (t : Nat) (o : Outcome) :
    (finish s t o).queued = s.queued := by
  unfold finish
  split
  · rfl
  · cases o <;> rfl

/-- An owed read is cleared only when a pass of the drain loop starts, which
needs the previous pass ended and the burst window passed, or when the observer
stops and drops its reads. -/
theorem owed_read_clears_only_when_a_pass_starts {s t : State} (step : Step s t)
    (hq : s.queued = true) (ht : t.queued = false) :
    (t = beginRead s ∧ s.busy = false ∧ s.window = false) ∨ t = stopObserver s := by
  cases step with
  | select n drop h =>
      unfold selectTarget at ht
      split at ht
      · simp [State.owe] at ht
      · split at ht
        · simp [State.owe] at ht
        · simp [hq] at ht
  | notice h => simp [State.owe] at ht
  | begin h hb hw => exact Or.inl ⟨rfl, hb, hw⟩
  | complete target o h => rw [finish_queued] at ht; simp [hq] at ht
  | fire h => simp [State.owe] at ht
  | elapse h => simp [hq] at ht
  | retry => simp only [launch_queued] at ht; simp [hq] at ht
  | drop => simp [hq] at ht
  | stop h => exact Or.inr rfl
  | restart h => simp [State.owe] at ht
  | forget t => simp [hq] at ht
  | preview t ok h => rw [landPreview_queued] at ht; simp [hq] at ht

/-- Every request is read by a pass that starts after it. A request leaves a
read owed (`State.owe`), and an owed read is cleared only by a pass that starts
later or by the observer stopping (`owed_read_clears_only_when_a_pass_starts`).
A request made while a pass runs is read by the next pass
(`request_during_pass_waits_for_it`), never by the running one, whose read may
have been taken before the request. -/
theorem every_request_is_owed_a_later_pass (s : State) : s.owe.queued = true := rfl

/-- A read whose selection moved while it ran leaves the moved selection's read
owed: the selection subscription queued it, so the drain loop needs no second
request of its own. -/
theorem moved_read_leaves_read_queued {s : State} (hs : Reachable s) (hrun : s.running = true)
    (t : Nat) (o : Outcome) (h : s.reading = some t) (hne : t ≠ s.selected) :
    (finish s t o).queued = true := by
  have := (reachable_invariant hs).2.2.2.1 hrun t h hne
  simp [finish, hne, this]

/-- A moved read may finish waiting before transport completion. Its dropped
answer has no effect on the screen; the same queued pass can begin without
another burst window. A late refusal still withdraws the old recent copy. -/
theorem moved_pass_ready {s : State} (hs : Reachable s) (hrun : s.running = true)
    (hb : s.busy = true) (t : Nat) (h : s.reading = some t) (hne : t ≠ s.selected) :
    Step (finish s t .failed) (beginRead (finish s t .failed)) := by
  apply Step.begin
  · exact moved_read_leaves_read_queued hs hrun t .failed h hne
  · simp [finish, hne]
  · simpa [finish, hne] using reachable_drain_invariant hs hb

theorem launch_fired (s : State) : (launch s).fired = false := by
  unfold launch; split <;> rfl

theorem finish_fired (s : State) (t : Nat) (o : Outcome) :
    (finish s t o).fired = s.fired := by
  unfold finish
  split
  · rfl
  · cases o <;> rfl

/-- A fired re-read is owed: its read stays queued until a read starts. -/
theorem fired_owes {s : State} (hs : Reachable s) (h : s.fired = true) : s.queued = true := by
  induction hs with
  | init n => simp [initial] at h
  | step _ st ih =>
      cases st with
      | select n drop hn =>
          unfold selectTarget at h ⊢
          split
          · rfl
          · split
            · rfl
            · rename_i h1 h2
              simp only [h1, h2, ↓reduceIte] at h
              exact ih h
      | notice => rfl
      | begin => simp [beginRead, launch_fired] at h
      | complete t o hr =>
          rw [finish_fired] at h; rw [finish_queued]; exact ih h
      | fire => rfl
      | elapse => exact ih h
      | retry => simp [launch_fired] at h
      | drop => exact ih h
      | stop => simp [stopObserver] at h
      | restart => rfl
      | forget => exact ih h
      | preview t ok hp =>
          rw [landPreview_fired] at h; rw [landPreview_queued]; exact ih h

/-- While the observer runs, nothing the selected session shows is silently
stuck: every status without an action has a read running, a read queued, a
re-read scheduled, or is the operational owner's blocker over the shown
session, or is the runtime connection's refusal in place of the failed
load. -/
theorem phase_has_exit {s : State} (hs : Reachable s) (hrun : s.running = true)
    (blocker : Option Blocker) (st : Status) (h : project (input s blocker) = some st)
    (hn : st.action = none) :
    s.reading.isSome ∨ s.queued = true ∨ s.timer = true ∨
      (s.shown = some s.selected ∧ blocker.isSome) ∨
      (s.phase = .failed ∧ ∃ b, blocker = some b ∧ b.refusesApp = true) := by
  obtain ⟨_, hl, ho, _, _, _, _⟩ := reachable_invariant hs
  rcases actionless_status_has_exit _ _ h hn with
    ⟨_, hp⟩ | hm | ⟨_, hr⟩ | ⟨hm, hb⟩ | ⟨_, hf, hb⟩
  · rcases hl hrun hp with h | h
    · exact Or.inl h
    · exact Or.inr (Or.inl h)
  · have hne : s.load ≠ some s.selected := by
      intro heq; simp [input, heq] at hm
    rcases ho hrun hne with h | h
    · exact Or.inr (Or.inl h)
    · exact Or.inl h
  · simp only [input, State.loadReread, Bool.or_eq_true, Bool.and_eq_true] at hr
    rcases hr with ((h | h) | h) | h
    · exact Or.inl h.1
    · rcases hl hrun (Or.inr (Or.inl (by simpa using h))) with h | h
      · exact Or.inl h
      · exact Or.inr (Or.inl h)
    · exact Or.inr (Or.inr (Or.inl h))
    · exact Or.inr (Or.inl (fired_owes hs h))
  · simp only [input, beq_iff_eq] at hm
    exact Or.inr (Or.inr (Or.inr (Or.inl ⟨hm, hb⟩)))
  · exact Or.inr (Or.inr (Or.inr (Or.inr ⟨hf, hb⟩)))

/-- When the client stops, the load it held names its next action: no read or
timer remains behind it, so the status is the retry action, the operational
owner's blocker over a shown session, or the runtime connection's refusal in
place of the failed load. That last status shows no session and offers no
action here: a stopped client reads nothing, and the refusal clears only
through the runtime connection's own model once the client runs and access is
restored. A selection made
while the client is stopped has no load of its own until the client runs
again; that status belongs to the client's lifecycle, outside this machine. -/
theorem stop_leaves_action {s : State} (hs : Reachable s)
    (hload : s.load = some s.selected) (blocker : Option Blocker) (st : Status)
    (h : project (input (stopObserver s) blocker) = some st) (hn : st.action = none) :
    ((stopObserver s).shown = some s.selected ∧ blocker.isSome) ∨
      ((stopObserver s).phase = .failed ∧ ∃ b, blocker = some b ∧ b.refusesApp = true) := by
  obtain ⟨hi, _, _, _, _, _, _⟩ := reachable_invariant hs
  have hidle := hi (by simp [hload])
  rcases actionless_status_has_exit _ _ h hn with
    ⟨_, hp⟩ | hm | ⟨_, hr⟩ | ⟨hm, hb⟩ | ⟨_, hf, hb⟩
  · simp only [input, stopObserver] at hp
    split at hp <;> simp_all [State.reads]
  · simp [input, stopObserver, hload] at hm
  · simp only [input, stopObserver, State.loadReread] at hr
    split at hr <;> simp_all [State.reads]
  · simp only [input, stopObserver, beq_iff_eq] at hm
    exact Or.inl ⟨hm, hb⟩
  · exact Or.inr ⟨hf, hb⟩

/-- A waiting phase of the selected load with nothing running or scheduled,
and no session shown, names its next action. -/
theorem waiting_without_reread_offers_retry (i : Input) (hsel : i.selected = true)
    (hl : i.loadMatches = true) (hs : i.sessionMatches = false)
    (hw : i.phase.isWaiting = true) (hr : i.reread = false) :
    (project i).bind (·.action) = some .retryLocal := by
  obtain ⟨selected, sessionMatches, loadMatches, phase, error, found, reread, blocker⟩ := i
  simp only at hsel hl hs hw hr
  subst hsel hl hs hr
  cases phase <;>
    simp_all [project, Phase.isWaiting, waitingStatus, followUpAction]

/-- The re-read budget is finite: a session that keeps answering `pending`
stops being re-read and offers its action. -/
theorem waiting_rereads_are_bounded (budget : Nat) :
    rereadArmed budget = false ↔ budget = 0 := by
  simp [rereadArmed]

/-- A reply for another session fails visibly rather than staying `loading`. -/
theorem mismatched_reply_fails (s : State) :
    (finish s s.selected .mismatch).phase = .failed ∧
      (finish s s.selected .mismatch).reading = none := by
  simp [finish]

/-! ## Recent reads -/

/-- A shown recent read always has a way out: while the observer runs, its
read is running or owed, and stopping the observer fails it visibly. -/
theorem cached_has_exit {s : State} (hs : Reachable s) (hrun : s.running = true)
    (hc : s.phase = .cached) : s.reading.isSome = true ∨ s.queued = true :=
  (reachable_invariant hs).2.1 hrun (Or.inr (Or.inl hc))

/-- Stopping the observer leaves no shown recent read and no `cached` load. -/
theorem stop_clears_cached (s : State) (hc : s.phase = .cached) :
    (stopObserver s).phase = .failed ∧ (stopObserver s).shown = none := by
  simp [stopObserver, State.unconfirmed, State.reads, hc]

/-- A read of the selection settles its load as `loaded`, `failed` (a refusal
included) or a waiting phase, so a `cached` load never outlives its read. -/
theorem read_resolves (s : State) (o : Outcome) :
    (finish s s.selected o).phase = .loaded ∨ (finish s s.selected o).phase = .failed ∨
      (finish s s.selected o).phase.isWaiting = true := by
  cases o with
  | waiting p hp => simp [finish]; exact Or.inr (Or.inr hp)
  | _ => simp [finish]

/-- A shown recent read stays on screen only when its read confirms the
session: any other outcome leaves the screen as it would be without the copy. -/
theorem cached_copy_needs_confirmation (s : State) (o : Outcome) (hc : s.phase = .cached)
    (hshown : (finish s s.selected o).shown = some s.selected) : o = .found := by
  cases o <;> simp [finish, State.unconfirmed, hc] at hshown ⊢

/-- A refused read withdraws the target's recent read, even when the selection
has moved on, and clears the session from the screen when it is selected. -/
theorem refused_read_clears (s : State) (t : Nat) :
    t ∉ (finish s t .refused).recent ∧
      (t = s.selected → (finish s t .refused).shown = none) := by
  constructor
  · unfold finish
    split
    · simpa [Outcome.withdraws] using not_mem_forgetRecent t s.recent
    · simpa using not_mem_forgetRecent t s.recent
  · intro h; subst h; simp [finish]

/-- A published change of client or of the selected target's observed scope
(node removed or refused, access withdrawn, or a different listed session key)
retires that presentation just like a refused read. A missing session summary
or a transport outage alone is not such a change. A listed null requester is
part of the key. The fence covers the full read, preview, live patch, page and
reload continuation. Even after a regrant and fresh reads (`later`), none can
publish a result from the withdrawn generation. -/
theorem withdrawal_fences_reads (s : ClientObservationOrdering.View State)
    (later : ClientObservationOrdering.View State) (result : State) :
    let t := s.value.selected
    let retired := ClientObservationOrdering.select s (finish s.value t .refused)
    t ∉ retired.value.recent ∧ retired.value.shown = none ∧ retired.value.rows = none ∧
      retired.value.phase = .failed ∧
      (retired.epoch ≤ later.epoch → ClientObservationOrdering.finish later s.epoch result = later) := by
  refine ⟨(refused_read_clears s.value _).1, (refused_read_clears s.value _).2 rfl,
    ?_, ?_, ?_⟩
  · simp [ClientObservationOrdering.select, finish]
  · simp [ClientObservationOrdering.select, finish]
  · intro h
    exact ClientObservationOrdering.older_epoch_cannot_commit later s.epoch result h

/-- A foreground pass on an already shown load only refreshes it; the list
can start beside it without opening a preview. Withdrawal winning the race
fences the refresh (`withdrawal_fences_reads`). If the refresh wins instead,
withdrawal still removes the target from the screen and recent reads. -/
theorem foreground_refresh (s : State) (h : s.refreshes = true) (o : Outcome) :
    let pass := beginRead s
    let answered := finish pass s.selected o
    let retired := finish answered s.selected .refused
    pass.shown = s.shown ∧ pass.load = s.load ∧ pass.previewing = none ∧
      retired.shown = none ∧ s.selected ∉ retired.recent := by
  have same : (finish (beginRead s) s.selected o).selected = s.selected := by
    cases o <;> simp [beginRead, launch, h, finish]
  exact ⟨by simp [beginRead, launch, h], by simp [beginRead, launch, h],
    by simp [beginRead, launch, h], (refused_read_clears _ _).2 same.symm,
    (refused_read_clears _ _).1⟩

/-- A read that lands after the selection moved leaves the screen and the load
as they are: it never writes into the session shown now. -/
theorem moved_read_keeps_screen (s : State) (t : Nat) (o : Outcome) (h : t ≠ s.selected) :
    (finish s t o).shown = s.shown ∧ (finish s t o).load = s.load ∧
      (finish s t o).phase = s.phase := by
  simp [finish, h]

/-- Selecting a target shows no recent read but its own: what is shown after
the move is the new selection's recent read or what was already shown. -/
theorem select_shows_only_its_own (s : State) (n : Nat) (drop : Bool) (m : Nat)
    (h : (selectTarget s n drop).shown = some m) : m = n ∨ s.shown = some m := by
  unfold selectTarget at h
  split at h
  · simp only [Option.some.injEq] at h; exact Or.inl h.symm
  · split at h <;>
    · simp only at h
      split at h
      · cases h
      · exact Or.inr h

/-- The recent reads never exceed their bound. -/
theorem recent_bounded {s : State} (hs : Reachable s) : s.recent.length ≤ cacheBound :=
  (reachable_invariant hs).2.2.2.2.1

/-! ## Drawn rows -/

/-- The newest rows are asked for only by a read that starts a `loading` load
of the selection while the observer runs and the session is not on screen: a
refresh, a waiting phase's re-read, a recent read's read and a read of a shown
session ask for none. -/
theorem preview_asked_only_cold (s : State) (t : Nat) (h : (launch s).previewing = some t) :
    t = s.selected ∧ s.running = true ∧ (launch s).phase = .loading ∧
      s.shown ≠ some s.selected := by
  unfold launch at h ⊢
  split at h
  · cases h
  · rename_i hr
    rw [if_neg hr]
    split at h
    · rename_i hc
      simp only [Option.some.injEq] at h
      simp only [Bool.and_eq_true, beq_iff_eq, bne_iff_ne, ne_eq] at hc
      exact ⟨h.symm, hc.1.1, hc.1.2, hc.2⟩
    · cases h

/-- Rows are drawn only for the selection, for its load, while its session is
not on screen. -/
theorem rows_only_of_selection {s : State} (hs : Reachable s) (t : Nat) (h : s.rows = some t) :
    t = s.selected ∧ s.phase = .preview ∧ s.load = some t ∧ s.shown ≠ some t :=
  (reachable_invariant hs).2.2.2.2.2.1 t h

/-- Drawn rows always have a way out: while the observer runs, their session's
read is running or owed, and that read settles the phase. -/
theorem preview_has_exit {s : State} (hs : Reachable s) (hrun : s.running = true)
    (hp : s.phase = .preview) : s.reading.isSome = true ∨ s.queued = true :=
  (reachable_invariant hs).2.1 hrun (Or.inr (Or.inr hp))

/-- Stopping the observer clears drawn rows and fails their load visibly. -/
theorem stop_clears_preview (s : State) (hp : s.phase = .preview) :
    (stopObserver s).rows = none ∧ (stopObserver s).phase = .failed := by
  simp [stopObserver, State.reads, hp]

/-- The session's read settles as it would have without the drawn rows: they
are replaced, never merged into what is shown. -/
theorem preview_settles_as_loading (s : State) (o : Outcome) (hp : s.phase = .preview) :
    finish s s.selected o = finish { s with phase := .loading, rows := none } s.selected o ∧
      (finish s s.selected o).rows = none := by
  cases o <;> simp [finish, State.unconfirmed, hp]

/-- An answer for rows no longer wanted changes nothing but the answered
request: one whose selection moved, one that lands after the session's read
settled, and a failed or refused one. -/
theorem late_preview_dropped (s : State) (t : Nat) (ok : Bool) :
    (t ≠ s.selected → landPreview s t ok = { s with previewing := none }) ∧
      (∀ o, landPreview (finish s s.selected o) t ok =
        { finish s s.selected o with previewing := none }) ∧
      landPreview s t false = { s with previewing := none } := by
  have dropped : ∀ (s : State) (ok : Bool), (ok && t == s.selected && s.phase == .loading &&
      s.load == some t && s.shown != some t) = false →
      landPreview s t ok = { s with previewing := none } := by
    intro s ok hg
    unfold landPreview
    dsimp only
    rw [if_neg (by simp only [hg]; decide)]
  refine ⟨fun h => dropped s ok ?_, fun o => dropped _ ok ?_, dropped s false (by simp)⟩
  · have : (t == s.selected) = false := by simpa using h
    simp [this]
  · have hl : (finish s s.selected o).phase ≠ .loading := by
      intro hl
      rcases read_resolves s o with h | h | h <;> rw [hl] at h <;> simp [Phase.isWaiting] at h
    simp [hl]

/-- While rows are drawn the session is not the one shown, and the projection
is the preview status, which offers no action, whatever the operational owner
says. That the screen offers no send, stop, queue or Goal beside the rows is
the desktop's (`session-preview.test.tsx`). -/
theorem preview_offers_no_action {s : State} (hs : Reachable s) (hp : s.phase = .preview)
    (blocker : Option Blocker) :
    (input s blocker).sessionMatches = false ∧ project (input s blocker) = some previewStatus := by
  obtain ⟨_, _, _, _, _, hr, hrows⟩ := reachable_invariant hs
  obtain ⟨t, ht⟩ := Option.isSome_iff_exists.mp (hrows hp)
  obtain ⟨hsel, _, hload, hshown⟩ := hr t ht
  subst hsel
  have hm : (s.shown == some s.selected) = false := by simpa using hshown
  refine ⟨by simp [input, hm], ?_⟩
  simp [project, input, hm, hload, hp]

end ClientSessionLoad
