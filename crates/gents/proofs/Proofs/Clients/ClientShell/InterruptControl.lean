import Proofs.Clients.ClientShell.SessionTurn
import Proofs.Clients.ClientShell.Submission

namespace ClientShell.InterruptControl

inductive Phase where
  | idle | submitting | awaiting | active | blocked
  deriving DecidableEq, Repr

def phaseOf (workflow : SubmissionWorkflow) (decision : SendDecision) : Phase :=
  match workflow with
  | .submitting _ _ => .submitting
  | .awaiting _ _ => .awaiting
  | .blocked _ => .blocked
  | .idle => match decision with
    | .ready => .idle
    | .queue _ => .active
    | .blocked _ => .blocked

/-- Sending a follow-up does not revoke control of a running turn. -/
def showStop (active submitting running : Bool) : Bool :=
  active || (submitting && running)

def visible (phase : Phase) (turn : Option ClientTurnState) : Bool :=
  showStop (phase == .awaiting || phase == .active) (phase == .submitting)
    (turn == some .running)

theorem submitting_preserves_stop : visible .submitting (some .running) = true := rfl

def target (tracked latest : Option RequestId) (turn : Option ClientTurnState) :
    Option RequestId :=
  match latest, turn with
  | some request, some state => if state.isTerminal then tracked else some request
  | _, _ => tracked

/-- A key already handled by the editor, composition, a modified shortcut or
a held key cannot interrupt a new turn. -/
def acceptsEscape (handled composing modified repeated : Bool) : Bool :=
  !(handled || composing || modified || repeated)

theorem held_escape_never_stops_successor (handled composing modified : Bool) :
    acceptsEscape handled composing modified true = false := by
  simp [acceptsEscape]

def stopPending (inFlight hasTarget requestedHere observedHere : Bool) : Bool :=
  inFlight && hasTarget && (requestedHere || observedHere)

def stopping (inFlight : Bool) (request latest : Option RequestId)
    (interruptObserved : Bool) (requested : Option RequestId) : Bool :=
  stopPending inFlight request.isSome (requested == request)
    (latest == request && interruptObserved)

/-- A handoff can detach a user's still-pending input from the displayed
turn. Only the runtime's editable queue entries identify additional user
messages. A folded input already belongs to a turn. -/
def showPendingInput (editable listed folded current : Bool) : Bool :=
  editable && !listed && !folded && !current

theorem pending_survives_handoff : showPendingInput true false false false = true := rfl

theorem no_second_copy (editable folded current : Bool) :
    showPendingInput editable true folded current = false := by
  simp [showPendingInput]

theorem active_target_wins (tracked : Option RequestId) (request : RequestId)
    (turn : ClientTurnState) (h : turn.isTerminal = false) :
    target tracked (some request) (some turn) = some request := by
  simp [target, h]

theorem terminal_target_uses_tracked (tracked : Option RequestId) (request : RequestId)
    (turn : ClientTurnState) (h : turn.isTerminal = true) :
    target tracked (some request) (some turn) = tracked := by
  simp [target, h]

theorem inactive_clears_stopping (request latest requested : Option RequestId)
    (interruptObserved : Bool) :
    stopping false request latest interruptObserved requested = false := by
  simp [stopping, stopPending]

theorem previous_stop_does_not_mark_new_owner (request old : RequestId)
    (latest : Option RequestId) (h : request ≠ old) :
    stopping true (some request) latest false (some old) = false := by
  simp [stopping, stopPending, h, Ne.symm h]

theorem displayed_active_owner_is_interrupt_target (sid : SessionId) (node : NodeDid)
    (agent : Option AgentDid) (rows : List SessionTurn.Row) (selected owner : SessionTurn.Row)
    (tracked : Option RequestId)
    (hterminal : (SessionTurn.turnOf rows (SessionTurn.replacementOf rows selected)).state = .terminal)
    (howner : ((SessionTurn.displayCandidates rows selected).reverse.find?
      (fun row => (row.requester == selected.requester && row.publicInput) &&
        row.state == .active)) = some owner) :
    target tracked (SessionTurn.observe sid node agent rows selected).latestObservedRequest
      (SessionTurn.observe sid node agent rows selected).latestTurn = some owner.request := by
  obtain ⟨hrequest, hturn, _⟩ :=
    SessionTurn.active_owner_remains_observable sid node agent rows selected owner hterminal howner
  simp [hrequest, hturn, target, ClientTurnState.isTerminal]

theorem observed_running_is_interruptible
    (s : ShellState) (store : LocalStore) (ctx : SubmitContext)
    (sid : SessionId) (obs : SessionObservation) (request : RequestId)
    (tracked : Option RequestId)
    (hclient : ctx.clientAvailable = true)
    (hnode : s.selection.node.isSome = true)
    (hw : s.workflow = .idle)
    (hsel : s.selection.session = some sid)
    (hfind : store.find sid = some obs)
    (hagent : agentMismatch store sid ctx.requestedAgent = false)
    (hrequest : obs.latestObservedRequest = some request)
    (hturn : obs.latestTurn = some .running) :
    visible (phaseOf s.workflow (projectSendDecision s store ctx)) obs.latestTurn = true ∧
    target tracked obs.latestObservedRequest obs.latestTurn = some request := by
  have hqueue := nonterminal_turn_queues s store ctx sid obs request .running
    hclient hnode hw hsel hfind hagent hrequest hturn (by rfl)
  simp [phaseOf, hw, hqueue, visible, showStop, target, hrequest, hturn, ClientTurnState.isTerminal]

end ClientShell.InterruptControl
