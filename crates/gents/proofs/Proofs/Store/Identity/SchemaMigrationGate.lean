import Proofs.Store.Identity.GrantSets
import Proofs.Store.Identity.Household

/-!
# Node permissions of a schema change that carries a lens

A lens reaches the database three ways: attached to a collection patch,
attached between two existing versions, or registered for a view that names
it. Each is a node permission question, and DefraDB does not ask the same one
on every path.

External premise (the pinned defradb.rs: `definition/patch/mod.rs`
`patch_collection`, `txn/registry/patches.rs`, `txn/registry/lenses.rs`
`add_lens_in_txn_as`, `view/client/mod.rs` `add_view`): a collection patch
checks `patch-collection` and nothing more, whether or not it carries a
migration, and registers that migration's modules itself; `set_migration`
checks `set-migration`; registering a lens in a transaction checks `add-lens`;
adding a view checks `add-view`.
-/

namespace Identity.SchemaMigrationGate

inductive Call where
  | patch
  | patchWithMigration
  | setMigration
  | view
  | viewWithLens
  deriving DecidableEq, Repr

inductive Permission where
  | getCollection
  | patchCollection
  | setMigration
  | addLens
  | addView
  deriving DecidableEq, Repr

def Permission.wire : Permission → String
  | .getCollection => "get-collection"
  | .patchCollection => "patch-collection"
  | .setMigration => "set-migration"
  | .addLens => "add-lens"
  | .addView => "add-view"

def calls : List Call := [.patch, .patchWithMigration, .setMigration, .view, .viewWithLens]

/-- What DefraDB checks for the call. -/
def defraChecks : Call → List Permission
  | .patch => [.patchCollection]
  | .patchWithMigration => [.patchCollection]
  | .setMigration => [.setMigration]
  | .view => [.addView]
  | .viewWithLens => [.addLens, .addView]

/-- What Gents requires of the caller before it makes the call. Decision: a
migration attached to a patch needs `set-migration` as one attached by
`set_migration` does, so the migration permission gates every migration and
withholding it withholds both paths. It needs no `add-lens`: the patch
registers the modules of its own migration and leaves no standalone lens.
Only a view that names a lens needs `add-lens`, because that lens is
registered in the view's transaction. Calls that read live collection
definitions in the transaction to enforce `SchemaView` (`patch`, including
embedded `ConfigAccess::patch_collection_schema`, `patchWithMigration`, `view`,
`viewWithLens`) also require `get-collection` (`get_collections`). -/
def required : Call → List Permission
  | .patch => [.getCollection, .patchCollection]
  | .patchWithMigration => [.getCollection, .patchCollection, .setMigration]
  | .view => [.getCollection, .addView]
  | .viewWithLens => [.getCollection, .addLens, .addView]
  | call => defraChecks call

def admitted (call : Call) (getCollection patchCollection setMigration addLens addView : Bool) :
    Bool :=
  (required call).all fun permission =>
    match permission with
    | .getCollection => getCollection
    | .patchCollection => patchCollection
    | .setMigration => setMigration
    | .addLens => addLens
    | .addView => addView

theorem gents_requires_what_defra_checks (call : Call) :
    (defraChecks call).all (required call).contains = true := by
  cases call <;> decide

/-- The gap the gate closes: DefraDB alone admits a migration on a patch from
a caller that may not set a migration. -/
theorem defra_alone_asks_no_migration_permission_of_a_patch :
    (defraChecks .patchWithMigration).contains .setMigration = false ∧
      (required .patchWithMigration).contains .setMigration = true := by decide

/-- The calls that attach a migration to a collection. -/
def attachesMigration : Call → Bool
  | .patchWithMigration => true
  | .setMigration => true
  | .patch => false
  | .view => false
  | .viewWithLens => false

/-- No route attaches a migration for a caller without `set-migration`,
whatever else the caller holds, and no other call asks for it. -/
theorem no_route_attaches_a_migration_without_set_migration (call : Call)
    (getCollection patchCollection addLens addView : Bool) :
    (attachesMigration call = true →
      admitted call getCollection patchCollection false addLens addView = false) ∧
    ((required call).contains .setMigration = attachesMigration call) := by
  cases call <;> cases getCollection <;> cases patchCollection <;> cases addLens <;>
    cases addView <;> decide

/-- Whether the call is published. `observedVersion` is the version of the
Node's permission state the gate read; `currentVersion` is the one the
publishing transaction commits against.

Decision: the gate is decided on the publishing transaction's validated
state. A grant read before the transaction and not validated by it is a
pre-check: a revocation that commits between the read and the patch is lost,
and the patch attaches the migration for a caller who no longer may
(`a_gate_read_before_the_transaction_loses_a_revocation`).

External premise: at the pin `actor_holds_node_permission` refuses HTTP
access and asks the node access manager without the transaction on embedded
access, so it is a pre-check. The gate holds as stated only once the node
permission is read on the publishing transaction, or DefraDB's patch
operation asks `set-migration` itself of a patch that carries a migration.
Either lands with the lens slice, before `patchWithMigration` is reachable
from a source workspace. -/
def publishes (call : Call) (getCollection patchCollection setMigration addLens addView : Bool)
    (observedVersion currentVersion : Nat) : Bool :=
  Identity.Household.commitAuthorized
    (admitted call getCollection patchCollection setMigration addLens addView)
    observedVersion currentVersion

theorem only_an_admitted_call_is_published (call : Call)
    (getCollection patchCollection setMigration addLens addView : Bool)
    (observedVersion currentVersion : Nat)
    (published : publishes call getCollection patchCollection setMigration addLens addView
      observedVersion currentVersion = true) :
    admitted call getCollection patchCollection setMigration addLens addView = true ∧
      observedVersion = currentVersion := by
  simpa [publishes, Identity.Household.commitAuthorized] using published

/-- A grant revoked after the gate read it and before the commit publishes
nothing, whatever the gate read. -/
theorem a_revocation_before_the_commit_withholds_the_publication (call : Call)
    (getCollection patchCollection setMigration addLens addView : Bool) (version : Nat) :
    publishes call getCollection patchCollection setMigration addLens addView version
      (version + 1) = false := by
  simp [publishes, Identity.Household.commitAuthorized]

/-- The pre-check as a counterexample: it admits on what it read, the grant
is withdrawn, the gate asked again would refuse, and only the comparison on
the transaction withholds the migration. -/
theorem a_gate_read_before_the_transaction_loses_a_revocation :
    admitted .patchWithMigration true true true false false = true ∧
    admitted .patchWithMigration true true false false false = false ∧
    publishes .patchWithMigration true true true false false 7 8 = false := by decide

/-- Whoever may attach a migration by a patch may attach it directly. -/
theorem the_patch_path_grants_nothing_set_migration_withholds
    (getCollection patchCollection setMigration addLens addView : Bool)
    (byPatch : admitted .patchWithMigration getCollection patchCollection setMigration addLens
      addView = true) :
    admitted .setMigration getCollection patchCollection setMigration addLens addView = true := by
  cases getCollection <;> cases patchCollection <;> cases setMigration <;>
    simp_all [admitted, required, defraChecks]

theorem only_a_lens_backed_view_needs_add_lens (call : Call) :
    (required call).contains .addLens = true ↔ call = .viewWithLens := by
  cases call <;> decide

/-- Every permission these calls require is in the schema grant
(`GrantSets.schemaPermissions`), and every permission beyond `get-collection`
is in `GrantSets.schemaChangePermissions`. -/
theorem the_schema_grant_covers_every_requirement :
    (calls.flatMap required).all (fun permission =>
      Identity.GrantSets.schemaPermissions.contains permission.wire) = true ∧
    (calls.flatMap required).all (fun permission =>
      decide (permission = .getCollection) ||
        Identity.GrantSets.schemaChangePermissions.contains permission.wire) = true := by
  native_decide

/-- Decision: a staged schema transaction (`transact_schema`) commits only when
its callback succeeds (`callbackOk = true`), no staged mutation remains
unverified (`unverified = false`, leaked RAII guard), and no earlier
permission refusal, view refusal, or dropped/cancelled mutation poisoned the
transaction (`poisoned = false`). -/
def txnCommits (unverified poisoned callbackOk : Bool) : Bool :=
  callbackOk && !unverified && !poisoned

theorem an_unverified_or_poisoned_txn_never_commits
    (unverified poisoned callbackOk : Bool)
    (commits : txnCommits unverified poisoned callbackOk = true) :
    unverified = false ∧ poisoned = false ∧ callbackOk = true := by
  cases unverified <;> cases poisoned <;> cases callbackOk <;>
    simp_all [txnCommits]

end Identity.SchemaMigrationGate
