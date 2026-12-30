import Proofs.Store.StoreMigration.RemapReplay

namespace StoreMigration

structure AttachmentRef where
  digest : String
  size : Nat
  deriving DecidableEq

structure InlineAttachment where
  sessionOldId : DocId
  ref : AttachmentRef
  data : String
  deriving DecidableEq

structure Attachment where
  sessionNewId : DocId
  ref : AttachmentRef
  data : String
  deriving DecidableEq

def Attachment.key (a : Attachment) := (a.sessionNewId, a.ref.digest)

inductive ExtractionError where
  | missingSession (id : DocId)
  | conflictingPayload (session : DocId) (digest : String)

structure Extraction where
  attachments : List Attachment
  replacements : List AttachmentRef

/-- Digest and size are supplied by the validated byte decoder. Reject conflicting
bytes or sizes under a session key, even if both inputs claim the same digest. -/
def extractInlineAttachments (table : RemapTable) :
    List InlineAttachment → Except ExtractionError Extraction
  | [] => .ok ⟨[], []⟩
  | x :: xs =>
    match table.lookup x.sessionOldId with
    | some (.agentSession, n) => do
      let rest ← extractInlineAttachments table xs
      let a : Attachment := ⟨n, x.ref, x.data⟩
      let refs := x.ref :: rest.replacements
      if a.key ∈ rest.attachments.map Attachment.key then
        if a ∈ rest.attachments then return ⟨rest.attachments, refs⟩
        else throw (.conflictingPayload n x.ref.digest)
      else return ⟨a :: rest.attachments, refs⟩
    | _ => .error (.missingSession x.sessionOldId)

def Extracted (table : RemapTable) (x : InlineAttachment) (a : Attachment) :=
  table.lookup x.sessionOldId = some (.agentSession, a.sessionNewId) ∧
  a.ref = x.ref ∧ a.data = x.data

structure ExtractionValid (table : RemapTable) (xs : List InlineAttachment)
    (out : Extraction) : Prop where
  unique : (out.attachments.map Attachment.key).Nodup
  order : out.replacements = xs.map InlineAttachment.ref
  resolves : ∀ x ∈ xs, ∃ a ∈ out.attachments, Extracted table x a
  source : ∀ a ∈ out.attachments, ∃ x ∈ xs, Extracted table x a

variable {table : RemapTable} {xs : List InlineAttachment} {out : Extraction}

private theorem insert_valid {x : InlineAttachment} {a : Attachment}
    (h : ExtractionValid table xs out) (ha : Extracted table x a)
    (rows : List Attachment) (unique : (rows.map Attachment.key).Nodup)
    (mem : ∀ b, b ∈ rows ↔ b = a ∨ b ∈ out.attachments) :
    ExtractionValid table (x :: xs) ⟨rows, x.ref :: out.replacements⟩ := by
  refine ⟨unique, by simp [h.order], ?_, ?_⟩
  · intro y hy
    rcases List.mem_cons.mp hy with eq | ht
    · subst y
      exact ⟨a, (mem a).mpr (.inl rfl), ha⟩
    obtain ⟨b, hb, he⟩ := h.resolves y ht
    exact ⟨b, (mem b).mpr (.inr hb), he⟩
  · intro b hb
    rcases (mem b).mp hb with eq | ht
    · subst b
      exact ⟨x, by simp, ha⟩
    obtain ⟨y, hy, he⟩ := h.source b ht
    exact ⟨y, List.mem_cons_of_mem _ hy, he⟩

private theorem extraction_valid (run : extractInlineAttachments table xs = .ok out) :
    ExtractionValid table xs out := by
  induction xs generalizing out with
  | nil =>
    simp [extractInlineAttachments] at run
    subst out
    exact ⟨by simp, rfl, by simp, by simp⟩
  | cons x xs ih =>
    rw [extractInlineAttachments] at run
    split at run
    · rename_i n lookup
      cases h : extractInlineAttachments table xs with
      | error => simp [h, Bind.bind, Except.bind] at run
      | ok rest =>
        have valid := ih h
        let a : Attachment := ⟨n, x.ref, x.data⟩
        have ha : Extracted table x a := ⟨lookup, rfl, rfl⟩
        simp only [h, Bind.bind, Except.bind, pure, Except.pure] at run
        split at run
        · split at run
          · rename_i mem
            cases run
            apply insert_valid valid ha _ valid.unique
            intro b
            exact ⟨Or.inr, fun h => h.elim (fun eq => eq ▸ mem) id⟩
          · contradiction
        · rename_i fresh
          cases run
          exact insert_valid valid ha _ (List.nodup_cons.mpr ⟨fresh, valid.unique⟩)
            (fun _ => List.mem_cons)
    · contradiction

theorem extractInlineAttachments_unique_per_session_digest
    (run : extractInlineAttachments table xs = .ok out) :
    (out.attachments.map Attachment.key).Nodup :=
  (extraction_valid run).unique

theorem extractInlineAttachments_every_ref_resolved
    (run : extractInlineAttachments table xs = .ok out) :
    out.replacements = xs.map InlineAttachment.ref ∧
    ∀ x ∈ xs, ∃ a ∈ out.attachments, Extracted table x a :=
  ⟨(extraction_valid run).order, (extraction_valid run).resolves⟩

theorem extractInlineAttachments_preserves_session_fk
    (run : extractInlineAttachments table xs = .ok out) :
    ∀ a ∈ out.attachments, ∃ x ∈ xs,
      table.lookup x.sessionOldId = some (.agentSession, a.sessionNewId) := by
  intro a ha
  obtain ⟨x, hx, he⟩ := (extraction_valid run).source a ha
  exact ⟨x, hx, he.1⟩

theorem extractInlineAttachments_total (inj : InjectiveRemap table)
    (sessions : ∀ x ∈ xs, ∃ n, table.lookup x.sessionOldId = some (.agentSession, n))
    (consistent : ∀ x ∈ xs, ∀ y ∈ xs, x.sessionOldId = y.sessionOldId →
      x.ref.digest = y.ref.digest → x = y) :
    ∃ out, extractInlineAttachments table xs = .ok out := by
  induction xs with
  | nil => exact ⟨_, rfl⟩
  | cons x xs ih =>
    obtain ⟨n, hn⟩ := sessions x (by simp)
    obtain ⟨rest, h⟩ := ih (fun y hy => sessions y (by simp [hy]))
      (fun y hy z hz => consistent y (by simp [hy]) z (by simp [hz]))
    simp only [extractInlineAttachments, hn, h, Bind.bind, Except.bind, pure, Except.pure]
    split
    · rename_i mem
      obtain ⟨a, ha, eq⟩ := List.mem_map.mp mem
      obtain ⟨y, hy, look, ref, data⟩ := (extraction_valid h).source a ha
      obtain ⟨id, digest⟩ := Prod.mk.inj eq
      have old := congrArg Prod.fst (inj _ (lookup_member look) _ (lookup_member hn) id)
      have same := consistent y (by simp [hy]) x (by simp) old (by rw [← ref]; exact digest)
      subst y
      have ea : a = ⟨n, x.ref, x.data⟩ := by cases a; simp_all
      rw [ea] at ha
      rw [if_pos ha]
      exact ⟨_, rfl⟩
    · exact ⟨_, rfl⟩

end StoreMigration
