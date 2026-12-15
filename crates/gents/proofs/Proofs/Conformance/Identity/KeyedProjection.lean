import Proofs.Store.Identity.KeyedProjection
import Proofs.Conformance.Family

namespace Identity.KeyedProjection

deriving instance Lean.ToJson for MutationCollection, ProjectionMode, ProjectionActorAuthority, AgentProjectionDispatch

attribute [conformance_function] projectionMode agentProjectionDispatch fullReconcileDefers

/-- One Agent fixture row in an `affectedAgents` conformance scenario. -/
structure AgentFixture where
  key : String
  enabled : Bool
  managed : Bool
  contextId : Option String
  deriving BEq, DecidableEq, Repr, Lean.ToJson

/-- One AgentContext fixture row in an `affectedAgents` conformance scenario. -/
structure ContextFixture where
  key : String
  contextId : String
  toolsId : Option String
  deriving BEq, DecidableEq, Repr, Lean.ToJson

/-- One Tools fixture row in an `affectedAgents` conformance scenario.
`surfaceIds = none` exercises the wildcard (`surface_tools_all`) path. -/
structure ToolsFixture where
  key : String
  toolsId : String
  surfaceIds : Option (List String)
  deriving BEq, DecidableEq, Repr, Lean.ToJson

/-- One DatastoreToolSurface fixture row in an `affectedAgents` conformance scenario. -/
structure SurfaceFixture where
  key : String
  surfaceId : String
  deriving BEq, DecidableEq, Repr, Lean.ToJson

inductive MutationKind where
  | create
  | update
  | delete
  deriving BEq, DecidableEq, Repr, Lean.ToJson

structure AffectedInput where
  name : String
  agents : List AgentFixture
  contexts : List ContextFixture
  tools : List ToolsFixture
  surfaces : List SurfaceFixture
  collection : MutationCollection
  op : MutationKind
  targetKey : String
  nextAgent : Option AgentFixture
  nextContext : Option ContextFixture
  nextTools : Option ToolsFixture
  nextSurface : Option SurfaceFixture
  deriving Repr, Lean.ToJson

private def lookupAssoc {α : Type} (rows : List (String × α)) (k : String) : Option α :=
  (rows.find? fun p => p.1 == k).map Prod.snd

private def toNodeConfig (agents : List AgentFixture) (contexts : List ContextFixture)
    (tools : List ToolsFixture) (surfaces : List SurfaceFixture) (extraDoc : String) : NodeConfig :=
  let docs :=
    (agents.map (·.key) ++ contexts.map (·.key) ++ tools.map (·.key) ++
      surfaces.map (·.key) ++ [extraDoc]).eraseDups
  { docs
    agents := lookupAssoc (agents.map fun a =>
      (a.key, ⟨true, a.enabled, a.managed, a.key, a.contextId⟩))
    contexts := lookupAssoc (contexts.map fun c =>
      (c.key, ⟨true, c.contextId, c.toolsId⟩))
    tools := lookupAssoc (tools.map fun t =>
      (t.key, ⟨true, t.toolsId, t.surfaceIds, 0⟩))
    surfaces := lookupAssoc (surfaces.map fun s =>
      (s.key, ⟨true, s.surfaceId, 0⟩)) }

private def applyOp {α : Type} (keyOf : α → String) (rows : List α)
    (op : MutationKind) (targetKey : String) (next : Option α) : List α :=
  let without := rows.filter fun r => keyOf r != targetKey
  match op, next with
  | .delete, _ => without
  | .create, some row => without ++ [row]
  | .update, some row => without ++ [row]
  | _, none => without

/-- The exact agent keys `isAffected` selects for `input`, sorted
lexicographically to match Rust `BTreeSet` iteration order. -/
def expectedAffected (i : AffectedInput) : List String :=
  let before := toNodeConfig i.agents i.contexts i.tools i.surfaces i.targetKey
  let afterAgents := match i.collection with
    | .agent => applyOp (·.key) i.agents i.op i.targetKey i.nextAgent
    | _ => i.agents
  let afterContexts := match i.collection with
    | .agentContext => applyOp (·.key) i.contexts i.op i.targetKey i.nextContext
    | _ => i.contexts
  let afterTools := match i.collection with
    | .tools => applyOp (·.key) i.tools i.op i.targetKey i.nextTools
    | _ => i.tools
  let afterSurfaces := match i.collection with
    | .datastoreToolSurface => applyOp (·.key) i.surfaces i.op i.targetKey i.nextSurface
    | _ => i.surfaces
  let after := toNodeConfig afterAgents afterContexts afterTools afterSurfaces i.targetKey
  let allAgentKeys := (i.agents.map (·.key) ++ afterAgents.map (·.key)).eraseDups
  let affected := allAgentKeys.filter (isAffected before after i.collection i.targetKey)
  affected.mergeSort (· ≤ ·)

private def baseSurfaces : List SurfaceFixture :=
  [⟨"surf-a", "surf-a"⟩, ⟨"surf-b", "surf-b"⟩]

private def baseTools : List ToolsFixture :=
  [⟨"tools-a", "tools-a", some ["surf-a"]⟩,
   ⟨"tools-b", "tools-b", some ["surf-b"]⟩,
   ⟨"tools-c", "tools-c", some ["surf-c"]⟩,
   ⟨"tools-wild", "tools-wild", none⟩]

private def baseContexts : List ContextFixture :=
  [⟨"ctx-a", "ctx-a", some "tools-a"⟩,
   ⟨"ctx-a2", "ctx-a2", some "tools-a"⟩,
   ⟨"ctx-b", "ctx-b", some "tools-b"⟩,
   ⟨"ctx-c", "ctx-c", some "tools-c"⟩,
   ⟨"ctx-wild", "ctx-wild", some "tools-wild"⟩]

private def baseAgents : List AgentFixture :=
  [⟨"a1", true, true, some "ctx-a"⟩,
   ⟨"a2", true, true, some "ctx-a2"⟩,
   ⟨"a3", true, true, some "ctx-b"⟩,
   ⟨"a4", true, true, some "ctx-c"⟩,
   ⟨"a-wild", true, true, some "ctx-wild"⟩,
   ⟨"a-disabled", false, true, some "ctx-a"⟩,
   ⟨"a-foreign", true, false, some "ctx-a"⟩]

private def mkCase (name : String) (collection : MutationCollection) (op : MutationKind)
    (targetKey : String)
    (nextAgent : Option AgentFixture := none)
    (nextContext : Option ContextFixture := none)
    (nextTools : Option ToolsFixture := none)
    (nextSurface : Option SurfaceFixture := none)
    (agents : List AgentFixture := baseAgents)
    (contexts : List ContextFixture := baseContexts)
    (tools : List ToolsFixture := baseTools)
    (surfaces : List SurfaceFixture := baseSurfaces) : AffectedInput :=
  { name, agents, contexts, tools, surfaces, collection, op, targetKey,
    nextAgent, nextContext, nextTools, nextSurface }

def affectedCases : List AffectedInput :=
  [mkCase "agent_create" .agent .create "a-new"
      (nextAgent := some ⟨"a-new", true, true, some "ctx-a"⟩),
   mkCase "agent_update_switch_context" .agent .update "a1"
      (nextAgent := some ⟨"a1", true, true, some "ctx-b"⟩),
   mkCase "agent_disable" .agent .update "a1"
      (nextAgent := some ⟨"a1", false, true, some "ctx-a"⟩),
   mkCase "agent_delete" .agent .delete "a1",
   mkCase "context_update_tools" .agentContext .update "ctx-a"
      (nextContext := some ⟨"ctx-a", "ctx-a", some "tools-b"⟩),
   mkCase "context_rename_id" .agentContext .update "ctx-a"
      (nextContext := some ⟨"ctx-a", "ctx-c", some "tools-a"⟩)
      (contexts := baseContexts.filter (·.key != "ctx-c")),
   mkCase "context_delete" .agentContext .delete "ctx-a",
   mkCase "tools_update_shared" .tools .update "tools-a"
      (nextTools := some ⟨"tools-a", "tools-a", some ["surf-a"]⟩),
   mkCase "tools_rename_id" .tools .update "tools-a"
      (nextTools := some ⟨"tools-a", "tools-c", some ["surf-a"]⟩)
      (tools := baseTools.filter (·.key != "tools-c")),
   mkCase "tools_delete" .tools .delete "tools-a",
   mkCase "surface_update_selected_and_wildcard" .datastoreToolSurface .update "surf-a"
      (nextSurface := some ⟨"surf-a", "surf-a"⟩),
   mkCase "surface_rename_id" .datastoreToolSurface .update "surf-a"
      (nextSurface := some ⟨"surf-a", "surf-c"⟩),
   mkCase "surface_delete" .datastoreToolSurface .delete "surf-a",
   mkCase "disabled_and_foreign_untouched" .agentContext .update "ctx-only-inactive"
      (nextContext := some ⟨"ctx-only-inactive", "ctx-only-inactive", some "tools-b"⟩)
      (agents := [⟨"a-dis", false, true, some "ctx-only-inactive"⟩,
                  ⟨"a-for", true, false, some "ctx-only-inactive"⟩,
                  ⟨"a-other", true, true, some "ctx-b"⟩])
      (contexts := [⟨"ctx-only-inactive", "ctx-only-inactive", some "tools-a"⟩,
                    ⟨"ctx-b", "ctx-b", some "tools-b"⟩]),
   mkCase "other_collection_skips" .other .create "pack-1"]

/-- Affected-Agent selection across create, update, logical-ID rename, delete,
shared Tools, wildcard surfaces, inactive/foreign Agents, and unrelated
collections. -/
@[conformance_family]
def affectedAgents : Conformance.Family AffectedInput (List String) where
  inputs := affectedCases
  model := expectedAffected

end Identity.KeyedProjection
