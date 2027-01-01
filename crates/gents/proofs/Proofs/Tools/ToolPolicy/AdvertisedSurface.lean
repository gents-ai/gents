import Proofs.Tools.Lsp.Types
import Proofs.Tools.Lsp.Theorems
import Proofs.Tools.ToolPolicy.Types

namespace ToolPolicy.AdvertisedSurface

open ToolPolicy Lsp

/-- Top-level `db` verbs advertised in tool schemas, top-level help, and
recovery hints: only granted domains plus `help`. -/
def dbAdvertisedVerbs (hasSchema hasQuery hasMutate hasP2p : Bool) : List String :=
  (if hasSchema then ["schema"] else []) ++
  (if hasQuery then ["query"] else []) ++
  (if hasMutate then ["mutate"] else []) ++
  (if hasP2p then ["p2p"] else []) ++
  ["help"]

theorem db_ungranted_schema_not_advertised (q m p : Bool) :
    "schema" ∉ dbAdvertisedVerbs false q m p := by
  cases q <;> cases m <;> cases p <;> decide

theorem db_ungranted_query_not_advertised (s m p : Bool) :
    "query" ∉ dbAdvertisedVerbs s false m p := by
  cases s <;> cases m <;> cases p <;> decide

theorem db_ungranted_mutate_not_advertised (s q p : Bool) :
    "mutate" ∉ dbAdvertisedVerbs s q false p := by
  cases s <;> cases q <;> cases p <;> decide

theorem db_ungranted_p2p_not_advertised (s q m : Bool) :
    "p2p" ∉ dbAdvertisedVerbs s q m false := by
  cases s <;> cases q <;> cases m <;> decide

theorem db_help_always_advertised (s q m p : Bool) :
    "help" ∈ dbAdvertisedVerbs s q m p := by
  cases s <;> cases q <;> cases m <;> cases p <;> decide

/-- Whether `db p2p` help advertises mutating replication and enrollment verbs. -/
def dbP2pAdvertisesMutate (granted mutateEnabled : Bool) : Bool :=
  granted && mutateEnabled

theorem db_p2p_ungranted_never_advertises_mutate (mutateEnabled : Bool) :
    dbP2pAdvertisesMutate false mutateEnabled = false := rfl

theorem db_p2p_readonly_never_advertises_mutate (granted : Bool) :
    dbP2pAdvertisesMutate granted false = false := by
  cases granted <;> rfl

/-- Actions advertised by `lsp` for the effective `FileCap` of a call; `request`
admits only read methods, so `requestWrite` is never advertised. -/
def lspAdvertisedActions : FileCap → List LspAction
  | .off => []
  | .readOnly =>
      [ .status
      , .reload
      , .capabilities
      , .diagnostics
      , .definition
      , .typeDefinition
      , .implementation
      , .references
      , .hover
      , .symbols
      , .codeActionsList
      , .requestRead
      ]
  | .readWrite =>
      [ .status
      , .reload
      , .capabilities
      , .diagnostics
      , .definition
      , .typeDefinition
      , .implementation
      , .references
      , .hover
      , .symbols
      , .codeActionsList
      , .requestRead
      , .rename
      , .renameFile
      , .codeActionsApply
      ]

theorem lsp_advertised_actions_authorized (cap : FileCap) (action : LspAction)
    (h : action ∈ lspAdvertisedActions cap) :
    lspActionAuthorized true cap action := by
  cases cap <;> cases action <;>
    simp_all [lspAdvertisedActions, lspActionAuthorized, lspAdvertised, LspAction.mutates]

theorem lsp_readonly_never_advertises_mutating (action : LspAction)
    (h : action.mutates = true) :
    action ∉ lspAdvertisedActions FileCap.readOnly := by
  intro hadv
  exact readonly_rejects_mutating action h
    (lsp_advertised_actions_authorized FileCap.readOnly action hadv)

theorem lsp_readonly_excludes_rename_rename_file_and_apply :
    LspAction.rename ∉ lspAdvertisedActions FileCap.readOnly ∧
      LspAction.renameFile ∉ lspAdvertisedActions FileCap.readOnly ∧
      LspAction.codeActionsApply ∉ lspAdvertisedActions FileCap.readOnly := by
  decide

theorem lsp_off_never_advertises :
    lspAdvertisedActions FileCap.off = [] := rfl

/-- `agent` verbs advertised to a caller: `new` only when delegated targets exist. -/
def agentAdvertisedVerbs (canNew : Bool) : List String :=
  ["list"] ++
  (if canNew then ["new"] else []) ++
  ["message", "sessions", "read", "interrupt", "stop", "resume", "help"]

theorem agent_ungranted_new_not_advertised :
    "new" ∉ agentAdvertisedVerbs false := by
  decide

/-- `goal` verbs advertised to a caller: `create` only when goal creation is enabled. -/
def goalAdvertisedVerbs (canCreate : Bool) : List String :=
  ["get"] ++
  (if canCreate then ["create"] else []) ++
  ["update", "help"]

theorem goal_ungranted_create_not_advertised :
    "create" ∉ goalAdvertisedVerbs false := by
  decide

end ToolPolicy.AdvertisedSurface
