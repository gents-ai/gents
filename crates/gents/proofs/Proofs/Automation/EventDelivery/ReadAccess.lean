import Lean

/-!
# Source-document read access, denied reads, and grant-after-observation

Event triggers and callback bindings observe source documents as their
selected managed Agent (`ConfigAccess::local_managed_agent`, which denies NAC
DAC bypass so document ACP always decides reads).

Under DefraDB document ACP, a read denied by policy returns zero rows — the
same empty array as a filter miss. Settling an unreadable document into
`seen_docs` or advancing an `EventSourceCursor` past an unreadable arrival as
if it were a filter miss loses deliveries when read permission is granted
after the document arrived (grant-after-observation) or when access is revoked
temporarily.

Rules owned here:
1. Probing a source document distinguishes three outcomes (`SourceProbeOutcome`):
   - `matched`: the actor can read the document and it matches the filter.
   - `filterMiss`: the actor can read the document (visible without the filter),
     and the document does not satisfy the filter.
   - `unreadable`: the actor cannot read the document (empty result with no
     filter, or invisible without the filter). With no filter (`hasFilter = false`),
     an empty read is never a filter miss.
2. Only `filterMiss` settles without delivery (`ProbeAction.settleFilterMiss`);
   `unreadable` leaves the document unsettled (`ProbeAction.deferUnreadable`) so
   grant-after-observation can deliver it once read access is granted.
3. A durable arrival cursor (`EventSourceCursor`) advances past a range only
   when every arrival in `(after, through]` was visible to the actor
   (`allVisible = true`) and each entry was either admitted or a genuine
   `filterMiss` (`cursorMayAdvance`). An unreadable arrival never advances the
   cursor.

Rust owners:
- `crates/gents-automation/src/triggers/engine/event_delivery.rs`
- `crates/gents-automation/src/triggers/callback/scan.rs`
- `crates/gents-automation/src/triggers/engine/event_source.rs`
- `crates/gents-documents/src/event_source_cursor.rs`
-/

namespace EventDelivery.ReadAccess

/-- Result of probing one source document as the selected managed Agent. -/
inductive SourceProbeOutcome where
  | matched
  | filterMiss
  | unreadable
  deriving DecidableEq, Repr

/-- Action the event/callback engine takes for one probed source document. -/
inductive ProbeAction where
  | deliver
  | settleFilterMiss
  | deferUnreadable
  deriving DecidableEq, Repr

/-- Classify a source-document probe inside a single read snapshot.
When `policyProtected = false` (a local collection proven to carry no `@policy`),
DAC cannot hide individual rows, so an empty read is a genuine deletion or miss
(`filterMiss`). When `policyProtected = true` (the collection carries `@policy`
or metadata cannot prove otherwise), an invisible read is always `unreadable`,
never `filterMiss`, so grant-after-observation cannot be lost. -/
def classifyProbe (policyProtected hasFilter visible matched : Bool) : SourceProbeOutcome :=
  if !visible then
    if policyProtected then .unreadable else .filterMiss
  else if !hasFilter then
    if matched then .matched else if policyProtected then .unreadable else .filterMiss
  else if matched then .matched
  else .filterMiss

/-- Decision for how the consumer handles a classified probe. -/
def probeAction : SourceProbeOutcome → ProbeAction
  | .matched => .deliver
  | .filterMiss => .settleFilterMiss
  | .unreadable => .deferUnreadable

/-- Whether a durable arrival cursor may advance across a prefix ending at this
entry. `allVisible` states that no journal slot in `(after, through]` was
hidden from `_documentArrivals` by ACP. -/
def cursorMayAdvance (allVisible : Bool) (outcome : SourceProbeOutcome) (admitted : Bool) : Bool :=
  if !allVisible then false
  else match outcome with
    | .unreadable => false
    | .filterMiss => true
    | .matched => admitted

theorem unreadable_never_becomes_filter_miss (hasFilter matched : Bool) :
    classifyProbe true hasFilter false matched = .unreadable := by
  cases hasFilter <;> cases matched <;> rfl

/-- A missing exact journal version must remain pending even in a collection
without document ACP. A filter miss requires visibility of that same version. -/
theorem unavailable_update_version_never_settles (hasFilter admitted : Bool) :
    cursorMayAdvance true (classifyProbe true hasFilter false false) admitted = false := by
  simp [unreadable_never_becomes_filter_miss, cursorMayAdvance]

theorem no_filter_never_produces_filter_miss (visible matched : Bool) :
    classifyProbe true false visible matched ≠ .filterMiss := by
  cases visible <;> cases matched <;> decide

theorem unprotected_absent_document_is_filter_miss (hasFilter matched : Bool) :
    classifyProbe false hasFilter false matched = .filterMiss := by
  cases hasFilter <;> cases matched <;> rfl

theorem filter_miss_on_protected_requires_visibility (hasFilter visible matched : Bool)
    (h : classifyProbe true hasFilter visible matched = .filterMiss) :
    visible = true ∧ hasFilter = true ∧ matched = false := by
  cases hasFilter <;> cases visible <;> cases matched <;> simp_all [classifyProbe]

theorem unreadable_never_settles :
    probeAction .unreadable = .deferUnreadable := rfl

theorem cursor_never_advances_past_hidden_slot (outcome : SourceProbeOutcome) (admitted : Bool) :
    cursorMayAdvance false outcome admitted = false := rfl

theorem cursor_never_advances_past_unreadable (allVisible admitted : Bool) :
    cursorMayAdvance allVisible .unreadable admitted = false := by
  cases allVisible <;> rfl

theorem cursor_advances_on_visible_filter_miss (admitted : Bool) :
    cursorMayAdvance true .filterMiss admitted = true := rfl

theorem cursor_requires_admission_on_match (admitted : Bool) :
    cursorMayAdvance true .matched admitted = admitted := rfl

/-! ## Grant-after-observation and revocation state machine -/

inductive Step where
  | observe
  | grant
  | revoke
  deriving DecidableEq, Repr

structure World where
  hasFilter : Bool
  matchesFilter : Bool
  readable : Bool
  settled : Bool := false
  admitted : Bool := false
  cursorAdvanced : Bool := false
  deriving DecidableEq, Repr

structure StepObservation where
  settled : Bool
  admitted : Bool
  cursorAdvanced : Bool
  deriving DecidableEq, Repr

def observe (w : World) : World :=
  if w.settled then w
  else
    let outcome := classifyProbe true w.hasFilter w.readable (w.readable && w.matchesFilter)
    match probeAction outcome with
    | .deliver =>
      { w with settled := true, admitted := true,
               cursorAdvanced := cursorMayAdvance w.readable outcome true }
    | .settleFilterMiss =>
      { w with settled := true,
               cursorAdvanced := cursorMayAdvance w.readable outcome false }
    | .deferUnreadable => w

def applyStep (w : World) : Step → World
  | .observe => observe w
  | .grant => { w with readable := true }
  | .revoke => { w with readable := false }

def run (w : World) : List Step → List StepObservation
  | [] => []
  | s :: rest =>
    let next := applyStep w s
    { settled := next.settled, admitted := next.admitted, cursorAdvanced := next.cursorAdvanced } ::
      run next rest

theorem denied_observation_leaves_world_unchanged (w : World)
    (h_denied : w.readable = false) :
    observe w = w := by
  unfold observe
  split
  · rfl
  · simp [h_denied, classifyProbe, probeAction]

theorem grant_after_denied_observation_delivers (hasFilter : Bool) :
    let initial : World := { hasFilter, matchesFilter := true, readable := false }
    let after := (applyStep (applyStep (applyStep initial .observe) .grant) .observe)
    after.admitted = true ∧ after.settled = true ∧ after.cursorAdvanced = true := by
  cases hasFilter <;> decide

theorem filter_miss_settles_without_delivery :
    let initial : World := { hasFilter := true, matchesFilter := false, readable := true }
    let after := applyStep initial .observe
    after.admitted = false ∧ after.settled = true ∧ after.cursorAdvanced = true := by
  decide

theorem revocation_before_observation_blocks_without_settling (hasFilter matchesFilter : Bool) :
    let initial : World := { hasFilter, matchesFilter, readable := true }
    let after := applyStep (applyStep initial .revoke) .observe
    after.admitted = false ∧ after.settled = false ∧ after.cursorAdvanced = false := by
  cases hasFilter <;> cases matchesFilter <;> decide

theorem grant_after_revoke_and_denied_observation_delivers (hasFilter : Bool) :
    let initial : World := { hasFilter, matchesFilter := true, readable := true }
    let after := applyStep (applyStep (applyStep (applyStep initial .revoke) .observe) .grant) .observe
    after.admitted = true ∧ after.settled = true ∧ after.cursorAdvanced = true := by
  cases hasFilter <;> decide

structure TraceInput where
  name : String
  hasFilter : Bool
  matchesFilter : Bool
  initiallyReadable : Bool
  steps : List Step
  deriving DecidableEq, Repr

def traceInputs : List TraceInput :=
  [ { name := "grant_after_denied_no_filter"
      hasFilter := false
      matchesFilter := true
      initiallyReadable := false
      steps := [.observe, .grant, .observe] }
  , { name := "grant_after_denied_matching_filter"
      hasFilter := true
      matchesFilter := true
      initiallyReadable := false
      steps := [.observe, .grant, .observe] }
  , { name := "grant_after_denied_filter_miss"
      hasFilter := true
      matchesFilter := false
      initiallyReadable := false
      steps := [.observe, .grant, .observe] }
  , { name := "visible_filter_miss_settles"
      hasFilter := true
      matchesFilter := false
      initiallyReadable := true
      steps := [.observe, .observe] }
  , { name := "revoke_before_observe_then_regrant"
      hasFilter := true
      matchesFilter := true
      initiallyReadable := true
      steps := [.revoke, .observe, .grant, .observe] }
  , { name := "denied_stays_unsettled_across_repeated_observations"
      hasFilter := false
      matchesFilter := true
      initiallyReadable := false
      steps := [.observe, .observe] } ]

def runTrace (input : TraceInput) : List StepObservation :=
  run { hasFilter := input.hasFilter
        matchesFilter := input.matchesFilter
        readable := input.initiallyReadable } input.steps

end EventDelivery.ReadAccess
