/-! A Trigger write may name the caller's own session as its destination
without copying the ID: `options.session = "current"` asks the config tool to
write the session the call runs in as `session_id_template`.

Decision (maintainer, 2026-12-29): the request is an option, not a value of
`session_id_template`, so no literal session ID or template can be mistaken
for it. It is refused rather than guessed at whenever the written template
would not be exactly the caller's session for the Trigger's own agent.

Rust owner: `crates/gents-tools/src/builtin/self_config/command/trigger_destination.rs`
(`resolve`). -/

namespace SelfConfig.TriggerDestination

/-- The session the config call runs in. `tenantScoped` is a `trigger-session:`
or `task-goal-session:` ID derived from a tenant-scoped fire, whose internal
`"{tenant_id}::{id}"` key is never shown to the model or written into a
document it reads. `absent` is no session or a blank ID. `templated` is an ID
that, written as a template, is not literal text alone or carries surrounding
whitespace, so a fire would not render it to itself. -/
inductive CallerSession where
  | absent
  | tenantScoped
  | templated
  | canonical
  deriving DecidableEq, Repr

inductive Outcome where
  | unchanged
  | callerSession
  | refusedWithTemplate
  | refusedOtherAgent
  | refusedNoSession
  | refusedInternalSession
  | refusedTemplatedSession
  deriving DecidableEq, Repr

/-- `requested` is `options.session = "current"`; `template` is whether the
same write also sets or clears `session_id_template`; `ownAgent` is whether
the agent the Trigger is written for is the calling agent, whose session the
call runs in. -/
def resolve (requested template ownAgent : Bool) (session : CallerSession) : Outcome :=
  if !requested then .unchanged
  else if template then .refusedWithTemplate
  else if !ownAgent then .refusedOtherAgent
  else match session with
    | .absent => .refusedNoSession
    | .tenantScoped => .refusedInternalSession
    | .templated => .refusedTemplatedSession
    | .canonical => .callerSession

theorem unrequested_write_is_unchanged (template ownAgent : Bool) (session : CallerSession) :
    resolve false template ownAgent session = .unchanged := rfl

theorem caller_session_is_written_only_for_its_own_canonical_session
    (requested template ownAgent : Bool) (session : CallerSession) :
    resolve requested template ownAgent session = .callerSession ↔
      requested = true ∧ template = false ∧ ownAgent = true ∧ session = .canonical := by
  cases requested <;> cases template <;> cases ownAgent <;> cases session <;> simp [resolve]

theorem tenant_scoped_session_is_never_written (requested template ownAgent : Bool) :
    resolve requested template ownAgent .tenantScoped ≠ .callerSession := by
  cases requested <;> cases template <;> cases ownAgent <;> simp [resolve]

theorem a_request_never_passes_silently (template ownAgent : Bool) (session : CallerSession) :
    resolve true template ownAgent session ≠ .unchanged := by
  cases template <;> cases ownAgent <;> cases session <;> simp [resolve]

end SelfConfig.TriggerDestination
