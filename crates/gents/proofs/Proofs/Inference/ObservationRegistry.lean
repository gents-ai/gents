namespace ObservationRegistry

/-! The activity registry of one inference key (`gents-inference`'s
`InferenceObservationRegistry`). A request opens the entry for its key, and no
second request opens while it is live. Each tool call of the live request is
activity until that call closes, and closing one call leaves the others. A
request's end removes the entry with its tool calls. A tool call is fenced by
the request it was opened under: once that request has ended, its close cannot
touch an entry a later request opened for the same key.

The entry also holds the latest provider observation, fenced by its turn and
attempt. A refusal only buying usage credits settles names the refused model. It
stands from the retry that reports it through the attempts that follow in the
same turn, until the provider accepts one of them, a later turn starts or
another failure replaces it. Sending an attempt is not an answer: the refusal
stands while the request waits for one, and an answer that refuses is settled,
never accepted. The refusal belongs to the request, whose model is fixed when it
runs, so no configuration change is an action here.

Premises outside this model: a request label opens at most once per trace, and
tool call ids are unique among the open calls of a request, since the provider
assigns them. Time is outside the model; every open tool call is fresh, which is
the state the registry reports within its silence window, and so is every active
attempt. An attempt is observed at most once per request, turn and number. -/

inductive Activity where
  | awaitingProvider
  | waiting
  | working
  | retrying
  | creditsRequired
  | compacting
  deriving DecidableEq, Repr

inductive Observation where
  | unobserved
  /-- `carried` is the refusal that stood when the attempt began. -/
  | attempting (active accepted : Bool) (carried : Option String)
  | retrying (refused : Option String)
  deriving DecidableEq, Repr

structure Entry where
  request : Nat
  tools : List String
  compactions : Nat := 0
  turn : Nat := 0
  attempt : Nat := 0
  observation : Observation := .unobserved
  deriving DecidableEq, Repr

structure Report where
  activity : Activity
  refusedModel : Option String
  deriving DecidableEq, Repr

abbrev State := Option Entry

inductive Action where
  | openRequest (request : Nat)
  | closeRequest (request : Nat)
  | beginCompaction (request : Nat)
  | endCompaction (request : Nat)
  | openTool (request : Nat) (tool : String)
  | closeTool (request : Nat) (tool : String)
  | attempt (request turn attempt : Nat)
  | send (request turn attempt : Nat)
  | accept (request turn attempt : Nat)
  | settle (request turn attempt : Nat)
  | retry (request turn attempt : Nat) (refused : Option String)
  deriving DecidableEq, Repr

def insertTool (tool : String) (tools : List String) : List String :=
  if tool ∈ tools then tools else tool :: tools

def removeTool (tool : String) (tools : List String) : List String :=
  tools.filter (fun other => other != tool)

def Observation.refusal : Observation → Option String
  | .unobserved => none
  | .attempting _ accepted carried => if accepted then none else carried
  | .retrying refused => refused

/-- An observation older than the entry's turn and attempt is dropped. -/
def Entry.observes (entry : Entry) (turn attempt : Nat) : Bool :=
  entry.turn < turn || (entry.turn == turn && entry.attempt ≤ attempt)

def Entry.observe (entry : Entry) (turn attempt : Nat) (observation : Observation) : Entry :=
  if entry.observes turn attempt then { entry with turn, attempt, observation } else entry

/-- What the transport reports of an attempt reaches the entry only while that
attempt is the one observed. -/
def Entry.progress (entry : Entry) (turn attempt : Nat)
    (next : Bool → Option String → Observation) : Entry :=
  match entry.observation with
  | .attempting _ accepted carried =>
    if entry.turn = turn ∧ entry.attempt = attempt then
      { entry with observation := next accepted carried }
    else entry
  | _ => entry

def onRequest (state : State) (request : Nat) (change : Entry → Entry) : State :=
  state.map fun entry => if entry.request = request then change entry else entry

def step (state : State) : Action → State
  | .openRequest request =>
    match state with
    | none => some { request, tools := [] }
    | some entry => some entry
  | .closeRequest request =>
    match state with
    | none => none
    | some entry => if entry.request = request then none else some entry
  | .beginCompaction request =>
    onRequest state request fun entry => { entry with compactions := entry.compactions + 1 }
  | .endCompaction request =>
    onRequest state request fun entry => { entry with compactions := entry.compactions - 1 }
  | .openTool request tool =>
    match state with
    | none => none
    | some entry =>
      if entry.request = request then some { entry with tools := insertTool tool entry.tools }
      else some entry
  | .closeTool request tool =>
    match state with
    | none => none
    | some entry =>
      if entry.request = request then some { entry with tools := removeTool tool entry.tools }
      else some entry
  | .attempt request turn attempt =>
    onRequest state request fun entry =>
      entry.observe turn attempt (.attempting false false
        (if entry.turn = turn then entry.observation.refusal else none))
  | .send request turn attempt =>
    onRequest state request fun entry => entry.progress turn attempt (.attempting true)
  | .accept request turn attempt =>
    onRequest state request fun entry =>
      entry.progress turn attempt fun _ carried => .attempting true true carried
  | .settle request turn attempt =>
    onRequest state request fun entry => entry.progress turn attempt (.attempting false)
  | .retry request turn attempt refused =>
    onRequest state request fun entry => entry.observe turn attempt (.retrying refused)

def Observation.activity (observation : Observation) : Activity :=
  if observation.refusal.isSome then .creditsRequired
  else match observation with
    | .unobserved => .awaitingProvider
    | .attempting active _ _ => if active then .working else .waiting
    | .retrying _ => .retrying

/-- Compaction spans the reduction future, including local reductions without a
provider call. Dropping the last scope exposes the underlying activity again.
Each end is paired with one start on the same physical request. -/
def Entry.report (entry : Entry) : Report :=
  if entry.compactions > 0 then ⟨.compacting, none⟩
  else if entry.tools.isEmpty then ⟨entry.observation.activity, entry.observation.refusal⟩
  else ⟨.working, none⟩

def project (state : State) : Option Report := state.map Entry.report

def replay : State → List Action → List (Option Report)
  | _, [] => []
  | state, action :: rest =>
    let next := step state action
    project next :: replay next rest

theorem closing_request_ends_its_activity (entry : Entry) :
    project (step (some entry) (.closeRequest entry.request)) = none := by
  simp [step, project]

theorem stale_tool_close_is_inert (entry : Entry) (request : Nat) (tool : String)
    (h : entry.request ≠ request) :
    step (some entry) (.closeTool request tool) = some entry := by
  simp [step, h]

/-- Sending an attempt and losing it leave the refusal as it was. -/
theorem unanswered_progress_keeps_the_refusal (entry : Entry) (turn attempt : Nat)
    (active : Bool) :
    (entry.progress turn attempt (.attempting active)).observation.refusal =
      entry.observation.refusal := by
  unfold Entry.progress
  split
  · next h => split <;> simp [h, Observation.refusal]
  · rfl

theorem acceptance_ends_the_refusal (entry : Entry) (active accepted : Bool)
    (carried : Option String) (h : entry.observation = .attempting active accepted carried) :
    (entry.progress entry.turn entry.attempt
      fun _ carried => .attempting true true carried).observation.refusal = none := by
  simp [Entry.progress, h, Observation.refusal]

theorem stale_observation_is_inert (entry : Entry) (turn attempt : Nat)
    (observation : Observation) (h : entry.observes turn attempt = false) :
    entry.observe turn attempt observation = entry := by
  simp [Entry.observe, h]

/-- A refused model is reported exactly with the activity that asks for credits. -/
theorem refused_model_is_reported_with_its_activity (entry : Entry) :
    entry.report.refusedModel.isSome ↔ entry.report.activity = .creditsRequired := by
  unfold Entry.report
  split
  · simp
  split
  · cases h : entry.observation with
    | unobserved => simp [Observation.activity, Observation.refusal]
    | attempting active accepted carried =>
      cases active <;> cases accepted <;> cases carried <;>
        simp [Observation.activity, Observation.refusal]
    | retrying refused => cases refused <;> simp [Observation.activity, Observation.refusal]
  · simp

theorem late_compaction_end_is_inert (entry : Entry) (old : Nat) (h : entry.request ≠ old) :
    step (some entry) (.endCompaction old) = some entry := by simp [step, onRequest, h]

def activities (actions : List Action) : List (Option Activity) :=
  (replay none actions).map (Option.map Report.activity)

theorem concurrent_calls_are_removed_per_call :
    activities [.openRequest 0, .openTool 0 "first", .openTool 0 "second",
      .closeTool 0 "first", .closeTool 0 "second", .closeRequest 0] =
    [some .awaitingProvider, some .working, some .working, some .working,
      some .awaitingProvider, none] := by
  decide

theorem handed_off_tool_is_fenced_from_its_replacement :
    activities [.openRequest 0, .openTool 0 "call", .closeRequest 0, .openRequest 1,
      .openTool 1 "call", .closeTool 0 "call", .closeTool 1 "call", .closeRequest 1] =
    [some .awaitingProvider, some .working, none, some .awaitingProvider, some .working,
      some .working, some .awaitingProvider, none] := by
  decide

theorem refused_request_is_inert :
    activities [.openRequest 0, .openRequest 1, .openTool 1 "a", .closeRequest 1,
      .openTool 0 "a", .closeRequest 0] =
    [some .awaitingProvider, some .awaitingProvider, some .awaitingProvider,
      some .awaitingProvider, some .working, none] := by
  decide

theorem refusal_stands_until_the_provider_accepts :
    replay none [.openRequest 0, .attempt 0 0 0, .send 0 0 0, .retry 0 0 0 (some "m"),
      .attempt 0 0 1, .send 0 0 1, .settle 0 0 1, .retry 0 0 1 (some "m"), .attempt 0 0 2,
      .send 0 0 2, .accept 0 0 2, .settle 0 0 2] =
    [some ⟨.awaitingProvider, none⟩, some ⟨.waiting, none⟩, some ⟨.working, none⟩,
      some ⟨.creditsRequired, some "m"⟩, some ⟨.creditsRequired, some "m"⟩,
      some ⟨.creditsRequired, some "m"⟩, some ⟨.creditsRequired, some "m"⟩,
      some ⟨.creditsRequired, some "m"⟩, some ⟨.creditsRequired, some "m"⟩,
      some ⟨.creditsRequired, some "m"⟩, some ⟨.working, none⟩, some ⟨.waiting, none⟩] := by
  decide

end ObservationRegistry
