/-!
# Gating a row that may be filed under one of two parents

`configuration`, `agents` and `default_agent_selections` rows are filed under a
Node or under a Tenant, each through its own relation. `collection.create` is a
union, intersection or difference of arrows, and an arrow through a relation
the row does not carry does not hold, exactly like an arrow to an object on
which the creator holds nothing.

With the relations the policy has today that decides it: a creator without
standing on a Node holds nothing there, so no gate tells a row that names no
Node from one that also names a foreign Node
(`no_gate_refuses_an_extra_foreign_parent`). A gate becomes possible once every
Node and Tenant carries one relation everybody holds
(`guarded_admits_only_under_parents_the_creator_may_write`).

Decision: the three resources stay without a create gate until that relation,
a bound field for each parent, and a standing for the ordinary Agents that
write configuration exist. A union alone would not do: the row it admits
through its creator's own Tenant still takes the key it names under the
foreign Node.

External premise (defradb.rs `acp::create_decision`): `evaluate` is how
`collection.create` is decided.
-/

namespace Identity.ParentAlternatives

inductive Expression where
  | arrow (relation required : String)
  | union (left right : Expression)
  | intersection (left right : Expression)
  | difference (base subtract : Expression)
  deriving Repr

/-- `parent` is the object a new row names through each relation; `holds` is
what its creator holds on an object. -/
def evaluate (holds : String → String → Bool) (parent : String → Option String) :
    Expression → Bool
  | .arrow relation required => (parent relation).any (holds · required)
  | .union left right => evaluate holds parent left || evaluate holds parent right
  | .intersection left right => evaluate holds parent left && evaluate holds parent right
  | .difference base subtract => evaluate holds parent base && !evaluate holds parent subtract

/-- `parent` with `relation` also naming `object`. -/
def alsoNaming (parent : String → Option String) (relation object : String) :
    String → Option String :=
  fun name => if name = relation then some object else parent name

/-- Every gate that admits a row admits it too when it also names, through a
relation it left empty, an object its creator holds nothing on: not even a
relation granted to everybody. -/
theorem no_gate_refuses_an_extra_foreign_parent (gate : Expression)
    (holds : String → String → Bool) (parent : String → Option String)
    (relation object : String) (unused : parent relation = none)
    (foreign : ∀ required, holds object required = false) :
    evaluate holds (alsoNaming parent relation object) gate = evaluate holds parent gate := by
  induction gate with
  | arrow name required =>
    by_cases h : name = relation
    · subst h; simp [evaluate, alsoNaming, unused, foreign]
    · simp [evaluate, alsoNaming, h]
  | union _ _ left right => simp [evaluate, left, right]
  | intersection _ _ left right => simp [evaluate, left, right]
  | difference _ _ base subtract => simp [evaluate, base, subtract]

/-- Admits through either parent, and subtracts each named parent the creator
may not write. `anyone` is a relation every parent object grants to all actors:
it holds exactly when the row names the parent. -/
def guarded : Expression :=
  .difference
    (.difference (.union (.arrow "parent" "update") (.arrow "tenant_parent" "update"))
      (.difference (.arrow "parent" "anyone") (.arrow "parent" "update")))
    (.difference (.arrow "tenant_parent" "anyone") (.arrow "tenant_parent" "update"))

/-- A row is admitted when it names a parent and its creator may write every
parent it names. -/
theorem guarded_admits_only_under_parents_the_creator_may_write
    (holds : String → String → Bool) (parent : String → Option String)
    (everybody : ∀ object, holds object "anyone" = true) :
    evaluate holds parent guarded =
      (((parent "parent").isSome || (parent "tenant_parent").isSome) &&
        (parent "parent").all (holds · "update") &&
        (parent "tenant_parent").all (holds · "update")) := by
  cases hNode : parent "parent" <;> cases hTenant : parent "tenant_parent" <;>
    simp [guarded, evaluate, hNode, hTenant, everybody]
  all_goals
    rename_i node tenant
    cases holds node "update" <;> cases holds tenant "update" <;> rfl

end Identity.ParentAlternatives
