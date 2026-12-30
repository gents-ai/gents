import Proofs.Store.DocumentAcpChoice
import Proofs.Store.Identity.Household

/-! What wakes a runtime's change watchers (gents#3831). A watcher waits on
its change subscription and then reads its scope as the actor it serves. On a
home on the node's own store a row's access changes apply with the row, so the
row's change event is enough. On an embedded Vera node a write commits before
the provider holds the access it owes: the row's event arrives while the
watcher's read cannot see the row yet, and nothing about the row changes when
its access settles. The interleaving is `tla/AccessWake.tla`. -/

namespace AccessWake

open DocumentAcpChoice (Provider)

/-- What a watcher's subscription delivers. -/
inductive Event where
  /-- Rows in the watched collections changed. -/
  | rowsChanged
  /-- The provider's access state changed. -/
  | accessChanged
  deriving DecidableEq, Repr

/-- What the watcher reads again when an event arrives. -/
inductive Delivery where
  /-- The changed documents the event names. -/
  | changedDocuments
  /-- Everything in its scope. -/
  | wholeScope
  deriving DecidableEq, Repr

/-- Whether a watcher also waits for access changes. External premise: an
embedded Vera node publishes `AcpCacheInvalidated` each time the provider's
verified module state root changes, after its access cache has dropped the
answers of the old root, so a read made after the event is decided on the new
state; a block that changes no access publishes nothing. On the node's own
store (`nodeStore`), `gents-store` publishes an access-change wake and bumps
its monotonic `auth_rev` after each Local ACP relationship mutation commits, so
a document suppressed as unreadable to an actor wakes the watcher immediately
once a subsequent grant makes it visible without waiting for a fallback rescan
or another tenant's activity. Decision: watchers listen for access changes on
both providers. -/
def listens : Provider → Bool
  | .nodeStore => true
  | .embeddedVera => true

/-- An access change does not name the rows it makes visible or hides. -/
def delivery : Event → Delivery
  | .rowsChanged => .changedDocuments
  | .accessChanged => .wholeScope

/-- Who an access change on the node's own store wakes. -/
inductive Reach where
  /-- Every watcher that listens for access changes. -/
  | everyWatcher
  /-- The watchers of the changed document's own collection. -/
  | collectionWatchers
  deriving DecidableEq, Repr

/-- Whether another document's access can follow from a document of
`resource`: some relation in the policy takes that resource as its subject. -/
def inherited (resource : String) : Bool :=
  Identity.Household.policy.any fun definition =>
    definition.relations.any fun relation =>
      relation.types.any fun subject => (subject.splitOn "->").head? == some resource

/-- Decision: a relationship on a document nothing inherits from changes who
reads that document alone, so only watchers of its collection read again. They
must still be woken: one that read before the link committed holds the document
unreadable until `auth_rev` moves (`tla/ChildLinkWake.tla`). -/
def reach (inherited : Bool) : Reach :=
  if inherited then .everyWatcher else .collectionWatchers

theorem nothing_inherits_from_a_session_child : inherited "children" = false := by native_decide

theorem sessions_agents_and_nodes_are_inherited :
    ["sessions", "agents", "nodes", "tenants"].all inherited = true := by native_decide

theorem a_home_on_the_node_store_is_woken_when_access_changes : listens .nodeStore = true := rfl

theorem a_vera_home_is_woken_when_access_settles : listens .embeddedVera = true := rfl

theorem an_access_change_reads_the_whole_scope : delivery .accessChanged = .wholeScope := rfl

end AccessWake
