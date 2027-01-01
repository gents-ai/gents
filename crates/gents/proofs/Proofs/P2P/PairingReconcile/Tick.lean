import Proofs.P2P.PairingReconcile.OwnedDiff

/-! One reconcile tick for one peer: read the desired wiring, dial if the peer
is not known to be connected, issue the owned diff against the transport, and
record what was applied. -/

namespace PairingReconcile.Tick

open PairingReconcile.OwnedDiff

/-- A replicator as the transport holds it. `filter` is `none` when the
transport does not report filters. -/
structure Replicator where
  address : Address
  collections : List String
  filter : Option (List LiveScope)
  deriving DecidableEq, Repr

/-- Premise (transport reporting): a replicator is reported at the address it
was installed at, with the collections it carries and, when the transport
reports filters, the filter it was installed with. The embedded transport's
replication tests are the evidence. -/
def observe (replicator : Replicator) : LiveRoute :=
  { address := replicator.address
    collections := some replicator.collections
    filterUnobserved := replicator.filter.isNone
    filter := replicator.filter
    observed := some [replicator.address] }

structure World where
  replicators : List Replicator
  applied : Applied
  deriving DecidableEq, Repr

/-- What one tick reads. `desired` is `none` when no wiring is desired for the
peer; `desiredReadable` is false when the desired state could not be read at
all, which is not the same thing. -/
structure Sweep where
  desiredReadable : Bool
  desired : Option Desired
  activeReadable : Bool
  activePeers : List String
  deriving DecidableEq, Repr

structure Outcome where
  readFailed : Bool
  dialed : Bool
  peerActive : Bool
  ops : List Op
  liveMatches : Bool
  world : World
  deriving DecidableEq, Repr

def noWiring : Desired := { routes := [], collections := [], filter := [] }

/-- What a withdrawal leaves of one replicator: the collections and scopes this
reconciler does not own. -/
def unowned (managed : String → Bool) (desired : Desired) (replicator : Replicator) :
    Replicator :=
  { replicator with
    collections := replicator.collections.filter (!owned managed desired ·)
    filter := replicator.filter.map
      (·.filter fun scope => !owned managed desired scope.scope.collection) }

/-- Premise (transport, pinned DefraDB): removing collections from a replicator
leaves its other collections replicating and removes the replicator once none
remain. -/
def withdrawn (managed : String → Bool) (desired : Desired) (replicators : List Replicator)
    (address : String) : List Replicator :=
  (replicators.map fun replicator =>
    if replicator.address.text == address then unowned managed desired replicator
    else replicator).filter fun replicator =>
      replicator.address.text != address || !replicator.collections.isEmpty

/-- The replicators the transport holds for the peer of `address`.

Premise (transport, pinned DefraDB): the transport holds one replicator per
peer, and adding a replicator sets that peer's address, collections and filters
to exactly the ones given. -/
def samePeer (address : Address) (replicator : Replicator) : Bool :=
  replicator.address.text == address.text ||
    (address.peer.isSome && replicator.address.peer == address.peer)

def extended (desired : Desired) (address : Address) (kept : List Replicator) : Replicator :=
  { address
    collections := kept.flatMap (·.collections) ++ desired.collections
    filter := some (kept.flatMap (fun replicator => replicator.filter.getD []) ++
      desired.filter.map (⟨·, .predicate⟩)) }

/-- What a teardown leaves of the transport's replicators.

Premise (transport, pinned DefraDB `deny_peer`): barring a peer ends its
sessions and removes every replicator toward it, with its retry markers, in one
step, and an add racing the bar is rolled back.

Decision: a teardown bars the peer of the route and admits it again. The bar is
what removes the replicators; it is lifted because the peer's revocation is
delivered to it over the same transport and a peer enrolls again by dialing
in, so a standing bar would strand both. What keeps a collection from being
added after the teardown is the writers' hold on the peer's replicator and the
enrollment read inside it (`tla/NativeReplicationRevocation.tla`). -/
def tornDown (replicators : List Replicator) (applied : Applied) (address : String) :
    List Replicator :=
  match applied.routes.find? (·.text == address) with
  | some route => replicators.filter (!samePeer route ·)
  | none => replicators.filter (·.address.text != address)

def forgotten (applied : Applied) (address : String) : Applied :=
  let routes := applied.routes.filter (·.text != address)
  { routes, filter := if routes.isEmpty then [] else applied.filter }

/-- The effect of one issued operation. An install replaces the peer's
replicator with one at that address carrying the desired collections and
whatever unowned collections the transport held for the peer, and records the
route with the desired scope. A teardown removes every replicator toward the
route's peer from the transport and the route from the record, and the applied
scope goes with the last route. A
withdrawal removes only the owned collections.

Decision: a withdrawn route that is still desired stays recorded as applied.
It is being repaired, and the record is what lets a later revocation tear the
whole route down if this node stops between the withdrawal and the install. -/
def applyOp (managed : String → Bool) (desired : Desired) (world : World) (op : Op) : World :=
  match op.kind with
  | .install =>
      match desired.routes.find? (·.text == op.address) with
      | none => world
      | some address =>
          let kept := (world.replicators.filter (samePeer address)).map (unowned managed desired)
          { replicators :=
              world.replicators.filter (!samePeer address ·) ++
                [extended desired address kept]
            applied :=
              { routes := world.applied.routes.filter (·.text != op.address) ++ [address]
                filter := desired.filter } }
  | .withdraw =>
      { replicators := withdrawn managed desired world.replicators op.address
        applied :=
          if (texts desired.routes).contains op.address then world.applied
          else forgotten world.applied op.address }
  | .teardown =>
      { replicators := tornDown world.replicators world.applied op.address
        applied := forgotten world.applied op.address }

/-- The peer counts as connected only when the active-peer list could be read
and names the peer of a dialable desired route. An unreadable list, another
peer's entry, and a route with no dial address all leave it unknown. -/
def knownActive (sweep : Sweep) (desired : Desired) : Bool :=
  sweep.activeReadable &&
    desired.routes.any fun route =>
      route.dial.isSome && route.peer.any sweep.activePeers.contains

/-- Decision: an unknown connection is dialed, and so is a known one whose
applied routes differ from the desired ones, because the endpoint moved. -/
def dials (sweep : Sweep) (desired : Desired) (applied : Applied) : Bool :=
  !desired.routes.isEmpty &&
    ((!applied.routes.isEmpty && !sameMembers (texts applied.routes) (texts desired.routes)) ||
      !knownActive sweep desired)

/-- Decision: a failed read of the desired state changes nothing, whereas an
absent desired state tears down everything this node applied and forgets the
applied record. -/
def tick (managed : String → Bool) (sweep : Sweep) (world : World) : Outcome :=
  if !sweep.desiredReadable then
    { readFailed := true, dialed := false, peerActive := false, ops := [], liveMatches := false
      world }
  else
    let desired := sweep.desired.getD noWiring
    let ops := ownedDiff managed desired (world.replicators.map observe) world.applied
    let after := ops.foldl (applyOp managed desired) world
    { readFailed := false
      dialed := dials sweep desired world.applied
      peerActive := knownActive sweep desired || dials sweep desired world.applied
      ops
      liveMatches := liveMatches managed desired (after.replicators.map observe) after.applied
      world :=
        if sweep.desired.isNone && !after.applied.routes.isEmpty then
          { after with applied := { routes := [], filter := [] } }
        else after }

theorem read_failure_changes_nothing (managed : String → Bool) (sweep : Sweep) (world : World)
    (h : sweep.desiredReadable = false) :
    (tick managed sweep world).world = world ∧ (tick managed sweep world).ops = [] ∧
      (tick managed sweep world).dialed = false := by
  simp [tick, h]

theorem withdrawn_keeps_other_addresses (managed : String → Bool) (desired : Desired)
    (replicators : List Replicator) (address : String) (replicator : Replicator)
    (h_mem : replicator ∈ replicators) (h_other : replicator.address.text ≠ address) :
    replicator ∈ withdrawn managed desired replicators address := by
  simp only [withdrawn, List.mem_filter, List.mem_map]
  exact ⟨⟨replicator, h_mem, by simp [h_other]⟩, by simp [h_other]⟩

theorem forgotten_routes_subset {applied : Applied} {address : String} {route : Address}
    (h : route ∈ (forgotten applied address).routes) : route ∈ applied.routes := by
  simp only [forgotten, List.mem_filter] at h
  exact h.1

/-- An operation records only routes that were recorded or are desired. -/
theorem applyOp_routes_from (managed : String → Bool) (desired : Desired) (world : World)
    (op : Op) (route : Address)
    (h : route ∈ (applyOp managed desired world op).applied.routes) :
    route ∈ world.applied.routes ∨ route ∈ desired.routes := by
  unfold applyOp at h
  split at h
  · split at h
    · exact Or.inl h
    · rename_i found h_find
      simp only [List.mem_append, List.mem_filter, List.mem_singleton] at h
      rcases h with h | h
      · exact Or.inl h.1
      · exact Or.inr (h ▸ List.mem_of_find?_eq_some h_find)
  · split at h
    · exact Or.inl h
    · exact Or.inl (forgotten_routes_subset h)
  · exact Or.inl (forgotten_routes_subset h)

theorem applyOp_keeps_other_addresses (managed : String → Bool) (desired : Desired)
    (world : World) (op : Op)
    (replicator : Replicator) (h_mem : replicator ∈ world.replicators)
    (h_other : replicator.address.text ≠ op.address)
    (h_peer : ∀ address ∈ desired.routes, samePeer address replicator = false)
    (h_applied : ∀ address ∈ world.applied.routes, samePeer address replicator = false) :
    replicator ∈ (applyOp managed desired world op).replicators := by
  unfold applyOp
  split
  · split
    · exact h_mem
    · rename_i address h_find
      simp [h_mem, h_peer address (List.mem_of_find?_eq_some h_find)]
  · exact withdrawn_keeps_other_addresses managed desired _ _ replicator h_mem h_other
  · simp only [tornDown]
    split
    · rename_i route h_find
      simp [h_mem, h_applied route (List.mem_of_find?_eq_some h_find)]
    · simp [h_mem, h_other]

theorem fold_keeps_untouched_addresses (managed : String → Bool) (desired : Desired)
    (ops : List Op) (world : World)
    (replicator : Replicator) (h_mem : replicator ∈ world.replicators)
    (h_other : ∀ op ∈ ops, replicator.address.text ≠ op.address)
    (h_peer : ∀ address ∈ desired.routes, samePeer address replicator = false)
    (h_applied : ∀ address ∈ world.applied.routes, samePeer address replicator = false) :
    replicator ∈ (ops.foldl (applyOp managed desired) world).replicators := by
  induction ops generalizing world with
  | nil => exact h_mem
  | cons op rest ih =>
      simp only [List.foldl_cons]
      exact ih _ (applyOp_keeps_other_addresses managed desired world op replicator h_mem
        (h_other op (List.mem_cons_self _ _)) h_peer h_applied)
        (fun other h_rest => h_other other (List.mem_cons_of_mem _ h_rest))
        (fun route h_route =>
          (applyOp_routes_from managed desired world op route h_route).elim
            (h_applied route) (h_peer route))

/-- Every operation of a sweep names an applied route or a route with no live
replicator. -/
theorem op_is_applied_or_missing {managed : String → Bool} {desired : Desired}
    {live : List LiveRoute} {applied : Applied}
    {op : Op} (h : op ∈ ownedDiff managed desired live applied) :
    op.address ∈ texts applied.routes ∨ op.address ∉ texts (live.map (·.address)) := by
  by_cases h_kind : op.kind = .install
  · simp only [ownedDiff, List.mem_append, List.mem_map, List.mem_flatMap] at h
    rcases h with (⟨a, _, rfl⟩ | ⟨a, ha, h⟩) | ⟨a, ha, rfl⟩
    · simp only [extraOp] at h_kind
      split at h_kind <;> cases h_kind
    · have hmem := (List.mem_filter.mp ha).2
      simp only [Bool.and_eq_true, List.contains_iff_mem] at hmem
      simp only [List.mem_cons, List.mem_singleton, List.not_mem_nil, or_false] at h
      rcases h with rfl | rfl <;> exact Or.inl hmem.1.1
    · have hmem := (List.mem_filter.mp ha).2
      exact Or.inr (by simpa using hmem)
  · exact Or.inl (removal_is_applied h h_kind)

/-- A replicator at an address this node never applied, for a peer no desired
or applied route names, survives every tick. -/
theorem unowned_replicator_survives (managed : String → Bool) (sweep : Sweep) (world : World)
    (replicator : Replicator)
    (h_mem : replicator ∈ world.replicators)
    (h_unowned : replicator.address.text ∉ texts world.applied.routes)
    (h_peer : ∀ address ∈ (sweep.desired.getD noWiring).routes,
      samePeer address replicator = false)
    (h_applied : ∀ address ∈ world.applied.routes, samePeer address replicator = false) :
    replicator ∈ (tick managed sweep world).world.replicators := by
  unfold tick
  split
  · exact h_mem
  · have h_kept := fold_keeps_untouched_addresses managed (sweep.desired.getD noWiring)
      (ownedDiff managed (sweep.desired.getD noWiring) (world.replicators.map observe)
        world.applied)
      world replicator h_mem (by
        intro op h_op h_same
        rcases op_is_applied_or_missing h_op with h_recorded | h_missing
        · exact h_unowned (h_same ▸ h_recorded)
        · apply h_missing
          simp only [texts, List.map_map, List.mem_map, Function.comp]
          exact ⟨replicator, h_mem, by simpa [observe] using h_same⟩) h_peer h_applied
    simp only []
    split <;> exact h_kept

/-- A withdrawal never removes a collection this reconciler does not own: the
application collections an administrator replicates to an enrolled peer outlast
every repair of its enrollment route. -/
theorem withdrawal_keeps_unowned_collections (managed : String → Bool) (desired : Desired)
    (replicators : List Replicator) (address : String) (replicator : Replicator)
    (collection : String) (h_mem : replicator ∈ replicators)
    (h_carried : collection ∈ replicator.collections)
    (h_unowned : owned managed desired collection = false) :
    ∃ kept ∈ withdrawn managed desired replicators address,
      kept.address = replicator.address ∧ collection ∈ kept.collections := by
  by_cases h_same : replicator.address.text = address
  · refine ⟨unowned managed desired replicator, ?_, rfl, ?_⟩
    · simp only [withdrawn, List.mem_filter, List.mem_map]
      refine ⟨⟨replicator, h_mem, by simp [h_same]⟩, ?_⟩
      have h_kept : collection ∈ (unowned managed desired replicator).collections := by
        simp [unowned, h_carried, h_unowned]
      simp only [Bool.or_eq_true, Bool.not_eq_true', List.isEmpty_eq_false_iff_exists_mem]
      exact .inr ⟨collection, h_kept⟩
    · simp [unowned, h_carried, h_unowned]
  · exact ⟨replicator, withdrawn_keeps_other_addresses managed desired _ _ replicator h_mem h_same,
      rfl, h_carried⟩

/-- An install never drops a collection this reconciler does not own from the
peer it installs for. -/
theorem install_keeps_unowned_collections (managed : String → Bool) (desired : Desired)
    (world : World) (op : Op) (address : Address) (replicator : Replicator)
    (collection : String) (h_kind : op.kind = .install)
    (h_route : desired.routes.find? (·.text == op.address) = some address)
    (h_mem : replicator ∈ world.replicators) (h_same : samePeer address replicator = true)
    (h_carried : collection ∈ replicator.collections)
    (h_unowned : owned managed desired collection = false) :
    ∃ kept ∈ (applyOp managed desired world op).replicators, collection ∈ kept.collections := by
  refine ⟨extended desired address
    ((world.replicators.filter (samePeer address)).map (unowned managed desired)), ?_, ?_⟩
  · simp [applyOp, h_kind, h_route]
  · simp only [extended, List.mem_append, List.mem_flatMap, List.mem_map, List.mem_filter]
    exact .inl ⟨unowned managed desired replicator, ⟨replicator, ⟨h_mem, h_same⟩, rfl⟩,
      by simp [unowned, h_carried, h_unowned]⟩

end PairingReconcile.Tick
