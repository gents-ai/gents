import Proofs.P2P.PairingReconcile.Transition
import Mathlib.Data.List.Dedup

/-! The owned pairing diff: which replicator installs, withdrawals and
teardowns one sweep issues for a peer, given the desired wiring, the live
routes the transport reports and the routes this node recorded as applied. -/

namespace PairingReconcile.OwnedDiff

/-- A route address as production keys it (`text`) and as the transport reads
it.

External premise: PINC tickets carry a peer key and zero or more direct UDP
addresses, optionally prefixed by `pinc://`. DefraDB's `parse_public_peer_addr`
owns that grammar. The cases exercise an identity-only observation and a
ticket with a direct address. -/
structure Address where
  text : String
  peer : Option String
  dial : Option String
  deriving DecidableEq, Repr

/-- Two addresses name the same route when they are the same text, or the same
peer and at most one of them carries a dial address that the other lacks.

Decision: the transport reports a restored peer by identity alone, so an
identity-only observation certifies a dialable route; two different dial
addresses of one peer do not certify each other. -/
def Address.equivalent (left right : Address) : Bool :=
  left.text == right.text ||
    (left.peer.isSome && left.peer == right.peer &&
      (left.dial == right.dial || left.dial.isNone || right.dial.isNone))

/-- One collection's equality scope: documents whose `field` equals `value`. -/
structure Scope where
  collection : String
  field : String
  value : String
  deriving DecidableEq, Repr

/-- The transport reports an equality scope either as a bare field and value
or as a one-condition predicate. -/
inductive LiveForm where
  | scalar
  | predicate
  deriving DecidableEq, Repr

structure LiveScope where
  scope : Scope
  form : LiveForm
  deriving DecidableEq, Repr

/-- What the transport reports for one installed replicator. `none` means the
transport did not report that aspect. `filterUnobserved` records that the
transport cannot report filters at all for this route. -/
structure LiveRoute where
  address : Address
  collections : Option (List String)
  filterUnobserved : Bool
  filter : Option (List LiveScope)
  observed : Option (List Address)
  deriving DecidableEq, Repr

structure Desired where
  routes : List Address
  collections : List String
  filter : List Scope
  deriving DecidableEq, Repr

structure Applied where
  routes : List Address
  filter : List Scope
  deriving DecidableEq, Repr

/-- `teardown` removes a route with every collection it carries. `withdraw`
removes only the collections this reconciler owns on it. -/
inductive OpKind where
  | install
  | withdraw
  | teardown
  deriving DecidableEq, Repr

structure Op where
  kind : OpKind
  address : String
  deriving DecidableEq, Repr

def sameMembers {α : Type} [BEq α] (left right : List α) : Bool :=
  left.all right.contains && right.all left.contains

def texts (routes : List Address) : List String :=
  routes.map (·.text)

/-- The collections of a live route this reconciler owns: the ones it desires
and every Gents-managed one. `managed` is the protocol's managed-collection
predicate.

Decision: an enrolled peer's route also carries whatever application
collections an administrator added through the database's native replication
verbs (`P2pReplication.decide`). They are not this reconciler's: it
neither reads them as drift nor removes them while the peer stays enrolled. -/
def owned (managed : String → Bool) (desired : Desired) (collection : String) : Bool :=
  managed collection || desired.collections.contains collection

/-- The live filter certifies the desired one when it carries exactly the
desired scopes, whichever form the transport used to report each. -/
def filterCertified (desired : List Scope) (live : List LiveScope) : Bool :=
  sameMembers desired (live.map (·.scope))

/-- An unreported filter cannot certify a scoped route, and does not disturb an
unscoped one. Only scopes on owned collections are compared. -/
def liveFilterChanged (managed : String → Bool) (desired : Desired) (live : LiveRoute) : Bool :=
  if live.filterUnobserved then !desired.filter.isEmpty
  else match live.filter with
    | none => !desired.filter.isEmpty
    | some reported =>
        !filterCertified desired.filter
          (reported.filter fun scope => owned managed desired scope.scope.collection)

def collectionsChanged (managed : String → Bool) (desired : Desired) (live : LiveRoute) : Bool :=
  match live.collections with
  | none => false
  | some carried => !sameMembers (carried.filter (owned managed desired)) desired.collections

/-- The route moved when the transport reports anything other than exactly one
address equivalent to the route's own. -/
def endpointChanged (live : LiveRoute) : Bool :=
  match live.observed with
  | none => false
  | some observed =>
      observed.dedup.length != 1 || observed.any (!·.equivalent live.address)

def drifted (managed : String → Bool) (desired : Desired) (applied : Applied)
    (live : LiveRoute) : Bool :=
  !sameMembers desired.filter applied.filter ||
    liveFilterChanged managed desired live || collectionsChanged managed desired live ||
    endpointChanged live

def ordered (addresses : List String) : List String :=
  (addresses.mergeSort fun left right => !decide (right < left)).dedup

/-- Applied routes that are no longer desired. -/
def extras (desired : Desired) (applied : Applied) : List String :=
  (ordered (texts applied.routes)).filter (!(texts desired.routes).contains ·)

/-- Owned, still desired, live routes whose live state no longer matches. -/
def repairs (managed : String → Bool) (desired : Desired) (live : List LiveRoute)
    (applied : Applied) : List String :=
  (ordered (texts (live.map (·.address)))).filter fun address =>
    (texts applied.routes).contains address && (texts desired.routes).contains address &&
      live.any fun route => route.address.text == address && drifted managed desired applied route

/-- Desired routes with no live replicator. -/
def missing (desired : Desired) (live : List LiveRoute) : List String :=
  (ordered (texts desired.routes)).filter (!(texts (live.map (·.address))).contains ·)

/-- An applied route whose peer a desired route still names: the peer moved,
it did not leave. -/
def peerStillDesired (desired : Desired) (applied : Applied) (address : String) : Bool :=
  applied.routes.any fun route =>
    route.text == address && route.peer.isSome &&
      desired.routes.any fun wanted => wanted.peer == route.peer

/-- How an applied route that is no longer desired is removed.

Decision: when the peer is still desired at another address it is still
enrolled, so only the owned collections leave the old route. Otherwise the
enrollment ended (revoked, expired or denied) and the whole route goes,
application collections included: nothing replicates to a peer that is not
enrolled. -/
def extraOp (desired : Desired) (applied : Applied) (address : String) : Op :=
  ⟨if peerStillDesired desired applied address then .withdraw else .teardown, address⟩

/-- One sweep's operations, in the order they are issued: owned extras are
removed, drifted owned routes have their owned collections withdrawn and
reinstalled, missing routes are installed. -/
def ownedDiff (managed : String → Bool) (desired : Desired) (live : List LiveRoute)
    (applied : Applied) : List Op :=
  (extras desired applied).map (extraOp desired applied) ++
    (repairs managed desired live applied).flatMap (fun address =>
      [⟨.withdraw, address⟩, ⟨.install, address⟩]) ++
    (missing desired live).map (⟨.install, ·⟩)

/-- The live wiring is certified: nothing to do, and no scoped route rests on
a filter the transport could not report. -/
def liveMatches (managed : String → Bool) (desired : Desired) (live : List LiveRoute)
    (applied : Applied) : Bool :=
  (ownedDiff managed desired live applied).isEmpty &&
    (desired.filter.isEmpty || desired.routes.all fun route =>
      !live.any fun observed => observed.address.text == route.text && observed.filterUnobserved)

theorem mem_ordered {addresses : List String} {address : String} :
    address ∈ ordered addresses ↔ address ∈ addresses := by
  simp [ordered, List.mem_dedup, List.mem_mergeSort]

/-- Every operation names a route this node applied or desires. -/
theorem op_is_applied_or_desired {managed : String → Bool} {desired : Desired}
    {live : List LiveRoute} {applied : Applied} {op : Op}
    (h : op ∈ ownedDiff managed desired live applied) :
    (op.kind ≠ .install ∧ op.address ∈ texts applied.routes) ∨
      (op.kind = .install ∧ op.address ∈ texts desired.routes) := by
  simp only [ownedDiff, List.mem_append, List.mem_map, List.mem_flatMap] at h
  rcases h with (⟨a, ha, rfl⟩ | ⟨a, ha, h⟩) | ⟨a, ha, rfl⟩
  · left
    refine ⟨?_, mem_ordered.mp (List.mem_filter.mp ha).1⟩
    simp only [extraOp]
    split <;> simp
  · have hmem := (List.mem_filter.mp ha).2
    simp only [Bool.and_eq_true, List.contains_iff_mem] at hmem
    simp only [List.mem_cons, List.mem_singleton, List.not_mem_nil, or_false] at h
    rcases h with rfl | rfl
    · exact .inl ⟨by simp, hmem.1.1⟩
    · exact .inr ⟨rfl, hmem.1.2⟩
  · exact .inr ⟨rfl, mem_ordered.mp (List.mem_filter.mp ha).1⟩

/-- A replicator this node did not apply is never removed. -/
theorem removal_is_applied {managed : String → Bool} {desired : Desired}
    {live : List LiveRoute} {applied : Applied} {op : Op}
    (h : op ∈ ownedDiff managed desired live applied) (h_kind : op.kind ≠ .install) :
    op.address ∈ texts applied.routes := by
  rcases op_is_applied_or_desired h with h | h
  · exact h.2
  · exact absurd h.1 h_kind

/-- Only a desired route is installed. -/
theorem install_is_desired {managed : String → Bool} {desired : Desired}
    {live : List LiveRoute} {applied : Applied} {address : String}
    (h : (⟨.install, address⟩ : Op) ∈ ownedDiff managed desired live applied) :
    address ∈ texts desired.routes := by
  rcases op_is_applied_or_desired h with h | h
  · exact absurd rfl h.1
  · exact h.2

/-- A whole route is torn down only when it is no longer desired and its peer
is not desired at any other address: an enrolled peer keeps the application
collections an administrator replicates to it. -/
theorem teardown_only_for_departed_peer {managed : String → Bool} {desired : Desired}
    {live : List LiveRoute} {applied : Applied} {address : String}
    (h : (⟨.teardown, address⟩ : Op) ∈ ownedDiff managed desired live applied) :
    address ∉ texts desired.routes ∧ peerStillDesired desired applied address = false := by
  simp only [ownedDiff, List.mem_append, List.mem_map, List.mem_flatMap] at h
  rcases h with (⟨a, ha, h⟩ | ⟨a, _, h⟩) | ⟨a, _, h⟩
  · have h_undesired := (List.mem_filter.mp ha).2
    simp only [extraOp] at h
    split at h
    · cases h
    · rename_i h_peer
      cases h
      exact ⟨by simpa using h_undesired, by simpa using h_peer⟩
  · simp at h
  · cases h

/-- When nothing is desired for a peer, every route this node applied for it is
torn down whole: a revoked or expired enrollment leaves no replicator behind. -/
theorem nothing_desired_tears_down_every_applied_route {managed : String → Bool}
    {live : List LiveRoute} {applied : Applied} {address : String}
    (h : address ∈ texts applied.routes) :
    (⟨.teardown, address⟩ : Op) ∈
      ownedDiff managed { routes := [], collections := [], filter := [] } live applied := by
  simp only [ownedDiff, List.mem_append, List.mem_map]
  refine .inl (.inl ⟨address, ?_, ?_⟩)
  · simp [extras, texts, mem_ordered] at h ⊢
    exact h
  · simp [extraOp, peerStillDesired]

/-- Application collections on a live route never read as drift: a carried
collection that is neither managed nor desired changes nothing. -/
theorem unowned_collections_are_not_drift (managed : String → Bool) (desired : Desired)
    (live : LiveRoute) (carried extra : List String)
    (h_extra : ∀ collection ∈ extra, owned managed desired collection = false) :
    collectionsChanged managed desired { live with collections := some (carried ++ extra) } =
      collectionsChanged managed desired { live with collections := some carried } := by
  have h_none : extra.filter (owned managed desired) = [] :=
    List.filter_eq_nil_iff.mpr fun collection member => by simp [h_extra collection member]
  simp [collectionsChanged, List.filter_append, h_none]

/-- A sweep is quiet exactly when every applied route is still desired, every
desired route is live, and no owned desired route has drifted. -/
theorem ownedDiff_nil_iff {managed : String → Bool} {desired : Desired} {live : List LiveRoute}
    {applied : Applied} :
    ownedDiff managed desired live applied = [] ↔
      extras desired applied = [] ∧ repairs managed desired live applied = [] ∧
        missing desired live = [] := by
  have h_repairs : (repairs managed desired live applied).flatMap
      (fun address => [(⟨.withdraw, address⟩ : Op), ⟨.install, address⟩]) = [] ↔
      repairs managed desired live applied = [] := by
    cases repairs managed desired live applied <;> simp
  simp only [ownedDiff, List.append_eq_nil_iff, List.map_eq_nil_iff, h_repairs, and_assoc]

/-- A certified sweep issues nothing. -/
theorem liveMatches_quiet {managed : String → Bool} {desired : Desired} {live : List LiveRoute}
    {applied : Applied} (h : liveMatches managed desired live applied = true) :
    ownedDiff managed desired live applied = [] := by
  simp only [liveMatches, Bool.and_eq_true] at h
  exact List.isEmpty_iff.mp h.1

/-- The reported form of a scope never decides a repair. -/
theorem filterCertified_ignores_form (desired : List Scope) (live : List LiveScope)
    (form : LiveForm) :
    filterCertified desired (live.map fun scope => { scope with form := form }) =
      filterCertified desired live := by
  simp [filterCertified, List.map_map, Function.comp_def]

/-- An identity-only observation of the route's own peer is not a move. -/
theorem identity_observation_keeps_route (route observed : Address)
    (h_peer : route.peer.isSome = true) (h_same : observed.peer = route.peer)
    (h_identity : observed.dial = none) (live : LiveRoute)
    (h_route : live.address = route) (h_observed : live.observed = some [observed]) :
    endpointChanged live = false := by
  subst h_route
  simp [endpointChanged, h_observed, Address.equivalent, h_same, h_identity, h_peer,
    List.dedup_cons_of_not_mem]

end PairingReconcile.OwnedDiff
