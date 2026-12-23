import Proofs.Clients.ClientShell.SessionTurn
import Proofs.Clients.ClientShell.OptimisticSend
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

inductive Control where
  | hidden | available | stopping
  deriving DecidableEq, Repr

/-- A submission tracks its own receipt. Only a displayed, nonterminal request
can be interrupted, even while the shell waits for a different request. -/
def target (latest : Option RequestId) (turn : Option ClientTurnState) : Option RequestId :=
  if turn.any (fun t => !t.isTerminal) then latest else none

def control (phase : Phase) (turn : ClientTurnState) (requested observed : Bool) : Control :=
  if phase == .blocked || phase == .idle || turn.isTerminal then .hidden
  else if requested || observed then .stopping else .available

inductive ComposerAction where
  | send | stop | stopping | steer | queue
  deriving DecidableEq, Repr

/-- The primary button and Enter share the same delivery. An empty
composer never turns Enter into an interrupt. Only a claimed turn still
accepting input offers a choice between steering and queueing. -/
def composerAction (button : Control) (running draft preferSteer : Bool) : ComposerAction :=
  match button with
  | .hidden => .send
  | .stopping => if draft then .queue else .stopping
  | .available =>
    if !draft then .stop
    else if running && preferSteer then .steer else .queue

def acceptsPress (pressed current : ComposerAction) (sameOwner repeated : Bool) : Bool :=
  sameOwner && !repeated && pressed == current

theorem press_cannot_retarget (pressed current : ComposerAction) (sameOwner repeated : Bool)
    (h : acceptsPress pressed current sameOwner repeated) :
    sameOwner ∧ repeated = false ∧ pressed = current := by
  simpa [acceptsPress, and_assoc] using h

theorem steer_only_into_running_turn (button : Control) (running draft preferSteer : Bool)
    (h : composerAction button running draft preferSteer = .steer) :
    button = .available ∧ running ∧ draft ∧ preferSteer := by
  cases button <;> cases running <;> cases draft <;> cases preferSteer <;> simp_all [composerAction]

theorem empty_composer_keeps_stop (running preferSteer : Bool) :
    composerAction .available running false preferSteer = .stop := rfl

structure Identity where
  node : NodeDid
  session : SessionId
  request : RequestId
  deriving DecidableEq, Repr

structure Route where
  owner : Option Identity
  button : Control
  deriving DecidableEq, Repr

/-- Both rendering and dispatch use this projection. The view waiting for a
send receipt cannot use that receipt as evidence of ownership. -/
def route (phase : Phase) (node : NodeDid) (session : SessionId) (latest : Option RequestId)
    (turn : Option ClientTurnState) (requested : List Identity) (observed : Bool) : Route :=
  match target latest turn, turn with
  | some request, some state =>
    let owner : Identity := ⟨node, session, request⟩
    let button := control phase state (requested.contains owner) observed
    ⟨if button == .hidden then none else some owner, button⟩
  | _, _ => ⟨none, .hidden⟩

theorem unseen_is_never_a_target (phase : Phase) (node : NodeDid) (session : SessionId)
    (turn : Option ClientTurnState) (requested : List Identity) (observed : Bool) :
    route phase node session none turn requested observed = ⟨none, .hidden⟩ := by
  simp [route, target]

theorem already_requested_is_stopping (owner : Identity) (held : List Identity)
    (h : owner ∈ held) (observed : Bool) :
    route .submitting owner.node owner.session (some owner.request) (some .running)
      held observed = ⟨some owner, .stopping⟩ := by
  cases owner
  simp_all [route, target, control, ClientTurnState.isTerminal, List.contains_iff_mem]

theorem submitting_preserves_stop (turn : ClientTurnState) (hlive : turn.isTerminal = false) :
    control .submitting turn false false = .available := by simp [control, hlive]

theorem terminal_has_no_target (latest : Option RequestId) (turn : ClientTurnState)
    (h : turn.isTerminal = true) : target latest (some turn) = none := by
  simp [target, h]

theorem stop_until_observation (phase : Phase) (turn : ClientTurnState)
    (h : control phase turn false false = .available) (observed : Bool) :
    control phase turn true observed = .stopping := by
  unfold control at *
  split <;> simp_all

/-- A key already handled by the editor, composition, a modified shortcut or
a held key cannot interrupt a new turn. -/
def acceptsEscape (handled composing modified repeated : Bool) : Bool :=
  !(handled || composing || modified || repeated)

theorem held_escape_never_stops_successor (handled composing modified : Bool) :
    acceptsEscape handled composing modified true = false := by
  simp [acceptsEscape]

/-- Refreshes of the same request can trail the interrupt. A terminal
observation settles it. A distinct owner starts with its own feedback. -/
def preserveFeedback (sameOwner settled observed incomingTerminal incomingObserved : Bool) : Bool :=
  sameOwner && !incomingTerminal && (settled || (observed && !incomingObserved))

theorem terminal_never_reopens (seen incoming : Bool) :
    preserveFeedback true true seen false incoming = true := rfl

theorem successor_starts_fresh (ended seen terminal incoming : Bool) :
    preserveFeedback false ended seen terminal incoming = false := rfl

inductive SteerAction where
  | hidden | resolve | deliver
  deriving DecidableEq, Repr

/-- A local send receipt can ask for a fresh queue read. Only a matching
physical entry with an admissible prefix can authorize delivery. -/
def steerAction (running localQueue listed compatible : Bool) : SteerAction :=
  if !running then .hidden
  else if listed then (if compatible then .deliver else .hidden)
  else if localQueue then .resolve else .hidden

theorem steer_requires_live_prefix (running sent listed compatible : Bool)
    (h : steerAction running sent listed compatible = .deliver) :
    running && listed && compatible := by
  cases running <;> cases sent <;> cases listed <;> cases compatible <;>
    simp_all [steerAction]

/-- Compare only revisions in the same projection. A terminal observation
is stronger than an interim live read for the same request. -/
def staleTip (comparable older terminalAdvance : Bool) : Bool :=
  comparable && older && !terminalAdvance

/-- A text-only read cannot carry a new tool. An advancing store without
a text patch, or a change of turn, calls for an earlier reconciliation. -/
def refreshSoon (turnChanged advanced textChanged : Bool) : Bool :=
  turnChanged || (advanced && !textChanged)

theorem tools_get_a_read : refreshSoon false true false = true := rfl
theorem streaming_stays_coalesced (advanced : Bool) :
    refreshSoon false advanced true = false := by cases advanced <;> rfl

inductive Placement where
  | transcript | queue | optimistic | absent
  deriving DecidableEq, Repr

inductive LocalInput where
  | none | direct | queued
  deriving DecidableEq, Repr

/-- The transcript supersedes both kinds of local copy. A queued input keeps
its tray slot across a handoff until the node names this particular input. -/
def placement (published folded current listed editable : Bool) (source : LocalInput) : Placement :=
  if published || folded || current then .transcript
  else if ClientOptimisticSend.inStrip .confirmed false none (listed || editable || source == .queued)
    then .queue
  else if source == .direct then .optimistic else .absent

theorem pending_survives_handoff : placement false false false false false .queued = .queue := rfl

theorem no_second_copy (folded current listed editable : Bool) (source : LocalInput) :
    placement true folded current listed editable source = .transcript := rfl

theorem claim_retires_queue (published folded listed editable : Bool) (source : LocalInput) :
    placement published folded true listed editable source = .transcript := by
  simp [placement]

theorem displayed_active_owner_is_interrupt_target (sid : SessionId) (node : NodeDid)
    (agent : Option AgentDid) (rows : List SessionTurn.Row) (selected owner : SessionTurn.Row)
    (hterminal : (SessionTurn.turnOf rows (SessionTurn.replacementOf rows selected)).state = .terminal)
    (howner : ((SessionTurn.displayCandidates rows selected).reverse.find?
      (fun row => (row.requester == selected.requester && row.publicInput) &&
        row.state == .active)) = some owner) :
    target (SessionTurn.observe sid node agent rows selected).latestObservedRequest
      (SessionTurn.observe sid node agent rows selected).latestTurn = some owner.request := by
  obtain ⟨hrequest, hturn, _⟩ :=
    SessionTurn.active_owner_remains_observable sid node agent rows selected owner hterminal howner
  simp [hrequest, hturn, target, ClientTurnState.isTerminal]

theorem observed_nonterminal_is_interruptible
    (s : ShellState) (store : LocalStore) (ctx : SubmitContext)
    (sid : SessionId) (obs : SessionObservation) (request : RequestId)
    (turn : ClientTurnState) (hlive : turn.isTerminal = false)
    (hclient : ctx.clientAvailable = true)
    (hnode : s.selection.node.isSome = true)
    (hw : s.workflow = .idle)
    (hsel : s.selection.session = some sid)
    (hfind : store.find sid = some obs)
    (hagent : agentMismatch store sid ctx.requestedAgent = false)
    (hrequest : obs.latestObservedRequest = some request)
    (hturn : obs.latestTurn = some turn) :
    control (phaseOf s.workflow (projectSendDecision s store ctx)) turn false false = .available ∧
    target obs.latestObservedRequest obs.latestTurn = some request := by
  have hqueue := nonterminal_turn_queues s store ctx sid obs request turn
    hclient hnode hw hsel hfind hagent hrequest hturn hlive
  simp [phaseOf, hw, hqueue, control, target, hrequest, hturn, hlive]

end ClientShell.InterruptControl
