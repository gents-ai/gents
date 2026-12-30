import Proofs.Store.StoreMigration.CollectionCatalog

namespace StoreMigration

abbrev DocId := Nat
abbrev DocRef := Collection × DocId
abbrev RemapTable := List (DocId × DocRef)

/-- The decoder supplies the rank from causal creation history and projects
present, typed FK fields in schema order. Logical IDs and DIDs are unchanged. -/
structure SourceDoc where
  oldId : DocId
  collection : Collection
  causalRank : Nat
  immutableRefs : List DocRef := []
  mutableRefs : List DocRef := []

structure TargetDoc where
  newId : DocId
  collection : Collection
  immutableRefs : List DocRef
  mutableRefs : List DocRef
  deriving DecidableEq

def DistinctOldIds (docs : List SourceDoc) := (docs.map SourceDoc.oldId).Nodup

def AllDurable (docs : List SourceDoc) :=
  ∀ d ∈ docs, disposition d.collection = .durable

def RefsClosedAndTyped (docs : List SourceDoc) :=
  ∀ d ∈ docs, ∀ r ∈ d.immutableRefs ++ d.mutableRefs,
    ∃ t ∈ docs, t.oldId = r.2 ∧ t.collection = r.1

def earlier (a b : SourceDoc) : Prop :=
  tier a.collection < tier b.collection ∨
  (tier a.collection = tier b.collection ∧ a.causalRank < b.causalRank)

def ImmutableAcyclic (docs : List SourceDoc) :=
  ∀ d ∈ docs, ∀ t ∈ docs, (t.collection, t.oldId) ∈ d.immutableRefs → earlier t d

def inOrder (a b : SourceDoc) : Bool :=
  decide (tier a.collection < tier b.collection ∨
    (tier a.collection = tier b.collection ∧ a.causalRank ≤ b.causalRank))

def ReplayOrdered (docs : List SourceDoc) := docs.Pairwise (fun a b => inOrder a b = true)

def topoOrder (docs : List SourceDoc) := docs.mergeSort inOrder

theorem topoOrder_ordered (docs : List SourceDoc) : ReplayOrdered (topoOrder docs) := by
  apply List.sorted_mergeSort
  · intro a b c
    simp only [inOrder, decide_eq_true_eq]
    omega
  · intro a b
    simp only [inOrder, Bool.or_eq_true, decide_eq_true_eq]
    omega

theorem topoOrder_perm (docs : List SourceDoc) : (topoOrder docs).Perm docs :=
  List.mergeSort_perm docs inOrder

theorem topoOrder_distinct {docs : List SourceDoc} (h : DistinctOldIds docs) :
    DistinctOldIds (topoOrder docs) :=
  ((topoOrder_perm docs).map SourceDoc.oldId).nodup_iff.mpr h

theorem topoOrder_preserves {docs : List SourceDoc} (h : RefsClosedAndTyped docs)
    (a : ImmutableAcyclic docs) : RefsClosedAndTyped (topoOrder docs) ∧
    ImmutableAcyclic (topoOrder docs) := by
  simpa only [RefsClosedAndTyped, ImmutableAcyclic, (topoOrder_perm docs).mem_iff] using And.intro h a

inductive ReplayError where
  | missing (ref : DocRef)
  | wrongCollection (ref : DocRef)
  | mismatchedRows
  deriving DecidableEq

def lookupRemap (table : RemapTable) (oldId : DocId) (expectedCol : Collection) :
    Except ReplayError DocId :=
  match table.lookup oldId with
  | none => .error (.missing (expectedCol, oldId))
  | some (c, n) =>
    if c = expectedCol then .ok n else .error (.wrongCollection (expectedCol, oldId))

def resolve (table : RemapTable) : List DocRef → Except ReplayError (List DocRef)
  | [] => .ok []
  | (c, k) :: rs => do
    let n ← lookupRemap table k c
    return (c, n) :: (← resolve table rs)

/-- The stage starts empty. Allocation is in a separate ID space from the source. -/
def runPhase1 (table : RemapTable) (nextId : DocId) :
    List SourceDoc → Except ReplayError (RemapTable × List TargetDoc × DocId)
  | [] => .ok (table, [], nextId)
  | d :: ds => do
    let refs ← resolve table d.immutableRefs
    let (final, rest, stop) ← runPhase1
      (table ++ [(d.oldId, d.collection, nextId)]) (nextId + 1) ds
    return (final, ⟨nextId, d.collection, refs, []⟩ :: rest, stop)

def replayPhase1 (docs : List SourceDoc) (nextId : DocId) := runPhase1 [] nextId docs

def replayPhase2 (table : RemapTable) :
    List SourceDoc → List TargetDoc → Except ReplayError (List TargetDoc)
  | [], [] => .ok []
  | d :: ds, t :: ts => do
    let id ← lookupRemap table d.oldId d.collection
    if id ≠ t.newId ∨ d.collection ≠ t.collection then throw .mismatchedRows
    let refs ← resolve table d.mutableRefs
    return {t with mutableRefs := refs} :: (← replayPhase2 table ds ts)
  | _, _ => .error .mismatchedRows

def replayStore (docs : List SourceDoc) (startId : DocId) :
    Except ReplayError (RemapTable × List TargetDoc) := do
  let ordered := topoOrder docs
  let (table, rows, _) ← replayPhase1 ordered startId
  return (table, ← replayPhase2 table ordered rows)

def Complete (table : RemapTable) (docs : List SourceDoc) :=
  ∀ d ∈ docs, ∃ n, table.lookup d.oldId = some (d.collection, n)

def Resolved (table : RemapTable) (r : DocRef) :=
  ∃ n, table.lookup r.2 = some (r.1, n)

theorem lookup_member {table : RemapTable} {k : DocId} {r : DocRef}
    (h : table.lookup k = some r) : (k, r) ∈ table := by
  obtain ⟨l, t, rfl, _⟩ := List.lookup_eq_some_iff.mp h
  simp

private theorem lookup_extend {table : RemapTable} {k : DocId} {r : DocRef}
    (h : table.lookup k = some r) (tail : RemapTable) :
    (table ++ tail).lookup k = some r := by simp [List.lookup_append, h]

private theorem resolve_total {table : RemapTable} {rs : List DocRef}
    (h : ∀ r ∈ rs, Resolved table r) :
    ∃ out, ∀ tail, resolve (table ++ tail) rs = .ok out := by
  induction rs with
  | nil => exact ⟨[], fun _ => rfl⟩
  | cons r rs ih =>
    obtain ⟨c, k⟩ := r
    obtain ⟨n, hn⟩ := h (c, k) (by simp)
    obtain ⟨out, ho⟩ := ih fun r hr => h r (by simp [hr])
    refine ⟨(c, n) :: out, fun tail => ?_⟩
    change table.lookup k = some (c, n) at hn
    simp [resolve, lookupRemap, lookup_extend hn tail, ho tail, pure, Except.pure, Bind.bind, Except.bind]

def NoDangling (rows : List TargetDoc) (refs : List DocRef) :=
  ∀ r ∈ refs, ∃ t ∈ rows, t.newId = r.2 ∧ t.collection = r.1

def Covered (table : RemapTable) (rows : List TargetDoc) :=
  ∀ entry ∈ table, ∃ t ∈ rows, t.newId = entry.2.2 ∧ t.collection = entry.2.1

private theorem resolve_sound {table : RemapTable} {rows : List TargetDoc}
    (cover : Covered table rows) {rs out : List DocRef}
    (h : resolve table rs = .ok out) : NoDangling rows out := by
  induction rs generalizing out with
  | nil =>
    simp [resolve] at h
    simp [h, NoDangling]
  | cons r rs ih =>
    obtain ⟨c, k⟩ := r
    cases he : table.lookup k with
    | none => simp [resolve, lookupRemap, he, Bind.bind, Except.bind] at h
    | some v =>
      obtain ⟨col, n⟩ := v
      by_cases hc : col = c
      · subst col
        cases hs : resolve table rs with
        | error => simp [resolve, lookupRemap, he, hs, Bind.bind, Except.bind] at h
        | ok rest =>
          simp [resolve, lookupRemap, he, hs, Bind.bind, Except.bind, pure, Except.pure] at h
          subst out
          exact List.forall_mem_cons.mpr ⟨cover _ (lookup_member he), ih hs⟩
      · simp [resolve, lookupRemap, he, hc, Bind.bind, Except.bind] at h

/-- In addition to closure, every field is resolved in source order, with its
multiplicity preserved. Phase two may only replace the deferred list. -/
inductive Matched (table : RemapTable) (patched : Bool) :
    List SourceDoc → List TargetDoc → Prop where
  | nil : Matched table patched [] []
  | cons {d : SourceDoc} {t : TargetDoc} {ds ts}
      (id : table.lookup d.oldId = some (d.collection, t.newId))
      (col : t.collection = d.collection)
      (imm : resolve table d.immutableRefs = .ok t.immutableRefs)
      (deferred : if patched then resolve table d.mutableRefs = .ok t.mutableRefs else t.mutableRefs = [])
      (rest : Matched table patched ds ts) : Matched table patched (d :: ds) (t :: ts)

def Ready (table : RemapTable) (docs : List SourceDoc) :=
  ∀ d ∈ docs, ∀ r ∈ d.immutableRefs, Resolved table r ∨
    ∃ t ∈ docs, t.oldId = r.2 ∧ t.collection = r.1 ∧ earlier t d

private theorem initially_ready {ds : List SourceDoc} (h : RefsClosedAndTyped ds)
    (a : ImmutableAcyclic ds) : Ready [] ds := by
  intro d hd r hr
  obtain ⟨t, ht, id, col⟩ := h d hd r (List.mem_append_left _ hr)
  exact .inr ⟨t, ht, id, col, a d hd t ht (by simpa [id, col])⟩

private theorem head_ready {table : RemapTable} {d : SourceDoc} {ds : List SourceDoc}
    (ord : ReplayOrdered (d :: ds)) (h : Ready table (d :: ds)) :
    ∀ r ∈ d.immutableRefs, Resolved table r := by
  intro r hr
  rcases h d (by simp) r hr with ok | ⟨t, ht, _, _, lt⟩
  · exact ok
  · unfold earlier at lt
    rcases List.mem_cons.mp ht with eq | mem
    · subst t
      omega
    · have le := (List.pairwise_cons.mp ord).1 t mem
      simp only [inOrder, decide_eq_true_eq] at le
      omega

private theorem tail_ready {table : RemapTable} {d : SourceDoc} {ds : List SourceDoc}
    (h : Ready table (d :: ds)) {next : DocId}
    (fresh : table.lookup d.oldId = none) :
    Ready (table ++ [(d.oldId, d.collection, next)]) ds := by
  intro x hx r hr
  rcases h x (List.mem_cons_of_mem _ hx) r hr with ⟨n, hn⟩ | ⟨t, ht, id, col, lt⟩
  · exact .inl ⟨n, lookup_extend hn _⟩
  rcases List.mem_cons.mp ht with eq | mem
  · subst t
    exact .inl ⟨next, by simp [← id, ← col, List.lookup_append, fresh]⟩
  · exact .inr ⟨t, mem, id, col, lt⟩

def rowEntries : List SourceDoc → List TargetDoc → RemapTable
  | d :: ds, t :: ts => (d.oldId, d.collection, t.newId) :: rowEntries ds ts
  | _, _ => []

private theorem phase1_aux (ds : List SourceDoc) (table : RemapTable) (start : DocId)
    (ord : ReplayOrdered ds) (ids : DistinctOldIds ds) (ready : Ready table ds)
    (fresh : ∀ d ∈ ds, table.lookup d.oldId = none) :
    ∃ rows, let final := table ++ rowEntries ds rows
            runPhase1 table start ds = .ok (final, rows, start + ds.length) ∧
            Matched final false ds rows ∧
            rows.map TargetDoc.newId = List.range' start ds.length := by
  induction ds generalizing table start with
  | nil => exact ⟨[], by simp [runPhase1, rowEntries, Matched.nil]⟩
  | cons d ds ih =>
    obtain ⟨imm, hm⟩ := resolve_total (head_ready ord ready)
    have hd := fresh d (by simp)
    obtain ⟨missing, nodup⟩ := List.nodup_cons.mp (show (d.oldId :: ds.map SourceDoc.oldId).Nodup from ids)
    let entry := (d.oldId, d.collection, start)
    have disjoint : ∀ x ∈ ds, (table ++ [entry]).lookup x.oldId = none := by
      intro x hx
      have ne : x.oldId ≠ d.oldId := fun eq => missing (List.mem_map.mpr ⟨x, hx, eq⟩)
      simp [List.lookup_append, fresh x (by simp [hx]), entry, beq_eq_false_iff_ne.mpr ne, List.lookup_cons]
    obtain ⟨rows, run, matched, range⟩ := ih _ (start + 1) (List.pairwise_cons.mp ord).2
      nodup (tail_ready ready hd) disjoint
    refine ⟨⟨start, d.collection, imm, []⟩ :: rows, ?_⟩
    dsimp only
    rw [rowEntries, show table ++ entry :: rowEntries ds rows =
        (table ++ [entry]) ++ rowEntries ds rows by simp]
    refine ⟨?_, .cons ?_ rfl ?_ rfl matched, ?_⟩
    · have now := hm []
      rw [List.append_nil] at now
      simp only [runPhase1, now, Bind.bind, Except.bind,
        run, pure, Except.pure, List.length_cons]
      rw [show start + 1 + ds.length = start + (ds.length + 1) by rw [Nat.add_right_comm, Nat.add_assoc]]
    · apply lookup_extend
      simp [List.lookup_append, hd, entry]
    · simpa only [List.append_assoc, List.singleton_append] using hm (entry :: rowEntries ds rows)
    · simp only [List.map_cons, range, List.length_cons, List.range'_succ]

theorem replayPhase1_total {docs : List SourceDoc} (start : DocId)
    (ids : DistinctOldIds docs) (closed : RefsClosedAndTyped docs) (acyclic : ImmutableAcyclic docs) :
    ∃ table rows, replayPhase1 (topoOrder docs) start = .ok (table, rows, start + docs.length) ∧
      table = rowEntries (topoOrder docs) rows ∧ Matched table false (topoOrder docs) rows ∧
      rows.map TargetDoc.newId = List.range' start docs.length := by
  obtain ⟨h, a⟩ := topoOrder_preserves closed acyclic
  obtain ⟨rows, run, matched, range⟩ := phase1_aux _ [] start (topoOrder_ordered docs)
    (topoOrder_distinct ids) (initially_ready h a) (by simp)
  rw [(topoOrder_perm docs).length_eq] at run range
  exact ⟨_, rows, run, rfl, matched, range⟩

variable {table : RemapTable} {ds : List SourceDoc} {ts : List TargetDoc} {b : Bool}

theorem replayPhase1_domain_complete (m : Matched table b ds ts) :
    Complete table ds ∧ ∀ d ∈ ds, ∃ n, (d.oldId, d.collection, n) ∈ table := by
  have h : Complete table ds := by
    induction m with
    | nil => simp [Complete]
    | cons id _ _ _ _ ih => exact List.forall_mem_cons.mpr ⟨⟨_, id⟩, ih⟩
  refine ⟨h, fun d hd => ?_⟩
  obtain ⟨n, hn⟩ := h d hd
  exact ⟨n, lookup_member hn⟩

theorem Matched.keys (m : Matched table b ds ts) :
    (rowEntries ds ts).map Prod.snd = ts.map (fun t => (t.collection, t.newId)) ∧
    ts.map TargetDoc.collection = ds.map SourceDoc.collection ∧ ts.length = ds.length := by
  induction m with
  | nil => simp [rowEntries]
  | cons _ col _ _ _ ih => simp [rowEntries, col, ih.1, ih.2.1, ih.2.2]

theorem Matched.covered (m : Matched table b ds ts) (h : table = rowEntries ds ts) :
    Covered table ts := by
  intro e he
  have mem := List.mem_map_of_mem Prod.snd he
  rw [h, m.keys.1] at mem
  obtain ⟨t, ht, eq⟩ := List.mem_map.mp mem
  exact ⟨t, ht, congrArg Prod.snd eq, congrArg Prod.fst eq⟩

theorem unique_key {α β : Type} {f : α → β} {xs : List α} (h : (xs.map f).Nodup)
    {a b : α} (ha : a ∈ xs) (hb : b ∈ xs) (eq : f a = f b) : a = b := by
  induction xs with
  | nil => contradiction
  | cons x xs ih =>
    obtain ⟨hn, ht⟩ := List.nodup_cons.mp h
    rcases List.mem_cons.mp ha with hax | hat <;> rcases List.mem_cons.mp hb with hbx | hbt
    · exact hax.trans hbx.symm
    · subst x
      exact False.elim (hn (List.mem_map.mpr ⟨_, hbt, eq.symm⟩))
    · subst x
      exact False.elim (hn (List.mem_map.mpr ⟨_, hat, eq⟩))
    · exact ih ht hat hbt

def InjectiveRemap (t : RemapTable) :=
  ∀ a ∈ t, ∀ b ∈ t, a.2.2 = b.2.2 → a = b

def InRange (t : RemapTable) (start stop : DocId) :=
  ∀ e ∈ t, start ≤ e.2.2 ∧ e.2.2 < stop

theorem replayPhase1_injective (m : Matched table false ds ts)
    (h : table = rowEntries ds ts) {start count : Nat}
    (range : ts.map TargetDoc.newId = List.range' start count) :
    InjectiveRemap table ∧ InRange table start (start + count) := by
  have eq : table.map (fun e => e.2.2) = List.range' start count := by
    rw [h, ← range]
    simpa [List.map_map, Function.comp_def] using congrArg (List.map Prod.snd) m.keys.1
  constructor
  · have nd := eq.symm ▸ List.nodup_range' start count
    exact fun _ ha _ hb he => unique_key nd ha hb he
  · intro e he
    have mem := List.mem_map_of_mem (fun x => x.2.2) he
    rw [eq] at mem
    obtain ⟨i, hi, hi'⟩ := List.mem_range'.mp mem
    dsimp only at hi'
    rw [hi', Nat.one_mul]
    exact ⟨Nat.le_add_right _ _, Nat.add_lt_add_left hi _⟩

theorem Matched.safe (m : Matched table b ds ts) {allRows : List TargetDoc}
    (cover : Covered table allRows) :
    ∀ t ∈ ts, NoDangling allRows (t.immutableRefs ++ t.mutableRefs) := by
  induction m with
  | nil => simp
  | cons _ _ imm deferred _ ih =>
    refine List.forall_mem_cons.mpr ⟨?_, ih⟩
    intro r hr
    rcases List.mem_append.mp hr with hi | hm
    · exact resolve_sound cover imm r hi
    · split at deferred
      · exact resolve_sound cover deferred r hm
      · simp [deferred] at hm

theorem replayPhase1_zero_dangling_immutable (m : Matched table false ds ts)
    (h : table = rowEntries ds ts) :
    ∀ t ∈ ts, NoDangling ts t.immutableRefs :=
  fun t ht r hr => m.safe (m.covered h) t ht r (List.mem_append_left _ hr)

def frozen (t : TargetDoc) := (t.newId, t.collection, t.immutableRefs)

private theorem patch_total (m : Matched table false ds ts)
    (ready : ∀ d ∈ ds, ∀ r ∈ d.mutableRefs, Resolved table r) :
    ∃ out, replayPhase2 table ds ts = .ok out ∧ Matched table true ds out ∧
      rowEntries ds out = rowEntries ds ts ∧ out.map frozen = ts.map frozen := by
  induction m with
  | nil => exact ⟨[], rfl, .nil, rfl, rfl⟩
  | @cons d t ds ts id col imm _ _ ih =>
    obtain ⟨refs, hr⟩ := resolve_total (ready d (by simp))
    have now := hr []
    rw [List.append_nil] at now
    obtain ⟨out, run, matched, entries, keys⟩ := ih fun x hx => ready x (by simp [hx])
    refine ⟨{t with mutableRefs := refs} :: out, ?_, .cons id col imm now matched, ?_, ?_⟩
    · simp [replayPhase2, lookupRemap, id, col, now, run, Bind.bind, Except.bind, pure, Except.pure]
    · simp [rowEntries, entries]
    · simp [frozen, keys]

theorem replayPhase2_total (m : Matched table false ds ts) (closed : RefsClosedAndTyped ds) :
    ∃ out, replayPhase2 table ds ts = .ok out ∧ Matched table true ds out ∧
      rowEntries ds out = rowEntries ds ts ∧ out.map frozen = ts.map frozen := by
  apply patch_total m
  intro d hd r hr
  obtain ⟨t, ht, id, col⟩ := closed d hd r (List.mem_append_right _ hr)
  obtain ⟨n, hn⟩ := (replayPhase1_domain_complete m).1 t ht
  exact ⟨n, by rw [← id, ← col, hn]⟩

theorem replayStore_referential_integrity (docs : List SourceDoc) (start : DocId)
    (ids : DistinctOldIds docs) (closed : RefsClosedAndTyped docs) (acyclic : ImmutableAcyclic docs) :
    ∃ table rows, replayStore docs start = .ok (table, rows) ∧
      Complete table docs ∧ InjectiveRemap table ∧ InRange table start (start + docs.length) ∧
      rows.length = docs.length ∧ rows.map TargetDoc.collection = (topoOrder docs).map SourceDoc.collection ∧
      table = rowEntries (topoOrder docs) rows ∧ Matched table true (topoOrder docs) rows ∧
      (∀ t ∈ rows, NoDangling rows (t.immutableRefs ++ t.mutableRefs)) := by
  obtain ⟨table, first, run, entries, m, range⟩ := replayPhase1_total start ids closed acyclic
  obtain ⟨out, patch, final, same, _⟩ := replayPhase2_total m (topoOrder_preserves closed acyclic).1
  obtain ⟨inj, bounds⟩ := replayPhase1_injective m entries range
  refine ⟨table, out, ?_, ?_, inj, bounds, final.keys.2.2.trans (topoOrder_perm docs).length_eq,
    final.keys.2.1, entries.trans same.symm, final, final.safe (final.covered (entries.trans same.symm))⟩
  · simp [replayStore, run, patch, Bind.bind, Except.bind, pure, Except.pure]
  · exact fun d hd => (replayPhase1_domain_complete m).1 d ((topoOrder_perm docs).mem_iff.mpr hd)

def causalSnapshot : List SourceDoc := [
  ⟨10, .agentMessage, 0, [(.agentSession, 4), (.agentSession, 4), (.agentRequest, 5)], []⟩,
  ⟨9, .agentRequest, 4, [(.agentSession, 4), (.agentSession, 4), (.agent, 3),
    (.agentRequest, 5), (.agentToolCall, 7)], []⟩,
  ⟨8, .agentRequest, 3, [(.agentSession, 4), (.agentSession, 4), (.agent, 3), (.agentRequest, 5)], []⟩,
  ⟨7, .agentToolCall, 2, [(.agentSession, 4), (.agentRequest, 5), (.agentSession, 4), (.agentToolCall, 6)], []⟩,
  ⟨6, .agentToolCall, 1, [(.agentSession, 4), (.agentRequest, 5), (.agentSession, 4)], []⟩,
  ⟨5, .agentRequest, 0, [(.agentSession, 4), (.agentSession, 4), (.agent, 3)],
    [(.agentRequest, 8), (.agentMessage, 10)]⟩,
  ⟨4, .agentSession, 0, [(.agent, 3)], []⟩,
  ⟨3, .agent, 1, [], []⟩,
  ⟨2, .tenant, 0, [(.node, 1)], []⟩,
  ⟨1, .node, 0, [], []⟩]

def checkCausalReplay : Bool :=
  match replayStore causalSnapshot 101 with
  | .error _ => false
  | .ok (table, rows) =>
    decide (table = causalSnapshot.reverse.map (fun d => (d.oldId, d.collection, d.oldId + 100))) &&
    decide (rows.map TargetDoc.newId = List.range' 101 10) &&
    rows.all fun t =>
      let refs := t.immutableRefs ++ t.mutableRefs
      (refs.all fun r => rows.any fun x => decide (x.collection = r.1 ∧ x.newId = r.2)) &&
      (if t.newId = 105 then decide (t.mutableRefs = [(.agentRequest, 108), (.agentMessage, 110)])
        else true) &&
      (if t.newId = 107 then decide ((Collection.agentToolCall, 106) ∈ t.immutableRefs) else true) &&
      (if t.newId = 108 then decide ((Collection.agentRequest, 105) ∈ t.immutableRefs) else true) &&
      (if t.newId = 109 then decide ((Collection.agentToolCall, 107) ∈ t.immutableRefs) else true) &&
      (if t.newId = 110 then decide ((Collection.agentRequest, 105) ∈ t.immutableRefs) else true)

theorem causal_replay_witness : checkCausalReplay = true := by decide +kernel

end StoreMigration
