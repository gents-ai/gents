namespace Tools.ExternalImport

/-- Classification of a candidate path discovered inside an external agent home
(`~/.claude`, `~/.codex`, `~/.gemini`). Decision: secret/credential paths are
classified before any filter flag is consulted so no opt-out can ever read
credentials, auth tokens or keys. -/
inductive PathClass where
  | secret
  | ephemeralTmp
  | sidechain
  | normal
  deriving DecidableEq, Repr

/-- Reusable environment item discovered in an external agent home. -/
inductive EnvEntryKind where
  | skill
  | workspaceRootExisting
  | workspaceRootMissing
  | mcpHttp
  | mcpStdio
  | agentConfig
  deriving DecidableEq, Repr

/-- Admission decision for an external environment or session item. -/
inductive AdmissionDecision where
  | admit
  | skipEphemeral
  | skipSidechain
  | skipEmpty
  | skipAgentOptIn
  | skipMissingRoot
  | skipUnsupportedStdioMcp
  | denySecret
  deriving DecidableEq, Repr

/-- Whether an external conversation file is admitted into `AgentSession`.
Decision: secret paths are unconditionally denied; ephemeral temp/worktree
paths, subagent sidechains and 0-turn sessions are excluded by default and
require explicit opt-in flags. -/
def decideSessionAdmission (pathClass : PathClass) (hasTurns : Bool)
    (includeTmp includeSidechains includeEmpty : Bool) : AdmissionDecision :=
  match pathClass with
  | .secret => .denySecret
  | .ephemeralTmp =>
      if !includeTmp then .skipEphemeral
      else if !hasTurns && !includeEmpty then .skipEmpty
      else .admit
  | .sidechain =>
      if !includeSidechains then .skipSidechain
      else if !hasTurns && !includeEmpty then .skipEmpty
      else .admit
  | .normal =>
      if !hasTurns && !includeEmpty then .skipEmpty
      else .admit

/-- Whether an external environment item is admitted into Gents configuration.
Decision: secret paths are always denied; stdio MCP servers are never admitted
because core `mcp-service` accepts only HTTP/HTTPS endpoints; custom agent
configs and missing workspace roots require explicit opt-in. -/
def decideEnvAdmission (pathClass : PathClass) (kind : EnvEntryKind)
    (includeAgents includeMissingRoots : Bool) : AdmissionDecision :=
  match pathClass with
  | .secret => .denySecret
  | .ephemeralTmp =>
      match kind with
      | .mcpStdio => .skipUnsupportedStdioMcp
      | _ => .skipEphemeral
  | .sidechain => .skipSidechain
  | .normal =>
      match kind with
      | .skill => .admit
      | .workspaceRootExisting => .admit
      | .workspaceRootMissing =>
          if includeMissingRoots then .admit else .skipMissingRoot
      | .mcpHttp => .admit
      | .mcpStdio => .skipUnsupportedStdioMcp
      | .agentConfig =>
          if includeAgents then .admit else .skipAgentOptIn

theorem session_secret_is_always_denied (hasTurns includeTmp includeSidechains includeEmpty : Bool) :
    decideSessionAdmission .secret hasTurns includeTmp includeSidechains includeEmpty = .denySecret :=
  rfl

theorem env_secret_is_always_denied (kind : EnvEntryKind) (includeAgents includeMissingRoots : Bool) :
    decideEnvAdmission .secret kind includeAgents includeMissingRoots = .denySecret :=
  rfl

theorem stdio_mcp_is_never_admitted (pathClass : PathClass) (includeAgents includeMissingRoots : Bool) :
    decideEnvAdmission pathClass .mcpStdio includeAgents includeMissingRoots ≠ .admit := by
  cases pathClass <;> simp [decideEnvAdmission]

theorem default_session_filters_exclude_noise :
    decideSessionAdmission .ephemeralTmp true false false false = .skipEphemeral ∧
      decideSessionAdmission .sidechain true false false false = .skipSidechain ∧
      decideSessionAdmission .normal false false false false = .skipEmpty ∧
      decideSessionAdmission .normal true false false false = .admit := by
  decide

/-- Persisted status of an `ExternalImportCursor` row. -/
inductive CursorStatus where
  | absent
  | imported
  | skipped
  | errored
  deriving DecidableEq, Repr

/-- Comparison between the current source file size/step count and the stored
cursor watermark. -/
inductive OffsetRelation where
  | unchanged
  | grew
  | shrank
  deriving DecidableEq, Repr

/-- Whether the observed file content hash matches the stored cursor hash. -/
inductive HashRelation where
  | same
  | changed
  deriving DecidableEq, Repr

/-- Action the importer takes for one source file during one-shot re-run or
incremental sync. -/
inductive SyncAction where
  | skipUnchanged
  | importFull
  | appendIncremental
  | reindexFull
  deriving DecidableEq, Repr

/-- Watermark sync decision for one source file.
Decision: an unchanged previously imported file is skipped so one-shot re-runs
are strictly idempotent; a growing file appends incrementally from the stored
watermark; truncation (`shrank`), in-place rewrite (`changed` without growth),
or prior error triggers a full reindex; `force` never skips. -/
def decideSync (status : CursorStatus) (offset : OffsetRelation)
    (hash : HashRelation) (force : Bool) : SyncAction :=
  match force, status, offset, hash with
  | true, .absent, _, _ => .importFull
  | true, .imported, _, _ => .reindexFull
  | true, .skipped, _, _ => .reindexFull
  | true, .errored, _, _ => .reindexFull
  | false, .absent, _, _ => .importFull
  | false, .errored, _, _ => .reindexFull
  | false, .skipped, .unchanged, .same => .skipUnchanged
  | false, .skipped, _, _ => .importFull
  | false, .imported, .unchanged, .same => .skipUnchanged
  | false, .imported, .grew, _ => .appendIncremental
  | false, .imported, .shrank, _ => .reindexFull
  | false, .imported, .unchanged, .changed => .reindexFull

theorem unchanged_imported_is_idempotent :
    decideSync .imported .unchanged .same false = .skipUnchanged :=
  rfl

theorem shrank_never_appends (status : CursorStatus) (hash : HashRelation) (force : Bool) :
    decideSync status .shrank hash force ≠ .appendIncremental := by
  cases force <;> cases status <;> cases hash <;> decide

theorem force_never_skips (status : CursorStatus) (offset : OffsetRelation) (hash : HashRelation) :
    decideSync status offset hash true ≠ .skipUnchanged := by
  cases status <;> cases offset <;> cases hash <;> decide

end Tools.ExternalImport
