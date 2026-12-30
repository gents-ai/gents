import Proofs.Store.StoreMigration.RemapReplay

namespace StoreMigration

/-- PayloadRef.close_doc_id and StoredFileChange.content_doc_id live inside
immutable JSON. Their writers create the closing segment or retained file
before publishing its consumer, within tier 5. -/
inductive PayloadDependency : Collection → Collection → Prop where
  | close : PayloadDependency .agentMessage .agentOutputSegment
  | content : PayloadDependency .toolFileChange .toolFileContent

inductive DeclaredRef : Collection → ReplayPhase → Collection → Prop where
  | field {e : FkEdge} (h : CatalogEdge e) : DeclaredRef e.source e.phase e.target
  | payload {s t : Collection} (h : PayloadDependency s t) : DeclaredRef s .phase1Immutable t

theorem DeclaredRef.durable {s t : Collection} {p : ReplayPhase}
    (ref : DeclaredRef s p t) (hd : disposition s = .durable) : disposition t = .durable := by
  cases ref with
  | field h => exact durable_edges_stay_within_durable _ h hd
  | payload h => cases h <;> rfl

theorem DeclaredRef.monotone {s t : Collection} (ref : DeclaredRef s .phase1Immutable t) :
    tier t ≤ tier s := by
  generalize hp : ReplayPhase.phase1Immutable = p at ref
  cases ref with
  | field h => exact (phase1_tier_monotonic _ h hp.symm).1
  | payload h => cases h <;> exact Nat.le_refl _

/-- The source decoder must classify every physical reference. Historical
labels (including fork provenance) do not identify live rows. -/
structure DecodedSnapshot (docs : List SourceDoc) : Prop where
  distinct : DistinctOldIds docs
  immutable : ∀ d ∈ docs, disposition d.collection = .durable →
    ∀ r ∈ d.immutableRefs, DeclaredRef d.collection .phase1Immutable r.1
  mutable : ∀ d ∈ docs, disposition d.collection = .durable →
    ∀ r ∈ d.mutableRefs, DeclaredRef d.collection .phase2Mutable r.1
  closed : ∀ d ∈ docs, disposition d.collection = .durable →
    ∀ r ∈ d.immutableRefs ++ d.mutableRefs, ∃ t ∈ docs, t.oldId = r.2 ∧ t.collection = r.1
  ranked : ∀ d ∈ docs, disposition d.collection = .durable → ∀ t ∈ docs,
    (t.collection, t.oldId) ∈ d.immutableRefs → tier t.collection = tier d.collection →
    t.causalRank < d.causalRank

def durableSnapshot (docs : List SourceDoc) :=
  docs.filter fun d => decide (disposition d.collection = .durable)

theorem durableSnapshot_valid {docs : List SourceDoc} (h : DecodedSnapshot docs) :
    let kept := durableSnapshot docs
    DistinctOldIds kept ∧ AllDurable kept ∧ RefsClosedAndTyped kept ∧ ImmutableAcyclic kept := by
  have mem : ∀ d, d ∈ durableSnapshot docs ↔ d ∈ docs ∧ disposition d.collection = .durable :=
    fun _ => by simp [durableSnapshot]
  refine ⟨((List.filter_sublist docs).map SourceDoc.oldId).nodup h.distinct,
    fun d hd => ((mem d).mp hd).2, ?_, ?_⟩
  · intro d hd r hr
    obtain ⟨hd, durable⟩ := (mem d).mp hd
    obtain ⟨t, ht, i, c⟩ := h.closed d hd durable r hr
    refine ⟨t, (mem t).mpr ⟨ht, ?_⟩, i, c⟩
    rw [c]
    rcases List.mem_append.mp hr with hi | hm
    · exact (h.immutable d hd durable r hi).durable durable
    · exact (h.mutable d hd durable r hm).durable durable
  · intro d hd t ht hr
    obtain ⟨hd, durable⟩ := (mem d).mp hd
    have le : tier t.collection ≤ tier d.collection := (h.immutable d hd durable _ hr).monotone
    rcases Nat.lt_or_eq_of_le le with lt | eq
    · exact .inl lt
    · exact .inr ⟨eq, h.ranked d hd durable t ((mem t).mp ht).1 hr eq⟩

theorem durableSnapshot_replay {docs : List SourceDoc} (h : DecodedSnapshot docs) (start : DocId) :
    let kept := durableSnapshot docs
    ∃ table rows, replayStore kept start = .ok (table, rows) ∧
      Complete table kept ∧ InjectiveRemap table ∧ rows.length = kept.length ∧
      ∀ t ∈ rows, disposition t.collection = .durable ∧
        NoDangling rows (t.immutableRefs ++ t.mutableRefs) := by
  obtain ⟨ids, durable, closed, acyclic⟩ := durableSnapshot_valid h
  obtain ⟨table, rows, run, complete, inj, _, count, cols, _, _, safe⟩ :=
    replayStore_referential_integrity _ start ids closed acyclic
  refine ⟨table, rows, run, complete, inj, count, fun t ht => ⟨?_, safe t ht⟩⟩
  have col := List.mem_map_of_mem TargetDoc.collection ht
  rw [cols] at col
  obtain ⟨d, hd, eq⟩ := List.mem_map.mp col
  rw [← eq]
  exact durable d ((topoOrder_perm _).mem_iff.mp hd)

end StoreMigration
