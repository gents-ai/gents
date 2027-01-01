import Proofs.Session.PromptAssembly.ClaudeOrigin
import Proofs.Store.Identity.Household

/-! The sections of the per-request `<context>` message and when stored `<context>`
rows are retained in provider history. While the session cache is warm (not yet
covered by the sticky pruning cursor), prior `<context>` rows stay verbatim in place
so follow-up requests extend the cached prefix rather than mutating earlier rows;
once the sticky pruning cursor advances past them, stale `<context>` rows are dropped. -/

namespace PromptAssembly.RequestContext

open PromptAssembly.ClaudeOrigin (Cause)

inductive Section where
  | instructions
  | workingFolder
  | workflowReturn
  | delegatedAssignment
  | skillReminders
  | sessionId
  | currentTime
  deriving DecidableEq, Repr

/-- `creation` is the cause named by the session's verified creation receipt,
`client` when the session has none (a client opened it). `opening` is whether
the current request is the verified opening request named by that receipt.
`workingFolder` is whether the request's Agent has file or shell tools, whose
relative paths start at a folder the request chooses.
`skillReminders` is whether the request selected skills whose reminders belong
in Turn-0 `<context>`. `sessionId` is whether the current session's canonical
`session_id` is supplied for the request. `currentTime` is whether the current
UTC system time is supplied for the request.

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

Decision (maintainer, 2026-12-10): the per-request `<context>` holds the
second-accurate UTC system time and per-request selected-skill reminders rather
than mutating the static system prompt or prepending reminders at index 0 before
history. It is built once at Turn 0, kept verbatim in place across warm follow-up
requests and park/resume (so neither timestamps nor skill reminders invalidate
the cached KV prefix), and dropped once covered by the sticky pruning cursor or
compaction.

Decision (maintainer, 2026-12-28): `<context>` also supplies the current
session's canonical `session_id` (`Session ID: <session_id>`) when present so
the agent knows its own session identifier without issuing a `sessions list`
discovery call, while keeping the Turn-0 `<context>` cache-stable across warm
follow-up requests.

Decision: tool definitions head the provider's cached prefix and are compared
when kept reasoning is replayed, so none names the working folder, which two
requests of one session may choose differently; `<context>` names it. -/
def sections (instructions : Bool) (workingFolder : Bool) (creation : Cause)
    (opening : Bool) (skillReminders : Bool) (sessionId : Bool) (currentTime : Bool) :
    List Section :=
  (if instructions then [.instructions] else []) ++
    (if workingFolder then [.workingFolder] else []) ++
    (if creation = .pluginJob then [.workflowReturn] else []) ++
    (if creation = .agentNew && opening then [.delegatedAssignment] else []) ++
    (if skillReminders then [.skillReminders] else []) ++
    (if sessionId then [.sessionId] else []) ++
    (if currentTime then [.currentTime] else [])

theorem only_a_plugin_job_child_is_told_where_its_answer_returns
    (instructions workingFolder : Bool) (creation : Cause) (opening : Bool)
    (skillReminders : Bool) (sessionId : Bool) (currentTime : Bool) :
    Section.workflowReturn ∈
        sections instructions workingFolder creation opening skillReminders sessionId currentTime ↔
      creation = .pluginJob := by
  cases instructions <;> cases workingFolder <;> cases creation <;> cases opening <;>
    cases skillReminders <;> cases sessionId <;> cases currentTime <;> simp [sections]

theorem delegated_assignment_requires_verified_agent_new_opening
    (instructions workingFolder : Bool) (creation : Cause) (opening : Bool)
    (skillReminders : Bool) (sessionId : Bool) (currentTime : Bool) :
    Section.delegatedAssignment ∈
        sections instructions workingFolder creation opening skillReminders sessionId currentTime ↔
      creation = .agentNew ∧ opening = true := by
  cases instructions <;> cases workingFolder <;> cases creation <;> cases opening <;>
    cases skillReminders <;> cases sessionId <;> cases currentTime <;> simp [sections]

theorem skill_reminders_only_when_selected
    (instructions workingFolder : Bool) (creation : Cause) (opening : Bool)
    (skillReminders : Bool) (sessionId : Bool) (currentTime : Bool) :
    Section.skillReminders ∈
        sections instructions workingFolder creation opening skillReminders sessionId currentTime ↔
      skillReminders = true := by
  cases instructions <;> cases workingFolder <;> cases creation <;> cases opening <;>
    cases skillReminders <;> cases sessionId <;> cases currentTime <;> simp [sections]

theorem session_id_only_when_supplied
    (instructions workingFolder : Bool) (creation : Cause) (opening : Bool)
    (skillReminders : Bool) (sessionId : Bool) (currentTime : Bool) :
    Section.sessionId ∈
        sections instructions workingFolder creation opening skillReminders sessionId currentTime ↔
      sessionId = true := by
  cases instructions <;> cases workingFolder <;> cases creation <;> cases opening <;>
    cases skillReminders <;> cases sessionId <;> cases currentTime <;> simp [sections]

theorem current_time_only_when_supplied
    (instructions workingFolder : Bool) (creation : Cause) (opening : Bool)
    (skillReminders : Bool) (sessionId : Bool) (currentTime : Bool) :
    Section.currentTime ∈
        sections instructions workingFolder creation opening skillReminders sessionId currentTime ↔
      currentTime = true := by
  cases instructions <;> cases workingFolder <;> cases creation <;> cases opening <;>
    cases skillReminders <;> cases sessionId <;> cases currentTime <;> simp [sections]

theorem working_folder_only_when_supplied
    (instructions workingFolder : Bool) (creation : Cause) (opening : Bool)
    (skillReminders : Bool) (sessionId : Bool) (currentTime : Bool) :
    Section.workingFolder ∈
        sections instructions workingFolder creation opening skillReminders sessionId currentTime ↔
      workingFolder = true := by
  cases instructions <;> cases workingFolder <;> cases creation <;> cases opening <;>
    cases skillReminders <;> cases sessionId <;> cases currentTime <;> simp [sections]

theorem other_sessions_keep_their_instructions_only
    (instructions : Bool) (creation : Cause) (opening : Bool)
    (h : creation ≠ .pluginJob) (hd : ¬(creation = .agentNew ∧ opening = true)) :
    sections instructions false creation opening false false false =
      if instructions then [.instructions] else [] := by
  cases creation <;> cases opening <;> simp_all [sections]

theorem instructions_come_first (workingFolder : Bool) (creation : Cause) (opening : Bool)
    (skillReminders : Bool) (sessionId : Bool) (currentTime : Bool) :
    (sections true workingFolder creation opening skillReminders sessionId currentTime).head? =
      some .instructions := by
  simp [sections]

theorem session_id_precedes_current_time (instructions workingFolder : Bool)
    (creation : Cause) (opening : Bool) (skillReminders : Bool) :
    (sections instructions workingFolder creation opening skillReminders true true).reverse.take 2 =
      [.currentTime, .sessionId] := by
  cases instructions <;> cases workingFolder <;> cases creation <;> cases opening <;>
    cases skillReminders <;> simp [sections]

/-- What reads a request's stored history. -/
inductive HistoryReader where
  | dispatch
  | admissionEstimate
  | summarizer
  deriving DecidableEq, Repr

/-- Decision (2026-12-10, cache-TTL sticky pruning):
- `.summarizer` never keeps stored `<context>` rows.
- `.dispatch` and `.admissionEstimate` keep the current request's Turn-0 `<context>`
  (`currentRequest = true`) AND any prior request's `<context>` not yet covered by
  the session's sticky pruning cursor (`coveredByPruneCursor = false`).
- Runtime `<context>` rows are identified by canonical publication key
  (`SessionFork.runtimeContextKey`), never by user-authored text delimiters, and
  `currentRequest` (which governs memory injection and resume fallback) stays
  distinct from prior-context retention. -/
def keepsStoredContext (reader : HistoryReader) (currentRequest coveredByPruneCursor : Bool) : Bool :=
  match reader with
  | .dispatch | .admissionEstimate => currentRequest || !coveredByPruneCursor
  | .summarizer => false

theorem estimate_reads_what_dispatch_sends (currentRequest coveredByPruneCursor : Bool) :
    keepsStoredContext .admissionEstimate currentRequest coveredByPruneCursor =
      keepsStoredContext .dispatch currentRequest coveredByPruneCursor := rfl

theorem current_request_context_always_kept_for_dispatch (coveredByPruneCursor : Bool) :
    keepsStoredContext .dispatch true coveredByPruneCursor = true := rfl

theorem warm_unpruned_prior_context_is_kept :
    keepsStoredContext .dispatch false false = true := rfl

theorem pruned_prior_context_is_dropped (reader : HistoryReader) :
    keepsStoredContext reader false true = false := by
  cases reader <;> rfl

theorem summarizer_never_keeps_context (currentRequest coveredByPruneCursor : Bool) :
    keepsStoredContext .summarizer currentRequest coveredByPruneCursor = false := rfl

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
