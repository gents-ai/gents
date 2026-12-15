import Proofs.Store.Identity.Household

namespace Identity.AgentMemoryAccess

open Identity.Household

/-- A Node owned by `user` with an administrator `admin`, and three Agents the
user created: `worker-agent` executed by `worker`, `peer-agent` executed by
`peer` and `other-agent` executed by `other`. `peer` holds `memory_reader` and
`auditor` holds the configuration `reader` on `worker-agent`. `worker` recorded
the experience row `problem` and the fact `note`, both filed under its own
Agent. -/
def fixture : State :=
  let base : State :=
    { objects := [⟨"nodes", "node", "user"⟩, ⟨"agent_memory", "problem", "worker"⟩,
        ⟨"agent_memory_facts", "note", "worker"⟩]
    , relations := [⟨"nodes", "node", "administrator", .actor "admin"⟩,
        ⟨"agents", "worker-agent", "memory_reader", .actor "peer"⟩,
        ⟨"agents", "worker-agent", "reader", .actor "auditor"⟩,
        ⟨"agent_memory", "problem", "parent", .object "agents" "worker-agent"⟩,
        ⟨"agent_memory_facts", "note", "parent", .object "agents" "worker-agent"⟩]
    , enrolled := [] }
  let agents := [("worker-agent", "worker"), ("peer-agent", "peer"), ("other-agent", "other")]
  agents.foldl (fun state (agentId, executor) =>
    commitAgentCreation state agentId "user" executor "node" "runtime" true) base

def rights (state : State) (resource actor id : String) : Bool × Bool × Bool :=
  (allowed 8 state actor resource id "read",
   allowed 8 state actor resource id "update",
   allowed 8 state actor resource id "delete")

/-- Read, update and delete on an experience row. -/
def access (state : State) (actor id : String) : Bool × Bool × Bool :=
  rights state "agent_memory" actor id

/-- Read, update and delete on a fact. -/
def factAccess (state : State) (actor id : String) : Bool × Bool × Bool :=
  rights state "agent_memory_facts" actor id

/-- Whether `actor` may file an experience row and a fact under `agentId`. -/
def files (state : State) (actor agentId : String) : Bool × Bool :=
  (gatedCreateAllowed policy state actor "agent_memory" "agents" agentId,
   gatedCreateAllowed policy state actor "agent_memory_facts" "agents" agentId)

def memoryReader (agentId : String) (subject : DID) : Relation :=
  ⟨"agents", agentId, "memory_reader", .actor subject⟩

def memoryFactReader (agentId : String) (subject : DID) : Relation :=
  ⟨"agents", agentId, "memory_fact_reader", .actor subject⟩

/-- The Agent reads, updates and deletes the experience and the facts it
recorded, and files both under its own Agent. -/
theorem the_agent_controls_its_memory :
    access fixture "worker" "problem" = (true, true, true) ∧
      factAccess fixture "worker" "note" = (true, true, true) ∧
      files fixture "worker" "worker-agent" = (true, true) := by
  native_decide

/-- The user who owns the Node and a Node administrator control the Agent's
memory through `session_admin`, and read its experience through `memory_read`
and its facts through `memory_fact_read`. -/
theorem node_administration_controls_memory :
    ["user", "admin"].map (fun actor => (access fixture actor "problem",
      factAccess fixture actor "note")) =
      [((true, true, true), (true, true, true)), ((true, true, true), (true, true, true))] := by
  native_decide

/-- A `memory_reader` reads the Agent's experience and never writes it; so does
a configuration `reader`. Neither reads its facts. -/
theorem a_memory_reader_reads_experience_but_not_facts :
    ["peer", "auditor"].map (fun actor => (access fixture actor "problem",
      factAccess fixture actor "note")) =
      [((true, false, false), (false, false, false)),
        ((true, false, false), (false, false, false))] := by
  native_decide

/-- An Agent with no grant on the memory's Agent, even one the same user
created on the same Node, neither reads nor writes it. -/
theorem an_unrelated_agent_has_no_access :
    ["other", "stranger"].map (fun actor => (access fixture actor "problem",
      factAccess fixture actor "note")) =
      [((false, false, false), (false, false, false)),
        ((false, false, false), (false, false, false))] := by
  native_decide

/-- Decision (operator, H2): memory is filed under an Agent only by the Agent
itself or by whoever holds its `session_admin`, here the Node's owner and
administrator. Another Agent of the same Node, a `memory_reader`, a
configuration `reader` and a stranger file neither experience nor facts under
it. -/
theorem only_the_agent_and_its_administrators_file_memory :
    ["worker", "user", "admin", "other", "peer", "auditor", "stranger"].map
      (files fixture · "worker-agent") =
      [(true, true), (true, true), (true, true), (false, false), (false, false),
        (false, false), (false, false)] := by
  native_decide

/-- The gate holds for a parent link as for a creation: an Agent links a row
it owns to its own Agent and never to another's, so a row it created elsewhere
is not filed under another Agent afterwards. -/
theorem an_agent_links_its_rows_only_to_its_own_agent :
    ["agent_memory", "agent_memory_facts"].map (fun resource =>
      let forged := directCreate fixture "other" resource "forged" true true
      (grantAdmitted forged "other" ⟨resource, "forged", "parent", .object "agents" "worker-agent"⟩,
       grantAdmitted forged "other" ⟨resource, "forged", "parent", .object "agents" "other-agent"⟩)) =
      [(false, true), (false, true)] := by
  native_decide

/-- A value one unique index of the memory collections holds: the index, the
Agent document the row is filed under (`parent`, its gated parent field
`agent_doc_id`) and the indexed value. -/
structure IndexedKey where
  index : String
  parent : String
  key : String
  deriving DecidableEq, Repr

/-- Whether a memory row's unique index refuses it: the index already holds
its value under the same Agent. Decision (operator, re-review H2): every unique
index of the six memory collections is composite with the gated parent field
`agent_doc_id`: `problem_key` (`AgentMemoryProblem`), `attempt_key`
(`AgentMemoryAttempt`), `outcome_key` (`AgentMemoryOutcome`),
`from_problem_key` (`AgentMemoryAlias`), and `memory_key` and `content_hash`
(`AgentMemory`), each unique together with `agent_doc_id`; the alias guard
(`AgentMemoryAliasGuard`) is unique on `agent_doc_id` alone, one per Agent (its
value is empty here). So a value is unique per Agent and the create gate
decides who files under each Agent (`files`): rows under other Agents never
refuse a create (`other_agents_rows_never_refuse_a_create`), and a value is
taken under an Agent only through that Agent's gate
(`a_key_is_taken_only_through_its_agents_gate`). External premise (DefraDB): a
unique index refuses a create exactly when a row of its collection holds equal
values in every field of the index, whoever filed that row and whether or not
the creator may read it; `agent_doc_id` is `@immutable`, so a row stays under
the Agent its create was gated on. -/
def keyTaken (rows : List IndexedKey) (row : IndexedKey) : Bool :=
  rows.contains row

/-- The indexes before the decision: on the value alone, or with the ungated
`agent_did` (the facts' content hash), so global to their collection. Another
Agent could file a row under its own Agent holding this Agent's value and
refuse this Agent's create (`another_agent_never_takes_a_key`). -/
def keyTakenGlobally (rows : List IndexedKey) (row : IndexedKey) : Bool :=
  rows.any fun other => other.index == row.index && other.key == row.key

/-- Whether `actor` may create the memory row `row` of `resource`: the create
gate admits it under the Agent it names, and its unique index does not hold its
value under that Agent. -/
def createAdmitted (state : State) (rows : List IndexedKey) (actor resource : String)
    (row : IndexedKey) : Bool :=
  gatedCreateAllowed policy state actor resource "agents" row.parent && !keyTaken rows row

/-- One create of a memory row, with the ACP state its transaction checks the
gate in. -/
structure Filing where
  state : State
  actor : DID
  resource : String
  row : IndexedKey

/-- The values an index holds after a create: the row's, when it is admitted. -/
def fileRow (rows : List IndexedKey) (filing : Filing) : List IndexedKey :=
  if createAdmitted filing.state rows filing.actor filing.resource filing.row then
    filing.row :: rows
  else rows

/-- The values an index holds after creates in order, from none. -/
def fileAll (filings : List Filing) : List IndexedKey :=
  filings.foldl fileRow []

/-- Rows filed under other Agents, by anyone and through any Agent's gate,
never refuse a create: it is admitted exactly as without them. -/
theorem other_agents_rows_never_refuse_a_create (state : State) (others rows : List IndexedKey)
    (actor resource : String) (row : IndexedKey)
    (hothers : ∀ other ∈ others, other.parent ≠ row.parent) :
    createAdmitted state (others ++ rows) actor resource row =
      createAdmitted state rows actor resource row := by
  have hfree : row ∉ others := fun hrow => hothers row hrow rfl
  simp [createAdmitted, keyTaken, hfree]

/-- Every value creates add to `init` passed the gate of the Agent it is held
under. -/
theorem filed_rows_passed_their_agents_gate (filings : List Filing) (init : List IndexedKey)
    (row : IndexedKey) (h : row ∈ filings.foldl fileRow init) :
    row ∈ init ∨ ∃ filing ∈ filings, filing.row = row ∧
      gatedCreateAllowed policy filing.state filing.actor filing.resource "agents" row.parent =
        true := by
  induction filings generalizing init with
  | nil => exact Or.inl h
  | cons filing rest ih =>
    rcases ih _ h with hinit | ⟨other, hother, hrow, hgate⟩
    · unfold fileRow at hinit
      split at hinit
      · rename_i hadmitted
        rcases List.mem_cons.mp hinit with rfl | hold
        · simp only [createAdmitted, Bool.and_eq_true] at hadmitted
          exact Or.inr ⟨filing, List.mem_cons_self _ _, rfl, hadmitted.1⟩
        · exact Or.inl hold
      · exact Or.inl hinit
    · exact Or.inr ⟨other, List.mem_cons_of_mem _ hother, hrow, hgate⟩

/-- A value is taken under an Agent only by a create that passed that Agent's
gate in the ACP state its transaction checked, so by a holder of its
`memory_write` (`only_the_agent_and_its_administrators_file_memory`). -/
theorem a_key_is_taken_only_through_its_agents_gate (filings : List Filing) (row : IndexedKey)
    (h : keyTaken (fileAll filings) row = true) :
    ∃ filing ∈ filings, filing.row = row ∧
      gatedCreateAllowed policy filing.state filing.actor filing.resource "agents" row.parent =
        true := by
  rcases filed_rows_passed_their_agents_gate filings [] row (List.elem_iff.mp h) with
    hnil | hfiled
  · simp at hnil
  · exact hfiled

/-- `other` files a problem under its own Agent with the key of `worker`'s
problem, and cannot file it under `worker-agent`. An index on the value alone
would then refuse `worker`'s create; keyed per Agent, it is admitted. -/
theorem another_agent_never_takes_a_key :
    let theirs : IndexedKey := ⟨"problem_key", "other-agent", "key"⟩
    let ours : IndexedKey := ⟨"problem_key", "worker-agent", "key"⟩
    createAdmitted fixture [] "other" "agent_memory" theirs = true ∧
      createAdmitted fixture [] "other" "agent_memory" ours = false ∧
      keyTakenGlobally [theirs] ours = true ∧
      createAdmitted fixture [theirs] "worker" "agent_memory" ours = true := by
  native_decide

/-- One `memory_reader` relationship on the Agent shares every experience row,
including rows recorded after the grant; no relationship per row is needed. -/
theorem one_grant_shares_every_row :
    let recorded := apply (directCreate fixture "worker" "agent_memory" "later" true true)
      (.grantAs "worker" ⟨"agent_memory", "later", "parent", .object "agents" "worker-agent"⟩)
    access recorded "worker" "later" = (true, true, true) ∧
      access recorded "peer" "later" = (true, false, false) ∧
      access recorded "other" "later" = (false, false, false) := by
  native_decide

/-- An administrator of the Agent grants `memory_reader`, which shares its
experience and not its facts. -/
theorem administrator_grants_memory_reader :
    grantAdmitted fixture "admin" (memoryReader "worker-agent" "other") = true ∧
      (let granted := apply fixture (.grantAs "admin" (memoryReader "worker-agent" "other"))
       (access granted "other" "problem", factAccess granted "other" "note")) =
        ((true, false, false), (false, false, false)) := by
  native_decide

/-- The Agent itself, as its executor, shares its own experience. -/
theorem the_agent_shares_its_own_memory :
    grantAdmitted fixture "worker" (memoryReader "worker-agent" "other") = true ∧
      access (apply fixture (.grantAs "worker" (memoryReader "worker-agent" "other")))
        "other" "problem" = (true, false, false) := by
  native_decide

/-- An executor shares only its own Agent's experience, and manages no other
relation, `memory_fact_reader` included; a `memory_reader` cannot pass its
read on. -/
theorem an_executor_shares_only_its_own_memory :
    mayManage fixture "other" (memoryReader "worker-agent" "other") = false ∧
      mayManage fixture "peer" (memoryReader "worker-agent" "other") = false ∧
      ["parent", "reader", "workspace_selected_by", "session_writer", "administrator", "executor",
        "config_writer", "host", "memory_fact_reader"].all (fun relation =>
          !mayManage fixture "worker" ⟨"agents", "worker-agent", relation, .actor "other"⟩) = true := by
  native_decide

/-- Decision (operator, M8): only an administrator shares an Agent's facts.
Neither the Agent itself, as its executor, nor a `memory_reader` grants
`memory_fact_reader`; an administrator's grant lets its subject read the facts
and never write them. -/
theorem only_an_administrator_shares_facts :
    grantAdmitted fixture "worker" (memoryFactReader "worker-agent" "peer") = false ∧
      grantAdmitted fixture "peer" (memoryFactReader "worker-agent" "peer") = false ∧
      grantAdmitted fixture "admin" (memoryFactReader "worker-agent" "peer") = true ∧
      factAccess (apply fixture (.grantAs "admin" (memoryFactReader "worker-agent" "peer")))
        "peer" "note" = (true, false, false) := by
  native_decide

/-- Revoking `memory_reader` withdraws the read, whoever granted it. -/
theorem revoked_memory_reader_stops_reading :
    access (apply fixture (.revokeAs "worker" (memoryReader "worker-agent" "peer")))
      "peer" "problem" = (false, false, false) := by
  native_decide

/-- `memory_reader` reaches nothing but `memory_read`: no other permission
names it and no relation takes it as a userset. -/
theorem memory_reader_grants_only_memory_read :
    (policy.all fun resource => resource.permissions.all fun permission =>
      !permission.relations.contains "memory_reader" ||
        ((resource.name == "agents" || resource.name == "tenant_agents") &&
          permission.name == "memory_read")) = true ∧
    (policy.all fun resource => resource.relations.all fun relation =>
      relation.types.all fun type => !type.endsWith "->memory_reader") = true := by
  native_decide

/-- `memory_fact_reader` reaches nothing but `memory_fact_read`, which only
facts inherit. -/
theorem memory_fact_reader_grants_only_memory_fact_read :
    (policy.all fun resource => resource.permissions.all fun permission =>
      !permission.relations.contains "memory_fact_reader" ||
        ((resource.name == "agents" || resource.name == "tenant_agents") &&
          permission.name == "memory_fact_read")) = true ∧
    (policy.all fun resource => resource.permissions.all fun permission =>
      !permission.parents.contains ("parent", "memory_fact_read") ||
        resource.name == "agent_memory_facts") = true ∧
    (policy.all fun resource => resource.relations.all fun relation =>
      relation.types.all fun type => !type.endsWith "->memory_fact_reader") = true := by
  native_decide

/-- A permission that names no relation and inherits only `inherited` through
`parent` is held by the document's native owner, or through `inherited` on an
object the document names as parent. -/
theorem allowedIn_through_parent {definitions : List ResourceDefinition} {fuel : Nat}
    {state : State} {actor resource id permission inherited : String}
    (hdefinition : ((definitions.find? (·.name == resource)).bind
      fun definition => definition.permissions.find? (·.name == permission)).map
        (fun definition => (definition.relations, definition.parents)) =
          some ([], [("parent", inherited)]))
    (h : allowedIn definitions (fuel + 1) state actor resource id permission = true) :
    (∃ object ∈ state.objects, object.resource = resource ∧ object.id = id ∧
        object.owner = actor) ∨
      ∃ parentResource parentId,
        (⟨resource, id, "parent", .object parentResource parentId⟩ : Relation) ∈ state.relations ∧
          allowedIn definitions fuel state actor parentResource parentId inherited = true := by
  simp only [allowedIn] at h
  split at h
  · rename_i object definition hobject hpermission
    rw [hpermission] at hdefinition
    simp only [Option.map_some', Option.some.injEq, Prod.mk.injEq] at hdefinition
    obtain ⟨hrelations, hparents⟩ := hdefinition
    rw [hrelations, hparents] at h
    have hfound := List.find?_some hobject
    simp only [Bool.and_eq_true, beq_iff_eq] at hfound
    simp only [List.any_nil, Bool.or_false, List.any_cons, Bool.or_eq_true, beq_iff_eq,
      List.any_eq_true, Bool.and_eq_true] at h
    rcases h with howner | ⟨fact, hmember, ⟨⟨hresource, hid⟩, hrelation⟩, hsubject⟩
    · exact Or.inl ⟨object, List.mem_of_find?_eq_some hobject, hfound.1, hfound.2, howner⟩
    · right
      obtain ⟨factResource, factId, factRelation, subject⟩ := fact
      cases subject with
      | object parentResource parentId =>
        simp only at hresource hid hrelation hsubject
        subst hresource hid hrelation
        exact ⟨parentResource, parentId, hmember, hsubject⟩
      | _ => simp at hsubject
  · rename_i object hobject hnone
    rw [hnone] at hdefinition
    simp at hdefinition
  · simp at h

/-- Document ACP decides every delete of a memory row, experience or fact: only
its native owner or whoever holds `session_admin` on an object the row names as
parent, which is an Agent (`memory_parent_is_an_agent`). Decision (operator):
the memory tool deletes nothing and adds no node operation
(`Configuration.memory_adds_no_operation_source`). `forget` is a tombstone, an
update of `forgotten_at` on a fact the Agent owns
(`the_agent_controls_its_memory`), so deleting memory rows stays with the
Agent's `session_admin` holders, such as the Node's owner and administrators. -/
theorem memory_delete_is_owner_or_session_admin (fuel : Nat) (state : State)
    (actor resource id : String)
    (hresource : resource = "agent_memory" ∨ resource = "agent_memory_facts")
    (h : allowed (fuel + 1) state actor resource id "delete" = true) :
    (∃ object ∈ state.objects, object.resource = resource ∧ object.id = id ∧
        object.owner = actor) ∨
      ∃ parentResource parentId,
        (⟨resource, id, "parent", .object parentResource parentId⟩ : Relation) ∈ state.relations ∧
          allowed fuel state actor parentResource parentId "session_admin" = true := by
  refine allowedIn_through_parent ?_ h
  rcases hresource with rfl | rfl <;> native_decide

/-- A memory row's parent relationship names an Agent: the relation's type
admits no other subject. -/
theorem memory_parent_is_an_agent (resource id parentResource parentId : String)
    (hresource : resource = "agent_memory" ∨ resource = "agent_memory_facts")
    (h : subjectAdmitted ⟨resource, id, "parent", .object parentResource parentId⟩ = true) :
    parentResource = "agents" := by
  have htypes : ((policy.find? (·.name == resource)).bind
      fun definition => definition.relations.find? (·.name == "parent")).map (·.types) =
        some ["agents"] := by
    rcases hresource with rfl | rfl <;> native_decide
  simp only [subjectAdmitted, subjectAdmittedIn, typeAdmitted, subjectType, Bool.or_false] at h
  split at h
  · rename_i definition hdefinition
    rw [hdefinition] at htypes
    simp only [Option.map_some', Option.some.injEq] at htypes
    simp only [htypes, List.isEmpty_cons, Bool.false_or, List.contains_cons, List.contains_nil,
      Bool.or_false, beq_iff_eq] at h
    exact h
  · simp at h

/-- `owner` on a document whose resource declares no permission of that name
is held by the document's owner alone. -/
theorem allowedIn_owner {definitions : List ResourceDefinition} {fuel : Nat}
    {state : State} {actor resource id : String} {object : Object}
    (hobject : state.objects.find? (fun object => object.resource == resource && object.id == id) =
      some object)
    (hnone : (definitions.find? (·.name == resource)).bind
      (fun r => r.permissions.find? (·.name == "owner")) = none) :
    allowedIn definitions (fuel + 1) state actor resource id "owner" = (object.owner == actor) := by
  simp only [allowedIn, hobject, hnone]
  rfl

/-- A relation the resource declares, and names no permission after, is held
through a relationship naming the actor, everyone, or a userset the actor is
in. -/
theorem allowedIn_named_relation {definitions : List ResourceDefinition} {fuel : Nat}
    {state : State} {actor resource id relation : String} {object : Object}
    (hobject : state.objects.find? (fun object => object.resource == resource && object.id == id) =
      some object)
    (hnone : (definitions.find? (·.name == resource)).bind
      (fun r => r.permissions.find? (·.name == relation)) = none)
    (hnotOwner : relation ≠ "owner")
    (hdeclared : ((definitions.find? (·.name == resource)).map (fun definition =>
      definition.relations.any (·.name == relation))).getD false = true)
    {fact : Relation} (hmember : fact ∈ state.relations) (hresource : fact.resource = resource)
    (hid : fact.id = id) (hrelation : fact.relation = relation)
    (hsubject : fact.subject = .actor actor ∨ fact.subject = .wildcard ∨
      ∃ target targetId targetRelation, fact.subject = .entitySet target targetId targetRelation ∧
        allowedIn definitions fuel state actor target targetId targetRelation = true) :
    allowedIn definitions (fuel + 1) state actor resource id relation = true := by
  simp only [allowedIn, hobject, hnone]
  rw [if_neg (by simpa using hnotOwner), hdeclared, Bool.true_and, List.any_eq_true]
  refine ⟨fact, hmember, ?_⟩
  obtain ⟨factResource, factId, factRelation, subject⟩ := fact
  simp only at hresource hid hrelation hsubject
  subst hresource hid hrelation
  rcases hsubject with rfl | rfl | ⟨target, targetId, targetRelation, rfl, hallowed⟩ <;>
    simp [*]

/-- Whether every `agent_manager` relationship of Node `node` names that
Node's own administrators. Decision (maintainer, 2026-11-13,
`Tools.SelfConfig.CategoryGrants`): `agent_manager` takes only the userset of
the Node's administrators. Premise: the relation's type, `nodes->administrator`,
does not fix which Node, so the decision holds by its writers: Gents itself
writes no `agent_manager` relationship, and its policy tools refuse an actor as
the subject (`no_actor_is_granted_agent_manager`). -/
def catalogNamesItsAdministrators (state : State) (node : String) : Prop :=
  ∀ fact ∈ state.relations, fact.resource = "nodes" → fact.id = node →
    fact.relation = "agent_manager" → fact.subject = .entitySet "nodes" node "administrator"

/-- A userset's type is never `actor`: it names its relation after `->`. -/
theorem entity_set_is_not_an_actor_type (resource id relation : String) :
    subjectType (.entitySet resource id relation) ≠ "actor" := by
  intro h
  have hdata := congrArg String.data h
  simp only [subjectType] at hdata
  have hmem : '-' ∈ (resource ++ "->" ++ relation).data := by
    simp [String.data_append]
  rw [hdata] at hmem
  revert hmem
  decide

/-- A Node's `administrator` relationship that passed its type restriction
names an actor or everyone, never a userset. -/
theorem a_node_administrator_is_not_a_userset {fact : Relation}
    (hresource : fact.resource = "nodes") (hrelation : fact.relation = "administrator")
    (h : subjectAdmitted fact = true) :
    ∀ resource id relation, fact.subject ≠ .entitySet resource id relation := by
  intro resource id relation hsubject
  have htypes : ((policy.find? (·.name == "nodes")).bind
      fun definition => definition.relations.find? (·.name == "administrator")).map (·.types) =
        some ["actor"] := by
    native_decide
  obtain ⟨factResource, factId, factRelation, subject⟩ := fact
  simp only at hresource hrelation hsubject
  subst hresource hrelation hsubject
  simp only [subjectAdmitted, subjectAdmittedIn, typeAdmitted, Bool.or_false] at h
  split at h
  · rename_i definition hdefinition
    rw [hdefinition] at htypes
    simp only [Option.map_some', Option.some.injEq] at htypes
    simp only [htypes, List.isEmpty_cons, Bool.false_or, List.contains_cons, List.contains_nil,
      Bool.or_false, beq_iff_eq] at h
    exact entity_set_is_not_an_actor_type resource id relation h
  · simp at h

/-- Whoever holds a Node's `administrator` is named by one of its
`administrator` relationships, as itself or through the wildcard, when they
passed their type restriction. -/
theorem node_administrator_is_named (fuel : Nat) (state : State) (actor node : String)
    (hadmitted : ∀ fact ∈ state.relations, fact.resource = "nodes" → subjectAdmitted fact = true)
    (h : allowed fuel state actor "nodes" node "administrator" = true) :
    ∃ fact ∈ state.relations, fact.resource = "nodes" ∧ fact.id = node ∧
      fact.relation = "administrator" ∧ (fact.subject = .actor actor ∨ fact.subject = .wildcard) := by
  have hnone : (policy.find? (·.name == "nodes")).bind
      (fun r => r.permissions.find? (·.name == "administrator")) = none :=
    Option.isNone_iff_eq_none.mp (by native_decide)
  cases fuel with
  | zero => simp [allowed, allowedIn] at h
  | succ fuel =>
    simp only [allowed, allowedIn] at h
    split at h
    · rename_i object definition hobject hpermission
      rw [hnone] at hpermission
      cases hpermission
    · rename_i object hobject _
      simp only [if_neg (by decide : ¬ ("administrator" == "owner") = true)] at h
      simp only [Bool.and_eq_true, List.any_eq_true] at h
      obtain ⟨-, fact, hmember, hfact, hsubject⟩ := h
      simp only [beq_iff_eq] at hfact
      obtain ⟨⟨hresource, hid⟩, hrelation⟩ := hfact
      refine ⟨fact, hmember, hresource, hid, hrelation, ?_⟩
      obtain ⟨factResource, factId, factRelation, subject⟩ := fact
      cases subject with
      | actor did => simp only [beq_iff_eq] at hsubject; exact Or.inl (by rw [hsubject])
      | wildcard => exact Or.inr rfl
      | object => simp at hsubject
      | entitySet target targetId targetRelation =>
        exact absurd rfl (a_node_administrator_is_not_a_userset hresource hrelation
          (hadmitted _ hmember hresource) target targetId targetRelation)
    · simp at h

/-- Whoever holds a Node's `manage_agents` is its owner or named by one of its
`administrator` relationships, when the Node's relationships passed their type
restriction and its `agent_manager` names its own administrators. -/
theorem catalog_holder_owns_or_administers (fuel : Nat) (state : State) (actor node : String)
    (hadmitted : ∀ fact ∈ state.relations, fact.resource = "nodes" → subjectAdmitted fact = true)
    (hcatalog : catalogNamesItsAdministrators state node)
    (h : allowed fuel state actor "nodes" node "manage_agents" = true) :
    ∃ object, state.objects.find? (fun object => object.resource == "nodes" && object.id == node) =
        some object ∧ (object.owner = actor ∨
      ∃ fact ∈ state.relations, fact.resource = "nodes" ∧ fact.id = node ∧
        fact.relation = "administrator" ∧ (fact.subject = .actor actor ∨ fact.subject = .wildcard)) := by
  have hdefinition : ((policy.find? (·.name == "nodes")).bind
      (fun r => r.permissions.find? (·.name == "manage_agents"))).map
        (fun definition => (definition.relations, definition.parents)) =
          some (["administrator", "agent_manager"], []) := by
    native_decide
  cases fuel with
  | zero => simp [allowed, allowedIn] at h
  | succ fuel =>
    simp only [allowed, allowedIn] at h
    split at h
    · rename_i object definition hobject hpermission
      rw [hpermission] at hdefinition
      simp only [Option.map_some', Option.some.injEq, Prod.mk.injEq] at hdefinition
      obtain ⟨hrelations, hparents⟩ := hdefinition
      rw [hrelations, hparents] at h
      simp only [List.any_cons, List.any_nil, Bool.or_false, Bool.or_eq_true, beq_iff_eq,
        List.any_eq_true, Bool.and_eq_true] at h
      refine ⟨object, hobject, ?_⟩
      rcases h with howner | ⟨fact, hmember, ⟨⟨hresource, hid⟩, hrelation⟩, hsubject⟩ |
          ⟨fact, hmember, ⟨⟨hresource, hid⟩, hrelation⟩, hsubject⟩
      · exact Or.inl howner
      · refine Or.inr ⟨fact, hmember, hresource, hid, hrelation, ?_⟩
        obtain ⟨factResource, factId, factRelation, subject⟩ := fact
        cases subject with
        | actor did => simp only [beq_iff_eq] at hsubject; exact Or.inl (by rw [hsubject])
        | wildcard => exact Or.inr rfl
        | object => simp at hsubject
        | entitySet target targetId targetRelation =>
          exact absurd rfl (a_node_administrator_is_not_a_userset hresource hrelation
            (hadmitted _ hmember hresource) target targetId targetRelation)
      · have hnamed := hcatalog fact hmember hresource hid hrelation
        obtain ⟨factResource, factId, factRelation, subject⟩ := fact
        simp only at hnamed
        subst hnamed
        exact Or.inr (node_administrator_is_named fuel state actor node hadmitted hsubject)
    · rename_i object hobject hnone
      rw [hnone] at hdefinition
      simp at hdefinition
    · simp at h

/-- Whoever may clone an Agent of `node`, holding the Node's `manage_agents`,
may grant the clone `memory_reader` on the source Agent: the Node's owner and
its administrators are the source's `administrator` through the usersets its
creation published (`commitAgentCreation`; gents-documents
`publish_node_managers_in_txn`), and `administrator` manages `memory_reader`.
So the share a clone stages as its creator is refused only when a premise
fails (`a_cloner_may_share_only_under_its_premises`): the source no longer
holds those usersets (an `administrator` of the Agent may revoke them), or the
Node's `agent_manager` names another Node's administrators
(`catalogNamesItsAdministrators`). The Node's relationships passed their type
restriction, as every added relationship does (`grantAdmitted`). -/
theorem a_cloner_may_share_the_source_memory (fuel : Nat) (state : State) (cloner clone : DID)
    (node source : String)
    (hsource : state.objects.any (fun object => object.resource == "agents" && object.id == source))
    (hpublished : ⟨"agents", source, "administrator", .entitySet "nodes" node "owner"⟩ ∈
        state.relations ∧
      ⟨"agents", source, "administrator", .entitySet "nodes" node "administrator"⟩ ∈ state.relations)
    (hadmitted : ∀ fact ∈ state.relations, fact.resource = "nodes" → subjectAdmitted fact = true)
    (hcatalog : catalogNamesItsAdministrators state node)
    (h : allowed fuel state cloner "nodes" node "manage_agents" = true) :
    grantAdmitted state cloner (memoryReader source clone) = true := by
  have hcreate : (policy.find? (·.name == "agents")).bind (·.create) = none := by native_decide
  have htype : typeAdmitted policy "agents" "memory_reader" "actor" = true := by native_decide
  have hmanager : (policy.find? (·.name == "agents")).map (fun definition =>
      definition.relations.any fun manager =>
        manager.name == "administrator" && manager.manages.contains "memory_reader") =
      some true := by native_decide
  have hagents : (policy.find? (·.name == "agents")).bind
      (fun r => r.permissions.find? (·.name == "administrator")) = none :=
    Option.isNone_iff_eq_none.mp (by native_decide)
  have hnodes : (policy.find? (·.name == "nodes")).bind
      (fun r => r.permissions.find? (·.name == "administrator")) = none :=
    Option.isNone_iff_eq_none.mp (by native_decide)
  have hnodesOwner : (policy.find? (·.name == "nodes")).bind
      (fun r => r.permissions.find? (·.name == "owner")) = none :=
    Option.isNone_iff_eq_none.mp (by native_decide)
  have hagentsRelation : ((policy.find? (·.name == "agents")).map (fun definition =>
      definition.relations.any (·.name == "administrator"))).getD false = true := by native_decide
  have hnodesRelation : ((policy.find? (·.name == "nodes")).map (fun definition =>
      definition.relations.any (·.name == "administrator"))).getD false = true := by native_decide
  obtain ⟨sourceObject, hsourceObject⟩ :
      ∃ object, state.objects.find? (fun object =>
        object.resource == "agents" && object.id == source) = some object := by
    cases hfind : state.objects.find? (fun object =>
        object.resource == "agents" && object.id == source) with
    | none =>
      rw [List.find?_eq_none] at hfind
      obtain ⟨object, hmember, hmatch⟩ := List.any_eq_true.mp hsource
      exact absurd hmatch (hfind object hmember)
    | some object => exact ⟨object, rfl⟩
  have hadministrator : allowed 8 state cloner "agents" source "administrator" = true := by
    show allowedIn policy (7 + 1) state cloner "agents" source "administrator" = true
    obtain ⟨nodeObject, hnodeObject, howner | ⟨fact, hmember, hresource, hid, hrelation, hsubject⟩⟩ :=
      catalog_holder_owns_or_administers fuel state cloner node hadmitted hcatalog h
    · exact allowedIn_named_relation hsourceObject hagents (by decide) hagentsRelation hpublished.1
        rfl rfl rfl (Or.inr (Or.inr ⟨"nodes", node, "owner", rfl, by
          show allowedIn policy (6 + 1) state cloner "nodes" node "owner" = true
          rw [allowedIn_owner hnodeObject hnodesOwner]
          simp [howner]⟩))
    · exact allowedIn_named_relation hsourceObject hagents (by decide) hagentsRelation hpublished.2
        rfl rfl rfl (Or.inr (Or.inr ⟨"nodes", node, "administrator", rfl,
          allowedIn_named_relation (fuel := 6) hnodeObject hnodes (by decide) hnodesRelation hmember
            hresource hid hrelation (hsubject.elim Or.inl fun h => Or.inr (Or.inl h))⟩))
  simp only [grantAdmitted, Bool.and_eq_true]
  refine ⟨⟨?_, ?_⟩, ?_⟩
  · simp [parentLinkAllowed, memoryReader, hcreate]
  · simp only [mayManage, memoryReader]
    cases hfind : policy.find? (·.name == "agents") with
    | none => rw [hfind] at hmanager; cases hmanager
    | some definition =>
      rw [hfind] at hmanager
      simp only [Option.map_some', Option.some.injEq, List.any_eq_true, Bool.and_eq_true,
        beq_iff_eq] at hmanager
      obtain ⟨manager, hmember, hname, hmanages⟩ := hmanager
      rw [hsourceObject]
      simp only [Bool.and_eq_true, Bool.or_eq_true, List.any_eq_true]
      refine ⟨by decide, Or.inr ⟨manager, hmember, hmanages, ?_⟩⟩
      rw [hname]
      exact hadministrator
  · simp [subjectAdmitted, subjectAdmittedIn, memoryReader, subjectType, htype]

/-- Each premise is needed: an administrator of another Node that the Node's
`agent_manager` names holds the catalog without administering the source, and
so does a Node administrator once the source's userset of the Node's
administrators was revoked. -/
theorem a_cloner_may_share_only_under_its_premises :
    let foreign : State := { fixture with
      objects := ⟨"nodes", "other-node", "other-user"⟩ :: fixture.objects
      relations := ⟨"nodes", "node", "agent_manager", .entitySet "nodes" "other-node" "administrator"⟩ ::
        ⟨"nodes", "other-node", "administrator", .actor "outsider"⟩ :: fixture.relations }
    let revoked := apply fixture
      (.revoke ⟨"agents", "worker-agent", "administrator", .entitySet "nodes" "node" "administrator"⟩)
    (allowed 8 foreign "outsider" "nodes" "node" "manage_agents",
      grantAdmitted foreign "outsider" (memoryReader "worker-agent" "clone"),
      allowed 8 revoked "admin" "nodes" "node" "manage_agents",
      grantAdmitted revoked "admin" (memoryReader "worker-agent" "clone")) =
      (true, false, true, false) := by
  native_decide

end Identity.AgentMemoryAccess
