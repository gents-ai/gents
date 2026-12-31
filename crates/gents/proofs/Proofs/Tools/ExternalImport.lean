namespace Tools.ExternalImport

/-- Link the worker set only during creation. A replay or an ID collision
with an existing live session cannot change access. -/
def linkArchive (created archiveImported shareWithArchiveWorkers : Bool) : Bool :=
  created && archiveImported && shareWithArchiveWorkers

theorem replay_never_links (archived share : Bool) : linkArchive false archived share = false := by rfl

theorem private_by_default (created archived : Bool) :
    linkArchive created archived false = false := by simp [linkArchive]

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
  | errored
  deriving DecidableEq, Repr

/-- Comparison between the current source file size and the stored cursor watermark. -/
inductive OffsetRelation where
  | unchanged
  | grew
  | shrank
  deriving DecidableEq, Repr

/-- Relationship between the current source bytes up to the stored cursor offset
and the stored cursor digest, leaving out a slot the source rewrites in place
(omp's title line). Decision: a grown file may append incrementally
only when the prefix through the stored offset still hashes to the stored digest;
otherwise the file was rewritten in place and requires a replacement generation. -/
inductive PrefixRelation where
  | matched
  | diverged
  deriving DecidableEq, Repr

/-- Action the importer takes for one source file during one-shot re-run or
incremental sync. -/
inductive SyncAction where
  | skipUnchanged
  | importFull
  | appendIncremental
  | reindexInPlace
  | reindexNewGeneration
  deriving DecidableEq, Repr

/-- Fast stat-level check before reading a large session file.
External premise: POSIX file rewrites that preserve both millisecond mtime and
exact byte length are only bypassed when `force = false` and parse options are
unchanged; pass `--force` to hash-verify every file. -/
def statMaySkip (status : CursorStatus) (mtimeSame byteLenSame optionsChanged force : Bool) : Bool :=
  !force && !optionsChanged && status == .imported && mtimeSame && byteLenSame

theorem force_never_stat_skips (status : CursorStatus) (mtimeSame byteLenSame optionsChanged : Bool) :
    statMaySkip status mtimeSame byteLenSame optionsChanged true = false := by
  cases status <;> simp [statMaySkip]

theorem options_change_never_stat_skips (status : CursorStatus) (mtimeSame byteLenSame force : Bool) :
    statMaySkip status mtimeSame byteLenSame true force = false := by
  cases status <;> cases force <;> simp [statMaySkip]

/-- Watermark sync decision for one source file.
Decision:
- An unchanged previously imported file with matching digest and unchanged parse
  options is skipped so re-runs are idempotent.
- A grown file appends incrementally only when its prefix through the stored
  offset still matches the stored digest and parse options are unchanged.
- Truncation (`shrank`), a diverged prefix (in-place rewrite), or a parse-option
  change (`optionsChanged`) on an imported or errored session requires a
  replacement generation because canonical `AgentMessage` rows are immutable and
  partially committed turns from before a rewrite cannot be reused.
- A prior error (`errored`) whose source has not shrunk, diverged, or changed
  options reconciles in place (reusing the existing session and filling missing
  turns/chunks), as does `--force` on an unchanged/matching imported file. -/
def decideSync (status : CursorStatus) (offset : OffsetRelation)
    (prefixRel : PrefixRelation) (optionsChanged force : Bool) : SyncAction :=
  match status with
  | .absent => .importFull
  | .errored =>
      if optionsChanged then
        .reindexNewGeneration
      else
        match offset, prefixRel with
        | .shrank, _ => .reindexNewGeneration
        | .unchanged, .diverged => .reindexNewGeneration
        | .grew, .diverged => .reindexNewGeneration
        | .unchanged, .matched => .reindexInPlace
        | .grew, .matched => .reindexInPlace
  | .imported =>
      if optionsChanged then
        .reindexNewGeneration
      else
        match offset, prefixRel with
        | .shrank, _ => .reindexNewGeneration
        | .unchanged, .diverged => .reindexNewGeneration
        | .grew, .diverged => .reindexNewGeneration
        | .grew, .matched => .appendIncremental
        | .unchanged, .matched =>
            if force then .reindexInPlace else .skipUnchanged

theorem errored_shrank_or_diverged_reindexes_new_generation
    (offset : OffsetRelation) (prefixRel : PrefixRelation) (optionsChanged force : Bool)
    (h : offset = .shrank ∨ prefixRel = .diverged ∨ optionsChanged = true) :
    decideSync .errored offset prefixRel optionsChanged force = .reindexNewGeneration := by
  rcases h with rfl | rfl | rfl
  · cases prefixRel <;> cases optionsChanged <;> cases force <;> rfl
  · cases offset <;> cases optionsChanged <;> cases force <;> rfl
  · cases offset <;> cases prefixRel <;> cases force <;> rfl

theorem unchanged_imported_is_idempotent :
    decideSync .imported .unchanged .matched false false = .skipUnchanged :=
  rfl

theorem shrank_never_appends (status : CursorStatus) (prefixRel : PrefixRelation)
    (optionsChanged force : Bool) :
    decideSync status .shrank prefixRel optionsChanged force ≠ .appendIncremental := by
  cases status <;> cases prefixRel <;> cases optionsChanged <;> cases force <;> decide

theorem diverged_prefix_never_appends (status : CursorStatus) (offset : OffsetRelation)
    (optionsChanged force : Bool) :
    decideSync status offset .diverged optionsChanged force ≠ .appendIncremental := by
  cases status <;> cases offset <;> cases optionsChanged <;> cases force <;> decide

theorem options_change_never_appends (status : CursorStatus) (offset : OffsetRelation)
    (prefixRel : PrefixRelation) (force : Bool) :
    decideSync status offset prefixRel true force ≠ .appendIncremental := by
  cases status <;> cases offset <;> cases prefixRel <;> cases force <;> decide

theorem force_never_skips (status : CursorStatus) (offset : OffsetRelation)
    (prefixRel : PrefixRelation) (optionsChanged : Bool) :
    decideSync status offset prefixRel optionsChanged true ≠ .skipUnchanged := by
  cases status <;> cases offset <;> cases prefixRel <;> cases optionsChanged <;> decide

/-- Scope binding check for an `ExternalImport` canonical message reference.
Decision: an imported message header may reference an authored closing segment
only when node, session, requester, synthetic import request coordinate, import
writer generation, and authored source key prefix all match the header's own
scope and the source is not auxiliary audit data. -/
def externalImportReferenceAllowed
    (sameNode sameSession sameRequester requestCoordMatches
      writerMatches authoredSourceMatches notAuxiliary : Bool) : Bool :=
  sameNode && sameSession && sameRequester && requestCoordMatches &&
    writerMatches && authoredSourceMatches && notAuxiliary

theorem external_import_reference_requires_all_bindings
    (sameNode sameSession sameRequester requestCoordMatches
      writerMatches authoredSourceMatches notAuxiliary : Bool) :
    externalImportReferenceAllowed sameNode sameSession sameRequester
      requestCoordMatches writerMatches authoredSourceMatches notAuxiliary = true ↔
      (sameNode = true ∧ sameSession = true ∧ sameRequester = true ∧
        requestCoordMatches = true ∧ writerMatches = true ∧
        authoredSourceMatches = true ∧ notAuxiliary = true) := by
  cases sameNode <;> cases sameSession <;> cases sameRequester <;>
    cases requestCoordMatches <;> cases writerMatches <;>
    cases authoredSourceMatches <;> cases notAuxiliary <;> decide

end Tools.ExternalImport
