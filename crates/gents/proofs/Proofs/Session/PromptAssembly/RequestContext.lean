import Proofs.Session.PromptAssembly.ClaudeOrigin
import Proofs.Store.Identity.Household

/-! The sections of the per-request `<context>` message. The message is built
for every request and stripped from history before the next one, so a section
changes nothing in the cached prefix. -/

namespace PromptAssembly.RequestContext

open PromptAssembly.ClaudeOrigin (Cause)

inductive Section where
  | instructions
  | workflowReturn
  | delegatedAssignment
  | currentTime
  deriving DecidableEq, Repr

/-- `creation` is the cause named by the session's verified creation receipt,
`client` when the session has none (a client opened it). `opening` is whether
the current request is the verified opening request named by that receipt.
`currentTime` is whether the current UTC system time is supplied for the
request.

Decision (maintainer, 2026-11-16, gents#4067 C2): a plugin job collects its
child's final reply itself, so a child that is not told so spends calls
messaging a caller it may not reach. Only a verified plugin-job receipt adds
the `workflowReturn` section; no user-authored text decides it, and
`agent_message` keeps its reachability.

Decision (maintainer, 2026-11-25): `SessionCreationReceipt` cryptographically
binds `opening_request_doc_id` to the creator
(`Identity.AgentCreationReceipt.a_receipt_never_verifies_for_another_opening`,
`DurableLineage.message_request_never_opening`), so `delegatedAssignment` is
emitted only on the verified opening request of an `.agentNew` session (never on
later `agent_message` turns, client sessions, or forged/unverified sessions).

Decision (maintainer, 2026-12-07): `<context>` does not inject the profile's
model name; surfacing model or adapter slugs on every turn biases model
behavior without helping task completion.

Decision (maintainer, 2026-12-08): the per-request `<context>` holds the
second-accurate UTC system time rather than the static system prompt. It is
built once when the request starts, preserved in place across park/resume by
`keepsStoredContext`, and stripped from history before the next request, so
supplying current time never invalidates the cached KV prefix. -/
def sections (instructions : Bool) (creation : Cause) (opening : Bool) (currentTime : Bool) :
    List Section :=
  (if instructions then [.instructions] else []) ++
    (if creation = .pluginJob then [.workflowReturn] else []) ++
    (if creation = .agentNew && opening then [.delegatedAssignment] else []) ++
    (if currentTime then [.currentTime] else [])

theorem only_a_plugin_job_child_is_told_where_its_answer_returns
    (instructions : Bool) (creation : Cause) (opening : Bool) (currentTime : Bool) :
    Section.workflowReturn ∈ sections instructions creation opening currentTime ↔
      creation = .pluginJob := by
  cases instructions <;> cases creation <;> cases opening <;> cases currentTime <;>
    simp [sections]

theorem delegated_assignment_requires_verified_agent_new_opening
    (instructions : Bool) (creation : Cause) (opening : Bool) (currentTime : Bool) :
    Section.delegatedAssignment ∈ sections instructions creation opening currentTime ↔
      creation = .agentNew ∧ opening = true := by
  cases instructions <;> cases creation <;> cases opening <;> cases currentTime <;>
    simp [sections]

theorem current_time_only_when_supplied
    (instructions : Bool) (creation : Cause) (opening : Bool) (currentTime : Bool) :
    Section.currentTime ∈ sections instructions creation opening currentTime ↔
      currentTime = true := by
  cases instructions <;> cases creation <;> cases opening <;> cases currentTime <;>
    simp [sections]

theorem other_sessions_keep_their_instructions_only
    (instructions : Bool) (creation : Cause) (opening : Bool)
    (h : creation ≠ .pluginJob) (hd : ¬(creation = .agentNew ∧ opening = true)) :
    sections instructions creation opening false =
      if instructions then [.instructions] else [] := by
  cases creation <;> cases opening <;> simp_all [sections]

theorem instructions_come_first (creation : Cause) (opening : Bool) (currentTime : Bool) :
    (sections true creation opening currentTime).head? = some .instructions := by
  simp [sections]

/-- What reads a request's stored history. -/
inductive HistoryReader where
  | dispatch
  | admissionEstimate
  | summarizer
  deriving DecidableEq, Repr

/-- Decision (gents#4067 B4 review + park/resume continuity): a stored `<context>`
row belongs to the request that wrote it. Prior requests' `<context>` rows
(`currentRequest = false`) are always dropped because dispatch sends the new
request's context instead, and the summarizer never folds instructions into a
session summary. A resumed execution of the *same* request (`currentRequest = true`)
keeps its own Turn-0 `<context>` row in place for both dispatch and admission
estimates so backend park/resume stays prefix-identical without appending a
duplicate trailing `<context>`. -/
def keepsStoredContext (reader : HistoryReader) (currentRequest : Bool) : Bool :=
  match reader with
  | .dispatch | .admissionEstimate => currentRequest
  | .summarizer => false

theorem estimate_reads_what_dispatch_sends (currentRequest : Bool) :
    keepsStoredContext .admissionEstimate currentRequest =
      keepsStoredContext .dispatch currentRequest := rfl

theorem prior_request_context_is_always_dropped (reader : HistoryReader) :
    keepsStoredContext reader false = false := by
  cases reader <;> rfl

theorem summarizer_never_keeps_context (currentRequest : Bool) :
    keepsStoredContext .summarizer currentRequest = false := rfl

/-- Classification of the configured agent display name before rendering the
system preamble identity line. -/
inductive DisplayNameKind where
  | absent
  | did
  | human
  deriving DecidableEq, Repr

/-- Identity line emitted in the system preamble. -/
inductive IdentityPreamble where
  | displayName
  | neutralFallback
  | omit
  deriving DecidableEq, Repr

/-- Decision (maintainer, 2026-12-07): the system preamble never injects a raw
agent DID (`did:...`). When a human display name is set, it emits
`"You are <display_name>."`; when the display name is absent/blank or
DID-shaped, it omits the identity line if the effective system prompt is
non-empty, and falls back to `"You are a helpful assistant."` only when the
effective system prompt is empty. -/
def identityPreamble (hasSystemPrompt : Bool) (displayName : DisplayNameKind) :
    IdentityPreamble :=
  match displayName with
  | .human => .displayName
  | .absent | .did => if hasSystemPrompt then .omit else .neutralFallback

theorem did_shaped_display_name_is_never_emitted (hasSystemPrompt : Bool) :
    identityPreamble hasSystemPrompt .did ≠ .displayName := by
  cases hasSystemPrompt <;> decide

theorem non_empty_system_prompt_without_human_name_omits_identity
    (displayName : DisplayNameKind) (h : displayName ≠ .human) :
    identityPreamble true displayName = .omit := by
  cases displayName <;> simp_all [identityPreamble]

theorem empty_system_prompt_without_human_name_uses_neutral_fallback
    (displayName : DisplayNameKind) (h : displayName ≠ .human) :
    identityPreamble false displayName = .neutralFallback := by
  cases displayName <;> simp_all [identityPreamble]

/-- A plugin-job child session: created by the starting Agent `starter`,
parented by the worker's Agent document and worked by `worker`. -/
def childSessionFixture : Identity.Household.State :=
  { objects := [⟨"nodes", "node", "user"⟩, ⟨"agents", "worker-doc", "user"⟩,
      ⟨"sessions", "child", "starter"⟩],
    relations := [⟨"agents", "worker-doc", "parent", .object "nodes" "node"⟩,
      ⟨"agents", "worker-doc", "executor", .actor "worker"⟩,
      ⟨"sessions", "child", "parent", .object "agents" "worker-doc"⟩,
      ⟨"sessions", "child", "working_agent", .actor "worker"⟩],
    enrolled := [] }

/-- The creation receipt is read as the Agent working the request, which
document ACP lets read its session through `working_agent`, so the read never
relies on the node key's DAC bypass (`Household.readObserved`); Agent-caused
work never falls back to runtime authority. Another Agent of the runtime does
not read it. -/
theorem the_working_agent_reads_its_session_receipt :
    [Identity.Household.nativeRead false 6 childSessionFixture "worker" "sessions" "child",
     Identity.Household.nativeRead false 6 childSessionFixture "stranger" "sessions" "child"] =
      [true, false] := by
  native_decide

end PromptAssembly.RequestContext
