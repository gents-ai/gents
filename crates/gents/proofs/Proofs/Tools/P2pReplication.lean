/-! The database's native replication verbs as the P2P tool offers them: which
facts each verb needs before the tool calls the database. The tool keeps no
desired state; a verb that is admitted is one call on the database's own P2P
operations. -/

namespace P2pReplication

inductive Verb where
  /-- Fetch collection versions from connected peers by version ID. -/
  | schemaSync
  /-- Add collections to the replicator toward one peer. -/
  | collectionsAdd
  /-- Remove collections from the replicator toward one peer. -/
  | collectionsRemove
  /-- Catch a branchable collection up from connected peers. -/
  | collectionsPull
  /-- List live replicators and their acknowledgements. -/
  | collectionsList
  deriving DecidableEq, Repr

structure Facts where
  /-- The tool grant enables P2P mutations. -/
  mutate : Bool
  /-- The calling actor holds `nodes#administrator` standing. -/
  administrator : Bool
  /-- The named peer holds a fresh approved enrollment in this node's network. -/
  enrolled : Bool
  /-- The peer's current enrollment carries its route receipt. -/
  routeApplied : Bool
  deriving DecidableEq, Repr

inductive Refusal where
  | notAdministrator
  | mutationNotGranted
  | peerNotEnrolled
  | routeNotApplied
  deriving DecidableEq, Repr

def Verb.mutates : Verb → Bool
  | .collectionsList => false
  | _ => true

/-- Only starting replication toward a peer reads that peer's enrollment. -/
def Verb.startsReplication : Verb → Bool
  | .collectionsAdd => true
  | _ => false

/-- Decision: replication is Node administration. Every verb needs
`nodes#administrator` standing; every verb but the listing also needs the P2P
mutation grant.

Decision: starting replication toward a peer needs that peer's active
enrollment and its route receipt, the record that the admission loop admitted
and reached the peer for that enrollment (`PeerAdmission.recordsReceipt`).
Enrollment is the receiver's consent and the only transport admission. The
loop tears down a peer it admitted, or still replicates toward, when the
enrollment ends
(`PeerAdmission.an_admission_does_not_outlive_its_enrollment`,
`PeerAdmission.a_closed_peer_keeps_no_replicator`), so a collection added only
after the receipt exists cannot outlive the enrollment.

Decision: the add reads both facts while it holds the peer's replicator, the
hold every writer of that replicator takes, the teardown included. A read taken
before the hold can admit an add that is written after the teardown
(`tla/NativeReplicationRevocation.tla`, `RecheckInLock`).

Decision: removing a collection never needs an enrollment. Stopping replication
is always allowed, and after an enrollment ends there is nothing left to
remove.

Which collections a verb may name is `CollectionAdmission.decideAppCollection`; who
may read a replicated document is the collection's own document policy. -/
def decide (verb : Verb) (facts : Facts) : Option Refusal :=
  if !facts.administrator then some .notAdministrator
  else if verb.mutates && !facts.mutate then some .mutationNotGranted
  else if verb.startsReplication && !facts.enrolled then some .peerNotEnrolled
  else if verb.startsReplication && !facts.routeApplied then some .routeNotApplied
  else none

theorem every_verb_needs_administration (verb : Verb) (facts : Facts)
    (h : facts.administrator = false) : decide verb facts = some .notAdministrator := by
  simp [decide, h]

theorem mutation_needs_the_grant (verb : Verb) (facts : Facts) (h_verb : verb.mutates = true)
    (h : decide verb facts = none) : facts.mutate = true := by
  cases facts with
  | mk mutate administrator enrolled routeApplied =>
    cases mutate <;> cases administrator <;> simp_all [decide]

/-- Replication starts only toward an enrolled peer whose route receipt is recorded. -/
theorem add_needs_an_applied_enrollment (facts : Facts)
    (h : decide .collectionsAdd facts = none) :
    facts.enrolled = true ∧ facts.routeApplied = true := by
  cases facts with
  | mk mutate administrator enrolled routeApplied =>
    cases mutate <;> cases administrator <;> cases enrolled <;> cases routeApplied <;>
      simp_all [decide, Verb.mutates, Verb.startsReplication]

/-- Only the add reads the peer's enrollment. -/
theorem enrollment_decides_only_the_add (verb : Verb) (facts : Facts)
    (h_verb : verb ≠ .collectionsAdd) (enrolled routeApplied : Bool) :
    decide verb { facts with enrolled, routeApplied } = decide verb facts := by
  cases verb <;> simp_all [decide, Verb.startsReplication]

/-- The listing is admitted on administration alone. -/
theorem listing_needs_only_administration (facts : Facts) (h : facts.administrator = true) :
    decide .collectionsList facts = none := by
  simp [decide, h, Verb.mutates, Verb.startsReplication]

end P2pReplication
