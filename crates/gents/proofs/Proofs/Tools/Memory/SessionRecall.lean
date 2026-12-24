import Proofs.Store.Identity.Household

/-! Which sessions automatic recall may place in a request's context.

Recall reads as the Agent, and an Agent reads every session it works on,
whoever asked for it (`working_agent`). The `sessions` tool shows that whole
set because the model asks for it by name; automatic recall chooses on a
requester's behalf, so ACP read is necessary and never sufficient. -/

namespace Tools.Memory.SessionRecall

open Identity Identity.Household

/-- Where a session's text came from.

Decision: native and imported sessions are separate switches. An imported
session is text another program recorded, which this runtime never admitted, so
opting in to the Agent's own sessions does not opt in to it. -/
inductive Source where
  | native
  | imported
  deriving DecidableEq, Repr

/-- The immutable scope a session is created with. `startedBySession` holds
when another session's Agent started it, so its requester is that Agent. -/
structure Scope where
  nodeDid : DID
  agentDid : DID
  requesterDid : Option DID
  startedBySession : Bool
  deriving DecidableEq, Repr

/-- The request being assembled: its session, that session's scope and the
switches of the Agent's Tools document. -/
structure Reader where
  scope : Scope
  sessionId : String
  recallNative : Bool
  recallImported : Bool
  deriving DecidableEq, Repr

structure Session where
  scope : Scope
  sessionId : String
  source : Source
  archived : Bool
  deriving DecidableEq, Repr

/-- The scope names the person or client the work is for. An absent requester
names nobody and is no wildcard. A requester that is the Agent itself, or an
Agent that started the session from its own, hides whom it acted for: two
people's delegated work would share one scope and recall would carry one
person's text to the other. -/
def direct (scope : Scope) : Bool :=
  match scope.requesterDid with
  | none => false
  | some requester => requester != scope.agentDid && !scope.startedBySession

/-- Whether the source is switched on. An import archives what it creates, so
archiving hides only a native session from recall. -/
def switched (reader : Reader) (session : Session) : Bool :=
  match session.source with
  | .native => reader.recallNative && !session.archived
  | .imported => reader.recallImported

/-- Whether recall may use a session. `session` is `none` when the Agent's own
read returned no such session. -/
def recallable (reader : Reader) (session : Option Session) : Bool :=
  match session with
  | none => false
  | some session =>
      direct reader.scope && session.scope == reader.scope &&
        session.sessionId != reader.sessionId && switched reader session

/-- The Agent's own read of the session document `docId`. -/
def observed (state : State) (reader : Reader) (docId : String) (session : Session) :
    Option Session :=
  if allowed 8 state reader.scope.agentDid "sessions" docId "read" then some session else none

/-- Recall never uses a session the Agent's ACP read permission excludes. -/
theorem recall_requires_acp_read (state : State) (reader : Reader) (docId : String)
    (session : Session) (h : recallable reader (observed state reader docId session) = true) :
    allowed 8 state reader.scope.agentDid "sessions" docId "read" = true := by
  unfold observed at h
  split at h
  · assumption
  · simp [recallable] at h

/-- A recalled session has the request's exact Node, Agent and requester, and
that requester is named. -/
theorem recall_stays_in_the_requesters_scope (reader : Reader) (session : Session)
    (h : recallable reader (some session) = true) :
    session.scope = reader.scope ∧ session.scope.requesterDid.isSome = true := by
  simp only [recallable, Bool.and_eq_true, beq_iff_eq] at h
  obtain ⟨⟨⟨hdirect, hscope⟩, _⟩, _⟩ := h
  refine ⟨hscope, ?_⟩
  rw [hscope]
  unfold direct at hdirect
  split at hdirect <;> simp_all

theorem another_requesters_session_is_never_recalled (reader : Reader) (session : Session)
    (h : session.scope.requesterDid ≠ reader.scope.requesterDid) :
    recallable reader (some session) = false := by
  by_contra hr
  exact h (congrArg Scope.requesterDid
    (recall_stays_in_the_requesters_scope reader session (by simpa using hr)).1)

/-- Work an Agent delegated recalls nothing. -/
theorem delegated_work_recalls_nothing (reader : Reader) (session : Option Session)
    (h : reader.scope.startedBySession = true) : recallable reader session = false := by
  cases session with
  | none => rfl
  | some session => cases hr : reader.scope.requesterDid <;> simp [recallable, direct, hr, h]

theorem the_current_session_is_never_recalled (reader : Reader) (session : Session)
    (h : session.sessionId = reader.sessionId) : recallable reader (some session) = false := by
  simp [recallable, h]

/-- With both switches unset nothing is recalled. -/
theorem recall_is_opt_in (reader : Reader) (session : Option Session)
    (hnative : reader.recallNative = false) (himported : reader.recallImported = false) :
    recallable reader session = false := by
  cases session with
  | none => rfl
  | some session => cases hs : session.source <;> simp [recallable, switched, hs, hnative, himported]

/-- An Agent that works for two people on one Node reads both their sessions,
and recalls only the asking person's; after the Agent's grant on that session
is withdrawn it recalls neither. -/
theorem acp_read_alone_does_not_admit_recall :
    let session (requester : DID) : Session :=
      { scope := ⟨"node", "agent", some requester, false⟩, sessionId := s!"session-{requester}",
        source := .native, archived := false }
    let reader : Reader :=
      { scope := ⟨"node", "agent", some "alice", false⟩, sessionId := "current",
        recallNative := true, recallImported := false }
    let granted : State :=
      { objects := [⟨"sessions", "alice-doc", "alice"⟩, ⟨"sessions", "bob-doc", "bob"⟩]
      , relations := [⟨"sessions", "alice-doc", "working_agent", .actor "agent"⟩,
          ⟨"sessions", "bob-doc", "working_agent", .actor "agent"⟩]
      , enrolled := [] }
    let withdrawn : State := { granted with relations := granted.relations.drop 1 }
    [allowed 8 granted "agent" "sessions" "alice-doc" "read",
      allowed 8 granted "agent" "sessions" "bob-doc" "read",
      recallable reader (observed granted reader "alice-doc" (session "alice")),
      recallable reader (observed granted reader "bob-doc" (session "bob")),
      recallable reader (observed withdrawn reader "alice-doc" (session "alice"))] =
      [true, true, true, false, false] := by
  native_decide

end Tools.Memory.SessionRecall
