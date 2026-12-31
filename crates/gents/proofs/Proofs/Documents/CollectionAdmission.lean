import Proofs.Shared.Basic

/-! Which collections a node replicates to an enrolled peer. P2P carries the
enrollment protocol and the application collections an administrator opts
into; all other runtime data is read and written through its authenticated
database endpoint. Transport enrollment never grants document access. -/

namespace CollectionAdmission

def credentialCollections : List String := ["InferenceBackend", "OAuthCredential"]

/-- What admitting one application collection to native replication reads. -/
structure AppCollectionFacts where
  managed : Bool
  isView : Bool := false
  deriving DecidableEq, Repr

inductive AppCollectionRefusal where
  | managed
  | view
  deriving DecidableEq, Repr

/-- Decision: a node replicates application data over P2P only through the
database's own replication verbs, called by an actor that administers the Node
toward a peer holding an active enrollment (`P2pReplication.decide`).
Enrollment never starts it, the admission loop installs no replicator
(`PeerAdmission.decide`), and Gents keeps no desired-state document for it.

Managed collections (protocol, runtime and credential documents) are refused
always, whatever grants or document ACP say; they keep their own exact routes or
stay local.

A view is refused: it is derived from other collections and a materialized view
cannot carry a document policy of its own, so replicating it could carry data
its sources' policies protect.

A collection with a document policy is admitted. External premise (pinned
DefraDB, shared Vera ACP): both peers evaluate one shared policy, so a
relationship granted on a document holds on every node that replicates it; a
`reader` reads the replica and a `writer` may also write it back. Access is
decided by that policy alone, and admission here adds no second rule.

Accepted limits: replicated data cannot be recalled, so removing a replicator
stops new pushes and leaves delivered documents on the peer; a collection
without a document policy is readable by every actor on the receiving node. -/
def decideAppCollection (facts : AppCollectionFacts) : Option AppCollectionRefusal :=
  if facts.managed then some .managed
  else if facts.isView then some .view
  else none

theorem managed_collection_is_refused (facts : AppCollectionFacts) (managed : facts.managed = true) :
    decideAppCollection facts = some .managed := by
  simp [decideAppCollection, managed]

theorem view_is_refused (facts : AppCollectionFacts) (unmanaged : facts.managed = false)
    (view : facts.isView = true) :
    decideAppCollection facts = some .view := by
  simp [decideAppCollection, unmanaged, view]

/-- A document policy never decides admission: the shared policy governs the
replica on both peers. -/
theorem admitted_iff_unmanaged_table (facts : AppCollectionFacts) :
    decideAppCollection facts = none ↔ facts.managed = false ∧ facts.isView = false := by
  cases facts with
  | mk managed isView => cases managed <;> cases isView <;> decide

end CollectionAdmission
