namespace SchemaInstall

/-- A declared collection against the node's live collection of that name.
`extra`: every declared field is live with the declared definition and the
live collection has more. `pending`: no declared field conflicts and at least
one is not live yet. `conflicting`: a declared field is live with a different
definition. -/
inductive Live where
  | missing | exact | extra | pending | conflicting
  deriving DecidableEq, Repr

inductive Decision where
  | publish | satisfied | awaitsFields | fieldsPending | mismatch
  deriving DecidableEq, Repr

/-- The one schema install of a client verb (the CLI's `schema apply` and the
model's `collection create`). It is additive: it publishes a collection that
does not exist, accepts one that already holds the declared fields, and never
changes or removes a live field. A declared field that is not live is supplied
by the patches of the same request (`patches`); without them the install is
refused and names the collection update. Removing or emptying a collection
and activating a version are separate verbs with their own preview and digest.

Pack installation and authored-document creation verify a signed artifact
against the node rather than serve a client verb, and keep their exact
comparison. -/
def decide (live : Live) (patches : Bool) : Decision :=
  match live with
  | .missing => .publish
  | .exact | .extra => .satisfied
  | .pending => if patches then .awaitsFields else .fieldsPending
  | .conflicting => .mismatch

def refused (decision : Decision) : Bool :=
  decision == .fieldsPending || decision == .mismatch

/-- One request either publishes its collections or checks them against live
ones; a request that would do both is refused before anything is published. -/
def requestAdmitted (anyMissing anyLive : Bool) : Bool := !(anyMissing && anyLive)

theorem publishes_only_missing (live : Live) (patches : Bool)
    (publish : decide live patches = .publish) : live = .missing := by
  cases live <;> cases patches <;> simp_all [decide]

theorem conflict_is_always_refused (patches : Bool) :
    refused (decide .conflicting patches) = true := by
  cases patches <;> rfl

theorem live_superset_is_accepted (patches : Bool) :
    decide .extra patches = .satisfied := by
  cases patches <;> rfl

theorem pending_without_patches_is_refused : refused (decide .pending false) = true := rfl

/-- Which collection-level constraint differs between a requested schema and
the live collection. None of these can be mutated by `collection update`
(which applies field-level JSON patches only). -/
inductive ConstraintMismatch where
  | policy
  | indexes
  | branchable
  | embeddedOnly
  deriving DecidableEq, Repr

/-- Classifies collection-level constraint differences in deterministic order
(`policy`, then `indexes`, then `branchable`, then `embeddedOnly`). Returns
`none` when all collection-level constraints match. -/
def classifyConstraintMismatch
    (policyMatches indexesMatch branchableMatches embeddedOnlyMatches : Bool) :
    Option ConstraintMismatch :=
  if !policyMatches then some .policy
  else if !indexesMatch then some .indexes
  else if !branchableMatches then some .branchable
  else if !embeddedOnlyMatches then some .embeddedOnly
  else none

/-- Whether `collection update` (JSON patch evolution) can resolve a
`ConstraintMismatch`. DefraDB collection patches cannot mutate `@policy`,
indexes, `@branchable`, or embedded-only attributes. -/
def constraintMismatchPatchable (_ : ConstraintMismatch) : Bool := false

/-- What caused a `SchemaInstall.Decision.mismatch`. -/
inductive MismatchKind where
  | field
  | policy
  | indexes
  | branchable
  | embeddedOnly
  deriving DecidableEq, Repr

/-- Guidance category for a refused client `collection create`. -/
inductive InstallRefusalGuidance where
  | useCollectionUpdate
  | recreateOrRenamePolicy
  | recreateOrRenameIndexes
  | recreateOrRenameBranchable
  | recreateOrRenameEmbeddedOnly
  | inspectFieldMismatch
  deriving DecidableEq, Repr

/-- Decides caller guidance for a `SchemaInstall.Decision.mismatch`:
collection-level constraint mismatches never advise `collection update`,
because patches cannot mutate `@policy`, indexes, `@branchable`, or
embedded-only flags. -/
def mismatchGuidance (kind : MismatchKind) : InstallRefusalGuidance :=
  match kind with
  | .policy => .recreateOrRenamePolicy
  | .indexes => .recreateOrRenameIndexes
  | .branchable => .recreateOrRenameBranchable
  | .embeddedOnly => .recreateOrRenameEmbeddedOnly
  | .field => .inspectFieldMismatch

theorem constraint_mismatch_none_iff (p i b e : Bool) :
    classifyConstraintMismatch p i b e = none ↔
      p = true ∧ i = true ∧ b = true ∧ e = true := by
  cases p <;> cases i <;> cases b <;> cases e <;> simp [classifyConstraintMismatch]

theorem policy_mismatch_takes_precedence (i b e : Bool) :
    classifyConstraintMismatch false i b e = some .policy := rfl

theorem no_constraint_mismatch_is_patchable (c : ConstraintMismatch) :
    constraintMismatchPatchable c = false := rfl

theorem no_mismatch_advises_collection_update (k : MismatchKind) :
    mismatchGuidance k ≠ .useCollectionUpdate := by
  cases k <;> simp [mismatchGuidance]

end SchemaInstall
