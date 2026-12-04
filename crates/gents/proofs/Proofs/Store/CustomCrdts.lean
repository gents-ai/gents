import Lean

/-! Custom field CRDT types a binary embedding Gents registers on its nodes
(gents#4535).

A type belongs to the binary, not to Gents: a project outside Gents implements
`crdt::FieldCrdt` in its own crate and hands a constructor to
`gents_cli::run_cli_with`. Gents therefore names no type's crate and keeps no
process-global registry: the list is an argument, so two nodes in one process
hold exactly the types their own builder was given.

External premise (pinned defradb.rs, `NodeBuilder::with_crdt`): a node without
a type keeps and replicates a definition naming it, leaves the field out of its
queries and parks the field's replicated blocks; a later build with the type
merges them. Once a write on a store has stored a value of the type, the store
records it and refuses to open without the type, naming it
(`db::Error::UnregisteredStoredCrdt`; defradb.rs#3680, #3681). The refusal is
deliberate: without the type the node could not fold two stored operands, and a
whole-value rewrite would drop the field's part while its heads stayed
published. -/

namespace CustomCrdts

/-- A node a command opens over one home's store: the copy a preflight checks,
the preflight node itself, the temporary node that initializes a fresh store,
and the node that serves the home. -/
inductive Role where
  | copyCheck
  | preflightCheck
  | initialization
  | servedNode
  deriving DecidableEq, Repr, Lean.ToJson

/-- The custom type names one invocation carries, in the caller's order. -/
structure Registration where
  names : List String
  deriving DecidableEq, Repr, Lean.ToJson

/-- What a node in `role` registers: the caller's names, unchanged. The role
does not narrow them, which is what lets one of its nodes open the store
another one just checked. -/
def registers (r : Registration) (_role : Role) : List String := r.names

/-- Every name carried, and no other. -/
theorem registers_exactly_the_carried_names (r : Registration) (role : Role) :
    registers r role = r.names := rfl

/-- The first name of the list a node cannot register: one the list repeats.
Decided from the names alone, before the first builder call, so a refusal
leaves every node unbuilt. A name's own validity, including that a built-in
type does not already answer to it, is defradb.rs's `CrdtName`: a registration
is built from a `CType`, which cannot hold such a name. -/
def firstRepeat : List String → List String → Option String
  | _, [] => none
  | seen, name :: rest =>
    if seen.contains name then some name else firstRepeat (seen ++ [name]) rest

/-- The refusal names the first entry that equals an earlier one, scanning in
the caller's order: for `[a, b, b, a]` that is `b`, whose second copy comes
before `a`'s. -/
def refusal (r : Registration) : Option String :=
  firstRepeat [] r.names

/-- The case the review named: two different repeated names, the later name's
repeat coming first. -/
example : refusal ⟨["a", "b", "b", "a"]⟩ = some "b" := by decide

/-- What one invocation ends up with. A refused list registers nothing: the
node builders take the types one by one, so a duplicate must be decided before
the first one is handed over, not left to fail a build partway. -/
structure Outcome where
  registered : List String
  refusal : Option String
  deriving DecidableEq, Repr, Lean.ToJson

def accept (r : Registration) : Outcome :=
  match refusal r with
  | some name => { registered := [], refusal := some name }
  | none => { registered := registers r .servedNode, refusal := none }

/-- Any refused list registers nothing: the refusal is decided from the names,
before the first builder call, so no node of the invocation carries a partial
list. -/
theorem a_refused_list_registers_nothing (r : Registration) (h : refusal r ≠ none) :
    (accept r).registered = [] := by
  unfold accept
  split <;> simp_all

/-- A list of distinct names registers each of them, in the caller's order. -/
theorem a_distinct_list_registers_in_order (r : Registration) (h : refusal r = none) :
    (accept r).registered = r.names := by
  simp [accept, h, registers]

/-- What a build does with a store, from the one thing it can observe while
opening it: the name defradb.rs reports when the store holds a type this build
lacks. -/
inductive Disposition where
  | open
  | refuse
  deriving DecidableEq, Repr, Lean.ToJson

/-- The store's own report: `none` is a store this build can read; `some crdt`
is the type the store needs. -/
structure Observation where
  missing : Option String
  deriving DecidableEq, Repr, Lean.ToJson

/-- Opening a store whose values need a type this build lacks is refused: the
build cannot fold or keep those values, and opening anyway would rewrite the
field without its part. -/
def disposition (o : Observation) : Disposition :=
  match o.missing with
  | none => .open
  | some _ => .refuse

/-- The type the refusal names, so whoever started this build learns which
program can open the home. -/
def named (o : Observation) : Option String := o.missing

/-- Starting fresh is never offered for this refusal. The store is whole and
the binary that registers the type reads it; deleting it would destroy that
program's data, and this build is the one that lacks something, not the store.
This is unlike a store an older Gents made, whose data is this build's own
lineage and which the repair may offer to set aside. -/
def offersFreshStart (_ : Observation) : Bool := false

theorem a_store_needing_an_unregistered_type_is_refused (crdt : String) :
    disposition ⟨some crdt⟩ = .refuse := rfl

theorem a_store_this_build_can_read_opens : disposition ⟨none⟩ = .open := rfl

theorem the_refusal_names_the_type (crdt : String) : named ⟨some crdt⟩ = some crdt := rfl

theorem this_refusal_never_offers_a_fresh_start (o : Observation) :
    offersFreshStart o = false := rfl

/-- A build refuses exactly the stores that need a type it lacks. -/
theorem only_a_missing_type_is_refused (o : Observation) :
    disposition o = .refuse ↔ o.missing.isSome := by
  obtain ⟨missing⟩ := o
  cases missing <;> simp [disposition]

end CustomCrdts
