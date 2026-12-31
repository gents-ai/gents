import Proofs.Shared.Basic

/-! Providers share one HTTP transport. It persists the capture after body
rewrites and immediately before the network call; this is the provider-boundary
ordering modeled below. -/

namespace RenderedCapture

/-- A resumed request starts a fresh capture scope after every scope already
durably recorded for the same request and kind. Unpersisted allocations need
not be retained because they cannot have reached the provider boundary. -/
def lastScope : List Nat → Nat
  | [] => 0
  | n :: rest => max n (lastScope rest)

def nextScope (persisted : List Nat) : Nat := lastScope persisted + 1

theorem persisted_scope_precedes_next (persisted : List Nat) (n : Nat)
    (h : n ∈ persisted) : n < nextScope persisted := by
  induction persisted with
  | nil => simp at h
  | cons first rest ih =>
      simp only [List.mem_cons] at h
      simp only [nextScope, lastScope]
      cases h with
      | inl heq => subst n; omega
      | inr hrest =>
          have bound := ih hrest
          simp only [nextScope] at bound
          omega

/-- The permission and audit boundary the capture is attributed to. -/
abbrev NodeDid := Nat

/-- Identity of exactly one provider attempt: node, session, request `_docID`
(DefraDB document identity, not the non-unique `AgentRequest.request_id` field),
turn, and attempt within the turn. The durable key is the SHA-256 digest of a
canonical JSON array of this tuple (`capture_key` in gents-loop), injective while
SHA-256 is collision-free (`boundary.rendered-capture.key-encoding-injectivity`). -/
structure CaptureKey where
  nodeDid : NodeDid
  sessionId : SessionId
  requestId : RequestId
  turnIndex : Nat
  attempt : Nat
  deriving DecidableEq, Repr

/-- One part of a sent body. `file` is the data of an image, PDF or file block;
`other` is the rest, text a person typed and tool results included. -/
inductive BodyPart where
  | other (content : Nat)
  | file (data : Nat)
  deriving DecidableEq, Repr

inductive RecordedPart where
  | kept (part : BodyPart)
  | named (reference : Nat)
  deriving DecidableEq, Repr

/-- What a record holds for one part: a file block whose data equals a file this
request has read is replaced by the reference that names the file. `known` pairs
each read file's reference with its data. Everything else is kept as it was sent,
so text that only looks like a file stays. -/
def recordedPart (known : List (Nat × Nat)) : BodyPart → RecordedPart
  | .other content => .kept (.other content)
  | .file data =>
      match known.find? (·.2 == data) with
      | some (reference, _) => .named reference
      | none => .kept (.file data)

def recorded (known : List (Nat × Nat)) (body : List BodyPart) : List RecordedPart :=
  body.map (recordedPart known)

/-- Equal records are records of equal bodies, also when two requests had read
different files. `digests` is the premise that a digest names one file's bytes. -/
theorem equal_records_have_equal_bodies (known known' : List (Nat × Nat))
    (digests : ∀ a ∈ known, ∀ b ∈ known', a.1 = b.1 → a.2 = b.2)
    (body body' : List BodyPart) (same : recorded known body = recorded known' body') :
    body = body' := by
  have part (a b : BodyPart) (same : recordedPart known a = recordedPart known' b) : a = b := by
    cases a <;> cases b <;> simp only [recordedPart] at same
    · simpa using same
    · split at same <;> simp at same
    · split at same <;> simp at same
    · split at same <;> split at same
      · rename_i foundA _ _ _ foundB
        have dataA := List.find?_some foundA
        have dataB := List.find?_some foundB
        have equal := digests _ (List.mem_of_find?_eq_some foundA) _
          (List.mem_of_find?_eq_some foundB) (by simpa using same)
        simp only [beq_iff_eq] at dataA dataB
        exact congrArg BodyPart.file (dataA.symm.trans (equal.trans dataB))
      · simp at same
      · simp at same
      · simpa using same
  induction body generalizing body' with
  | nil => cases body' <;> simp_all [recorded]
  | cons first rest ih =>
      cases body' with
      | nil => simp [recorded] at same
      | cons first' rest' =>
          simp only [recorded, List.map_cons, List.cons.injEq] at same
          rw [part _ _ same.1, ih _ same.2]

/-- The HTTP JSON body as capture stores it: the sent body with each file this
request has read named by its reference (`recorded`), then parsed and
canonicalized (`canonical_json` in gents-loop). Two captures are equal when their
canonical JSON is, and the body's original key order and whitespace are not
retained. -/
structure CanonicalRequest where
  value : Nat
  deriving DecidableEq, Repr

/-! Commit witness equality is supplied by DefraDB; CID computation and
collision resistance are external database guarantees. -/

abbrev FieldCommitWitness := Nat
abbrev ArtifactRef := Nat
abbrev CanonicalBytes := List Nat

def canonicalBytes (request : CanonicalRequest) : CanonicalBytes := [request.value]

def decodeCanonical : CanonicalBytes → Option CanonicalRequest
  | [value] => some { value }
  | _ => none

@[simp] theorem canonical_bytes_roundtrip (request : CanonicalRequest) :
    decodeCanonical (canonicalBytes request) = some request := by
  cases request <;> rfl

/-- A block document of a capture's manifest tree: a leaf holding its bytes in
full, or a node naming the blocks it is built from, in order. -/
inductive StoredRequest where
  | full (bytes : CanonicalBytes)
  /-- Integrity uses the database commit identity, never a self-attested
  digest. -/
  | manifest (blocks : List (ArtifactRef × FieldCommitWitness))
  deriving DecidableEq, Repr

structure StoredVersion where
  commit : FieldCommitWitness
  encoded : StoredRequest

abbrev ArtifactStore := ArtifactRef → Option StoredVersion

mutual

/-- Bounded recursive decode: every block's field commit must equal the witness
its parent pins; fuel bounds work and makes cycles fail closed. -/
def resolveBytes (store : ArtifactStore) : Nat → ArtifactRef →
    FieldCommitWitness → Option CanonicalBytes
  | 0, _, _ => none
  | fuel + 1, ref, expected => do
      let version ← store ref
      if version.commit != expected then none else
        match version.encoded with
        | .full bytes => some bytes
        | .manifest blocks => do
            let chunks ← resolveBlocks store fuel blocks
            some (chunks.foldr (· ++ ·) [])

/-- Resolve the bytes of every block a manifest names, in list order. Fuel is
one shared budget across the manifest and everything it references; fuel `0`
fails closed, including for the empty manifest. -/
def resolveBlocks (store : ArtifactStore) : Nat →
    List (ArtifactRef × FieldCommitWitness) → Option (List CanonicalBytes)
  | 0, _ => none
  | _, [] => some []
  | fuel + 1, (ref, witness) :: rest => do
      let chunk ← resolveBytes store fuel ref witness
      let chunks ← resolveBlocks store fuel rest
      some (chunk :: chunks)

end

def resolveRequest (store : ArtifactStore) (fuel : Nat) (ref : ArtifactRef)
    (expected : FieldCommitWitness) : Option CanonicalRequest := do
  let bytes ← resolveBytes store fuel ref expected
  decodeCanonical bytes

theorem full_resolves_exactly (store : ArtifactStore) (ref witness : Nat)
    (request : CanonicalRequest)
    (h : store ref = some { commit := witness, encoded := .full (canonicalBytes request) }) :
    resolveRequest store 1 ref witness = some request := by
  simp [resolveRequest, resolveBytes, h]

/-- This witness covers two manifest levels and one leaf; it is not a general
height theorem for the native reader’s eight-level bound. -/
theorem nested_manifest_resolves_exactly (store : ArtifactStore)
    (root rootWitness branch branchWitness leaf leafWitness : Nat)
    (request : CanonicalRequest)
    (hRoot : store root = some ⟨rootWitness, .manifest [(branch, branchWitness)]⟩)
    (hBranch : store branch = some ⟨branchWitness, .manifest [(leaf, leafWitness)]⟩)
    (hLeaf : store leaf = some ⟨leafWitness, .full (canonicalBytes request)⟩) :
    resolveRequest store 5 root rootWitness = some request := by
  simp [resolveRequest, resolveBytes, resolveBlocks, hRoot, hBranch, hLeaf,
    canonical_bytes_roundtrip]

theorem witness_mismatch_fails_closed (store : ArtifactStore) (ref expected actual : Nat)
    (encoded : StoredRequest) (hNe : actual ≠ expected)
    (h : store ref = some { commit := actual, encoded }) :
    resolveRequest store 1 ref expected = none := by
  simp [resolveRequest, resolveBytes, h, hNe]

theorem no_fuel_fails_closed (store : ArtifactStore) (ref witness : Nat) :
    resolveRequest store 0 ref witness = none := by
  rfl

/-- `blocks` is stored, in list order aligned with `chunks`, as full documents
whose commits are exactly the pinned witnesses. -/
inductive FullBlocks (store : ArtifactStore) :
    List (ArtifactRef × FieldCommitWitness) → List CanonicalBytes → Prop where
  | nil : FullBlocks store [] []
  | cons (blockRef : ArtifactRef) (blockWitness : FieldCommitWitness)
      (chunk : CanonicalBytes) (rest : List (ArtifactRef × FieldCommitWitness))
      (chunks : List CanonicalBytes)
      (h : store blockRef = some { commit := blockWitness, encoded := .full chunk })
      (hTail : FullBlocks store rest chunks) :
      FullBlocks store ((blockRef, blockWitness) :: rest) (chunk :: chunks)

theorem FullBlocks.lengths {store : ArtifactStore}
    {blocks : List (ArtifactRef × FieldCommitWitness)} {chunks : List CanonicalBytes}
    (h : FullBlocks store blocks chunks) : blocks.length = chunks.length := by
  induction h with
  | nil => rfl
  | cons _ _ _ _ _ _ _ ih => simpa using ih

theorem resolveBlocks_of_full (store : ArtifactStore) :
    ∀ (blocks : List (ArtifactRef × FieldCommitWitness)) (chunks : List CanonicalBytes)
      (fuel : Nat), chunks.length + 1 ≤ fuel → FullBlocks store blocks chunks →
      resolveBlocks store fuel blocks = some chunks := by
  intro blocks
  induction blocks with
  | nil =>
      intro chunks fuel hFuel hFull
      cases hFull
      cases fuel with
      | zero => simp at hFuel
      | succ m => simp [resolveBlocks]
  | cons entry rest ih =>
      obtain ⟨headRef, headWitness⟩ := entry
      intro chunks fuel hFuel hFull
      cases hFull with
      | cons _ _ chunk _ chunks hHeadStore hTail =>
          cases fuel with
          | zero => simp at hFuel
          | succ m =>
              have hLe : chunks.length + 1 ≤ m := by
                simp only [List.length_cons] at hFuel; omega
              have hHead : resolveBytes store m headRef headWitness = some chunk := by
                cases m with
                | zero => omega
                | succ m' => simp [resolveBytes, hHeadStore]
              have hRest := ih chunks m hLe hTail
              simp only [resolveBlocks]
              simp [hHead, hRest]

theorem resolveBlocks_insufficient_fuel (store : ArtifactStore) :
    ∀ (blocks : List (ArtifactRef × FieldCommitWitness)) (fuel : Nat),
      fuel ≤ blocks.length → resolveBlocks store fuel blocks = none := by
  intro blocks
  induction blocks with
  | nil =>
      intro fuel hLe
      cases fuel with
      | zero => rfl
      | succ m => simp at hLe
  | cons entry rest ih =>
      obtain ⟨headRef, headWitness⟩ := entry
      intro fuel hLe
      cases fuel with
      | zero => rfl
      | succ m =>
          have hRestNone : resolveBlocks store m rest = none :=
            ih m (by simp only [List.length_cons] at hLe; omega)
          simp only [resolveBlocks]
          cases h : resolveBytes store m headRef headWitness <;> simp [hRestNone]

theorem resolveBytes_absent (store : ArtifactStore) :
    ∀ (fuel : Nat) (ref : ArtifactRef) (witness : FieldCommitWitness),
      (∀ encoded, store ref ≠ some { commit := witness, encoded }) →
      resolveBytes store fuel ref witness = none := by
  intro fuel
  induction fuel with
  | zero => intro _ _ _; rfl
  | succ m =>
      intro ref witness hAbsent
      cases hStore : store ref with
      | none => simp [resolveBytes, hStore]
      | some version =>
          have hNe : version.commit ≠ witness := by
            intro hEq
            exact hAbsent version.encoded (by
              rw [hStore]
              rw [← hEq])
          simp [resolveBytes, hStore, hNe]

theorem resolveBlocks_unresolvable (store : ArtifactStore) :
    ∀ (blocks : List (ArtifactRef × FieldCommitWitness)) (fuel : Nat)
      (blockRef : ArtifactRef) (blockWitness : FieldCommitWitness),
      (blockRef, blockWitness) ∈ blocks →
      (∀ encoded, store blockRef ≠ some { commit := blockWitness, encoded }) →
      resolveBlocks store fuel blocks = none := by
  intro blocks
  induction blocks with
  | nil => intro fuel blockRef blockWitness hMem _; cases hMem
  | cons entry rest ih =>
      obtain ⟨headRef, headWitness⟩ := entry
      intro fuel blockRef blockWitness hMem hAbsent
      cases fuel with
      | zero => rfl
      | succ m =>
          simp only [List.mem_cons] at hMem
          cases hMem with
          | inl hHead =>
              have hRefEq : blockRef = headRef := congrArg Prod.fst hHead
              have hWitEq : blockWitness = headWitness := congrArg Prod.snd hHead
              subst hRefEq
              subst hWitEq
              simp only [resolveBlocks]
              rw [resolveBytes_absent _ _ _ _ hAbsent]
              simp
          | inr hMemTail =>
              have hRestNone : resolveBlocks store m rest = none :=
                ih m blockRef blockWitness hMemTail hAbsent
              simp only [resolveBlocks]
              cases h : resolveBytes store m headRef headWitness <;> simp [hRestNone]

theorem manifest_of_fulls_resolves_exactly (store : ArtifactStore) (ref witness : Nat)
    (blocks : List (ArtifactRef × FieldCommitWitness)) (chunks : List CanonicalBytes)
    (request : CanonicalRequest)
    (hStore : store ref = some { commit := witness, encoded := .manifest blocks })
    (hBlocks : FullBlocks store blocks chunks)
    (hConcat : chunks.foldr (· ++ ·) [] = canonicalBytes request) :
    resolveRequest store (blocks.length + 2) ref witness = some request := by
  have hLen := hBlocks.lengths
  have hBlocks' : resolveBlocks store (blocks.length + 1) blocks = some chunks :=
    resolveBlocks_of_full store blocks chunks _ (by omega) hBlocks
  show resolveRequest store (blocks.length + 1 + 1) ref witness = some request
  simp [resolveRequest, resolveBytes, hStore, hBlocks', hConcat]

theorem manifest_witness_mismatch_fails_closed (store : ArtifactStore)
    (fuel ref witness : Nat) (blocks : List (ArtifactRef × FieldCommitWitness))
    (blockRef blockWitness : Nat) (version : StoredVersion)
    (hStored : store ref = some { commit := witness, encoded := .manifest blocks })
    (hListed : (blockRef, blockWitness) ∈ blocks)
    (hMismatch : version.commit ≠ blockWitness)
    (hBlock : store blockRef = some version) :
    resolveRequest store fuel ref witness = none := by
  have hAbsent : ∀ encoded, store blockRef ≠ some { commit := blockWitness, encoded } := by
    intro encoded hEq
    rw [hBlock] at hEq
    injection hEq with hVer
    exact hMismatch (by rw [hVer])
  cases fuel with
  | zero => rfl
  | succ m =>
      have hNone : resolveBlocks store m blocks = none :=
        resolveBlocks_unresolvable store blocks m blockRef blockWitness hListed hAbsent
      simp [resolveRequest, resolveBytes, hStored, hNone]

theorem manifest_missing_ref_fails_closed (store : ArtifactStore)
    (fuel ref witness : Nat) (blocks : List (ArtifactRef × FieldCommitWitness))
    (blockRef blockWitness : Nat)
    (hStored : store ref = some { commit := witness, encoded := .manifest blocks })
    (hListed : (blockRef, blockWitness) ∈ blocks)
    (hMissing : store blockRef = none) :
    resolveRequest store fuel ref witness = none := by
  have hAbsent : ∀ encoded, store blockRef ≠ some { commit := blockWitness, encoded } := by
    intro encoded hEq
    rw [hMissing] at hEq
    exact Option.noConfusion hEq
  cases fuel with
  | zero => rfl
  | succ m =>
      have hNone : resolveBlocks store m blocks = none :=
        resolveBlocks_unresolvable store blocks m blockRef blockWitness hListed hAbsent
      simp [resolveRequest, resolveBytes, hStored, hNone]

theorem manifest_no_fuel_fails_closed (store : ArtifactStore) (ref witness : Nat)
    (blocks : List (ArtifactRef × FieldCommitWitness))
    (hStored : store ref = some { commit := witness, encoded := .manifest blocks }) :
    ∀ fuel ≤ blocks.length + 1, resolveRequest store fuel ref witness = none := by
  intro fuel hLe
  cases fuel with
  | zero => rfl
  | succ m =>
      have hNone : resolveBlocks store m blocks = none :=
        resolveBlocks_insufficient_fuel store blocks m (by omega)
      simp [resolveRequest, resolveBytes, hStored, hNone]

/-- The durable `RenderedRequest` collection as a partial map from capture key
to canonical request. -/
abbrev Store := CaptureKey → Option CanonicalRequest

namespace Store

def empty : Store := fun _ => none

def bind (s : Store) (k : CaptureKey) (r : CanonicalRequest) : Store :=
  fun probe => if probe = k then some r else s probe

@[simp] theorem bind_self (s : Store) (k : CaptureKey) (r : CanonicalRequest) :
    bind s k r k = some r := by
  simp [bind]

@[simp] theorem bind_other (s : Store) (k probe : CaptureKey) (r : CanonicalRequest)
    (h : probe ≠ k) : bind s k r probe = s probe := by
  simp [bind, h]

@[simp] theorem empty_lookup (k : CaptureKey) : empty k = none := rfl

end Store

inductive CaptureOutcome where
  | fresh
  | idempotent
  | rejected
  deriving DecidableEq, Repr

namespace CaptureOutcome

def toContract : CaptureOutcome → String
  | .fresh => "fresh"
  | .idempotent => "idempotent"
  | .rejected => "rejected"

def durable : CaptureOutcome → Bool
  | .fresh => true
  | .idempotent => true
  | .rejected => false

end CaptureOutcome

def capture (s : Store) (k : CaptureKey) (r : CanonicalRequest) :
    CaptureOutcome × Store :=
  match s k with
  | none => (.fresh, Store.bind s k r)
  | some stored => if stored = r then (.idempotent, s) else (.rejected, s)

def captureEncoded (artifacts : ArtifactStore) (fuel ref witness : Nat)
    (s : Store) (k : CaptureKey) : Option (CaptureOutcome × Store) := do
  let request ← resolveRequest artifacts fuel ref witness
  some (capture s k request)

theorem encoded_decode_failure_blocks_capture (artifacts : ArtifactStore)
    (fuel ref witness : Nat) (s : Store) (k : CaptureKey)
    (h : resolveRequest artifacts fuel ref witness = none) :
    captureEncoded artifacts fuel ref witness s k = none := by
  simp [captureEncoded, h]

theorem manifest_resolution_failure_blocks_capture (artifacts : ArtifactStore)
    (fuel ref witness : Nat) (blocks : List (ArtifactRef × FieldCommitWitness))
    (s : Store) (k : CaptureKey)
    (hStored : artifacts ref = some { commit := witness, encoded := .manifest blocks })
    (hUnresolvable : ∀ blockRef blockWitness,
        (blockRef, blockWitness) ∈ blocks →
        ∀ encoded, artifacts blockRef ≠ some { commit := blockWitness, encoded }) :
    captureEncoded artifacts fuel ref witness s k = none := by
  refine encoded_decode_failure_blocks_capture artifacts fuel ref witness s k ?_
  cases blocks with
  | nil =>
      cases fuel with
      | zero => rfl
      | succ m =>
          cases m with
          | zero => simp [resolveRequest, resolveBytes, hStored, resolveBlocks]
          | succ m' =>
              simp [resolveRequest, resolveBytes, hStored, resolveBlocks, decodeCanonical]
  | cons entry rest =>
      obtain ⟨blockRef, blockWitness⟩ := entry
      cases fuel with
      | zero => rfl
      | succ m =>
          have hNone : resolveBlocks artifacts m ((blockRef, blockWitness) :: rest) = none :=
            resolveBlocks_unresolvable artifacts ((blockRef, blockWitness) :: rest) m
              blockRef blockWitness (by simp) (hUnresolvable blockRef blockWitness (by simp))
          simp [resolveRequest, resolveBytes, hStored, hNone]

theorem capture_fresh (s : Store) (k : CaptureKey) (r : CanonicalRequest)
    (h : s k = none) :
    capture s k r = (.fresh, Store.bind s k r) := by
  simp [capture, h]

theorem capture_idempotent (s : Store) (k : CaptureKey) (r : CanonicalRequest)
    (h : s k = some r) :
    capture s k r = (.idempotent, s) := by
  simp [capture, h]

theorem capture_rejects_rebinding (s : Store) (k : CaptureKey)
    (stored r : CanonicalRequest) (h : s k = some stored) (h_conflict : stored ≠ r) :
    capture s k r = (.rejected, s) := by
  simp [capture, h, h_conflict]

theorem capture_outcome_classified (s : Store) (k : CaptureKey) (r : CanonicalRequest) :
    ((capture s k r).1 = .fresh ↔ s k = none) ∧
      ((capture s k r).1 = .idempotent ↔ s k = some r) ∧
      ((capture s k r).1 = .rejected ↔ ∃ stored, s k = some stored ∧ stored ≠ r) := by
  cases h : s k with
  | none => simp [capture, h]
  | some stored =>
      by_cases h_eq : stored = r
      · subst h_eq; simp [capture, h]
      · simp [capture, h, h_eq]

theorem capture_durable_iff (s : Store) (k : CaptureKey) (r : CanonicalRequest) :
    (capture s k r).1.durable = true ↔ (capture s k r).2 k = some r := by
  cases h : s k with
  | none => simp [capture, h, CaptureOutcome.durable]
  | some stored =>
      by_cases h_eq : stored = r
      · subst h_eq; simp [capture, h, CaptureOutcome.durable]
      · simp [capture, h, h_eq, CaptureOutcome.durable]

theorem resolved_capture_durable_iff (artifacts : ArtifactStore) (fuel ref witness : Nat)
    (request : CanonicalRequest)
    (hDecode : resolveRequest artifacts fuel ref witness = some request)
    (s : Store) (k : CaptureKey) :
    ∃ result, captureEncoded artifacts fuel ref witness s k = some result ∧
      (result.1.durable = true ↔ result.2 k = some request) := by
  refine ⟨capture s k request, ?_, capture_durable_iff s k request⟩
  simp [captureEncoded, hDecode]

theorem capture_preserves_bindings (s : Store) (k : CaptureKey) (r : CanonicalRequest)
    {probe : CaptureKey} {stored : CanonicalRequest} (h : s probe = some stored) :
    (capture s k r).2 probe = some stored := by
  cases h_lookup : s k with
  | none =>
      have h_ne : probe ≠ k := by
        intro h_eq
        subst h_eq
        rw [h_lookup] at h
        exact Option.noConfusion h
      simp [capture, h_lookup, Store.bind, h_ne, h]
  | some other =>
      by_cases h_eq : other = r
      · simp [capture, h_lookup, h_eq, h]
      · simp [capture, h_lookup, h_eq, h]

theorem capture_at_other_key_preserves (s : Store) (k probe : CaptureKey)
    (r : CanonicalRequest) (h : probe ≠ k) :
    (capture s k r).2 probe = s probe := by
  cases h_lookup : s k with
  | none => simp [capture, h_lookup, Store.bind, h]
  | some other =>
      by_cases h_eq : other = r
      · simp [capture, h_lookup, h_eq]
      · simp [capture, h_lookup, h_eq]

theorem attempt_distinguishes_facts (k : CaptureKey) {a b : Nat} (h : a ≠ b) :
    ({ k with attempt := a } : CaptureKey) ≠ { k with attempt := b } := by
  intro h_eq
  exact h (congrArg CaptureKey.attempt h_eq)

inductive Stage where
  | assembled
  | durablyCaptured
  | sent
  deriving DecidableEq, Repr

namespace Stage

def toContract : Stage → String
  | .assembled => "assembled"
  | .durablyCaptured => "durablyCaptured"
  | .sent => "sent"

def all : List Stage := [.assembled, .durablyCaptured, .sent]

theorem all_complete (stage : Stage) : stage ∈ all := by
  cases stage <;> simp [all]

end Stage

structure Machine where
  store : Store
  stage : Stage
  key : CaptureKey
  request : CanonicalRequest

inductive Step : Machine → Machine → Prop where
  | captureFresh {pre post : Machine}
      (h_stage : pre.stage = .assembled)
      (h_unbound : pre.store pre.key = none)
      (h_post : post =
        { pre with stage := .durablyCaptured
                 , store := Store.bind pre.store pre.key pre.request })
      : Step pre post
  | captureIdempotent {pre post : Machine}
      (h_stage : pre.stage = .assembled)
      (h_bound : pre.store pre.key = some pre.request)
      (h_post : post = { pre with stage := .durablyCaptured })
      : Step pre post
  | captureRejected {pre post : Machine} (stored : CanonicalRequest)
      (h_stage : pre.stage = .assembled)
      (h_bound : pre.store pre.key = some stored)
      (h_conflict : stored ≠ pre.request)
      (h_post : post = pre)
      : Step pre post
  | send {pre post : Machine}
      (h_stage : pre.stage = .durablyCaptured)
      (h_durable : pre.store pre.key = some pre.request)
      (h_post : post = { pre with stage := .sent })
      : Step pre post
  | concurrentCapture {pre post : Machine} (k : CaptureKey) (r : CanonicalRequest)
      (h_unbound : pre.store k = none)
      (h_post : post = { pre with store := Store.bind pre.store k r })
      : Step pre post

inductive Trace : Machine → Machine → Prop where
  | refl {m : Machine} : Trace m m
  | step {a b c : Machine} : Step a b → Trace b c → Trace a c

namespace Step

theorem preserves_identity {pre post : Machine} (h : Step pre post) :
    post.key = pre.key ∧ post.request = pre.request := by
  cases h with
  | captureFresh _ _ h_post => subst h_post; exact ⟨rfl, rfl⟩
  | captureIdempotent _ _ h_post => subst h_post; exact ⟨rfl, rfl⟩
  | captureRejected _ _ _ _ h_post => subst h_post; exact ⟨rfl, rfl⟩
  | send _ _ h_post => subst h_post; exact ⟨rfl, rfl⟩
  | concurrentCapture _ _ _ h_post => subst h_post; exact ⟨rfl, rfl⟩

theorem store_monotone {pre post : Machine} (h : Step pre post)
    {probe : CaptureKey} {stored : CanonicalRequest}
    (h_bound : pre.store probe = some stored) :
    post.store probe = some stored := by
  cases h with
  | captureFresh _ h_unbound h_post =>
      subst h_post
      have h_ne : probe ≠ pre.key := by
        intro h_eq
        subst h_eq
        rw [h_unbound] at h_bound
        exact Option.noConfusion h_bound
      simpa [Store.bind, h_ne] using h_bound
  | captureIdempotent _ _ h_post => subst h_post; exact h_bound
  | captureRejected _ _ _ _ h_post => subst h_post; exact h_bound
  | send _ _ h_post => subst h_post; exact h_bound
  | concurrentCapture k _ h_unbound h_post =>
      subst h_post
      have h_ne : probe ≠ k := by
        intro h_eq
        subst h_eq
        rw [h_unbound] at h_bound
        exact Option.noConfusion h_bound
      simpa [Store.bind, h_ne] using h_bound

end Step

namespace Trace

theorem preserves_identity {a b : Machine} (h : Trace a b) :
    b.key = a.key ∧ b.request = a.request := by
  induction h with
  | refl => exact ⟨rfl, rfl⟩
  | step h_step _ ih =>
      obtain ⟨hk, hr⟩ := h_step.preserves_identity
      exact ⟨ih.1.trans hk, ih.2.trans hr⟩

theorem store_monotone {a b : Machine} (h : Trace a b) :
    ∀ {probe : CaptureKey} {stored : CanonicalRequest},
      a.store probe = some stored → b.store probe = some stored := by
  induction h with
  | refl => intro _ _ h_bound; exact h_bound
  | step h_step _ ih => intro _ _ h_bound; exact ih (h_step.store_monotone h_bound)

end Trace

def Machine.durable (m : Machine) : Prop :=
  m.store m.key = some m.request

def Machine.Invariant (m : Machine) : Prop :=
  m.stage ≠ Stage.assembled → m.durable

theorem Machine.invariant_of_assembled {m : Machine} (h : m.stage = Stage.assembled) :
    Machine.Invariant m := by
  intro h_ne
  exact absurd h h_ne

theorem Step.preserves_invariant {pre post : Machine}
    (h_inv : Machine.Invariant pre) (h : Step pre post) :
    Machine.Invariant post := by
  cases h with
  | captureFresh _ _ h_post =>
      subst h_post
      intro _
      simp [Machine.durable]
  | captureIdempotent _ h_bound h_post =>
      subst h_post
      intro _
      simpa [Machine.durable] using h_bound
  | captureRejected _ _ _ _ h_post => subst h_post; exact h_inv
  | send _ h_durable h_post =>
      subst h_post
      intro _
      simpa [Machine.durable] using h_durable
  | concurrentCapture k r h_unbound h_post =>
      subst h_post
      intro h_ne
      have h_pre : pre.store pre.key = some pre.request := h_inv h_ne
      have h_ne_key : pre.key ≠ k := by
        intro h_eq
        rw [h_eq, h_unbound] at h_pre
        exact Option.noConfusion h_pre
      simpa [Machine.durable, Store.bind, h_ne_key] using h_pre

theorem Trace.preserves_invariant {a b : Machine} (h : Trace a b)
    (h_inv : Machine.Invariant a) : Machine.Invariant b := by
  induction h with
  | refl => exact h_inv
  | step h_step _ ih => exact ih (h_step.preserves_invariant h_inv)

/-! ## The fenced properties -/

theorem sent_implies_durably_captured {init final : Machine}
    (h_start : init.stage = Stage.assembled)
    (h_trace : Trace init final)
    (h_sent : final.stage = Stage.sent) :
    final.store final.key = some final.request := by
  have h_inv := h_trace.preserves_invariant (Machine.invariant_of_assembled h_start)
  exact h_inv (by rw [h_sent]; decide)

def CaptureStep (pre post : Machine) : Prop :=
  pre.stage = Stage.assembled ∧
    post.stage = Stage.durablyCaptured ∧
    post.store post.key = some post.request ∧
    post.key = pre.key ∧
    post.request = pre.request

/-- **P1' — the send has a witness.** Stronger than P1: every trace from
`assembled` to `sent` factors through a successful capture step for this
`(key, request)`, so a fail-open sink that skipped the write could not produce
such a factorization. -/
theorem sent_requires_a_capture_step {init final : Machine} (h_trace : Trace init final) :
    init.stage = Stage.assembled → final.stage = Stage.sent →
      ∃ pre post, Trace init pre ∧ Step pre post ∧ CaptureStep pre post ∧ Trace post final := by
  induction h_trace with
  | @refl m =>
      intro h_start h_sent
      rw [h_start] at h_sent
      exact absurd h_sent (by decide)
  | @step a b c h_step _ ih =>
      intro h_start h_sent
      cases h_step with
      | captureFresh h_stage h_unbound h_post =>
          refine ⟨a, b, Trace.refl, Step.captureFresh h_stage h_unbound h_post, ?_, by assumption⟩
          subst h_post
          exact ⟨h_stage, rfl, by simp, rfl, rfl⟩
      | captureIdempotent h_stage h_bound h_post =>
          refine ⟨a, b, Trace.refl, Step.captureIdempotent h_stage h_bound h_post, ?_,
            by assumption⟩
          subst h_post
          exact ⟨h_stage, rfl, by simpa using h_bound, rfl, rfl⟩
      | captureRejected stored h_stage h_bound h_conflict h_post =>
          have h_b : b.stage = Stage.assembled := by subst h_post; exact h_start
          obtain ⟨pre, post, t_head, s, cs, t_tail⟩ := ih h_b h_sent
          exact ⟨pre, post,
            Trace.step (Step.captureRejected stored h_stage h_bound h_conflict h_post) t_head,
            s, cs, t_tail⟩
      | send h_stage _ _ =>
          rw [h_start] at h_stage
          exact absurd h_stage (by decide)
      | concurrentCapture k r h_unbound h_post =>
          have h_b : b.stage = Stage.assembled := by subst h_post; exact h_start
          obtain ⟨pre, post, t_head, s, cs, t_tail⟩ := ih h_b h_sent
          exact ⟨pre, post,
            Trace.step (Step.concurrentCapture k r h_unbound h_post) t_head, s, cs, t_tail⟩

/-- **P2 — one capture key names at most one canonical request**, stated over
the request *value*, not a digest, so no honest-writer assumption enters. -/
theorem capture_key_determines_request {init final : Machine} (h_trace : Trace init final)
    {k : CaptureKey} {r r' : CanonicalRequest}
    (h_init : init.store k = some r) (h_final : final.store k = some r') :
    r = r' := by
  have h_carried := h_trace.store_monotone h_init
  rw [h_carried] at h_final
  exact Option.some.inj h_final

theorem capture_failure_blocks_send {init final : Machine} {stored : CanonicalRequest}
    (h_start : init.stage = Stage.assembled)
    (h_bound : init.store init.key = some stored)
    (h_conflict : stored ≠ init.request)
    (h_trace : Trace init final) :
    final.stage ≠ Stage.sent := by
  intro h_sent
  have h_durable := sent_implies_durably_captured h_start h_trace h_sent
  obtain ⟨hk, hr⟩ := h_trace.preserves_identity
  rw [hk, hr] at h_durable
  have h_carried := h_trace.store_monotone h_bound
  rw [h_carried] at h_durable
  exact h_conflict (Option.some.inj h_durable)

structure Scenario where
  key : CaptureKey
  request : CanonicalRequest
  priorBinding : Option CanonicalRequest
  deriving Repr

namespace Scenario

def store (sc : Scenario) : Store :=
  match sc.priorBinding with
  | none => Store.empty
  | some stored => Store.bind Store.empty sc.key stored

@[simp] theorem store_lookup (sc : Scenario) : store sc sc.key = sc.priorBinding := by
  cases h : sc.priorBinding <;> simp [store, h]

def outcome (sc : Scenario) : CaptureOutcome :=
  (capture (store sc) sc.key sc.request).1

def postStore (sc : Scenario) : Store :=
  (capture (store sc) sc.key sc.request).2

def durableAfter (sc : Scenario) : Option CanonicalRequest :=
  postStore sc sc.key

def postStage (sc : Scenario) : Stage :=
  if (outcome sc).durable then .durablyCaptured else .assembled

def sendPermitted (sc : Scenario) : Bool :=
  decide (durableAfter sc = some sc.request)

def providerRequests (sc : Scenario) : Nat :=
  if sendPermitted sc then 1 else 0

def finalStage (sc : Scenario) : Stage :=
  if sendPermitted sc then .sent else postStage sc

def initialMachine (sc : Scenario) : Machine :=
  { store := store sc, stage := .assembled, key := sc.key, request := sc.request }

def finalMachine (sc : Scenario) : Machine :=
  { store := postStore sc, stage := finalStage sc, key := sc.key, request := sc.request }

theorem sendPermitted_iff_durable (sc : Scenario) :
    sendPermitted sc = true ↔ durableAfter sc = some sc.request := by
  simp [sendPermitted]

theorem rejected_blocks_send (sc : Scenario) (h : outcome sc = .rejected) :
    sendPermitted sc = false ∧ postStore sc = store sc := by
  have h_lookup : ∃ stored, store sc sc.key = some stored ∧ stored ≠ sc.request := by
    have := (capture_outcome_classified (store sc) sc.key sc.request).2.2
    exact this.mp h
  obtain ⟨stored, h_bound, h_conflict⟩ := h_lookup
  have h_capture := capture_rejects_rebinding (store sc) sc.key stored sc.request h_bound h_conflict
  constructor
  · simp [sendPermitted, durableAfter, postStore, h_capture, h_bound, h_conflict]
  · simp [postStore, h_capture]

theorem providerRequests_iff_sent (sc : Scenario) :
    providerRequests sc = 1 ↔ finalStage sc = Stage.sent := by
  cases h : sendPermitted sc <;> simp [providerRequests, finalStage, h, postStage] <;>
    cases h_outcome : (outcome sc).durable <;> simp

theorem trace_realizes (sc : Scenario) : Trace (initialMachine sc) (finalMachine sc) := by
  cases h_prior : sc.priorBinding with
  | none =>
      have h_unbound : store sc sc.key = none := by simp [h_prior]
      have h_capture : capture (store sc) sc.key sc.request =
          (.fresh, Store.bind (store sc) sc.key sc.request) :=
        capture_fresh _ _ _ h_unbound
      have h_post : postStore sc = Store.bind (store sc) sc.key sc.request := by
        simp [postStore, h_capture]
      have h_send : sendPermitted sc = true := by
        simp [sendPermitted, durableAfter, h_post]
      refine Trace.step (Step.captureFresh (pre := initialMachine sc)
        (post := { initialMachine sc with stage := .durablyCaptured
                                        , store := Store.bind (store sc) sc.key sc.request })
        rfl h_unbound rfl) ?_
      refine Trace.step (Step.send
        (post := { initialMachine sc with stage := .sent
                                        , store := Store.bind (store sc) sc.key sc.request })
        rfl (by simp [initialMachine]) rfl) ?_
      have : finalMachine sc =
          { initialMachine sc with stage := .sent
                                 , store := Store.bind (store sc) sc.key sc.request } := by
        simp [finalMachine, initialMachine, finalStage, h_send, h_post]
      rw [this]
      exact Trace.refl
  | some stored =>
      have h_bound : store sc sc.key = some stored := by simp [h_prior]
      by_cases h_eq : stored = sc.request
      · subst h_eq
        have h_capture : capture (store sc) sc.key sc.request = (.idempotent, store sc) :=
          capture_idempotent _ _ _ h_bound
        have h_post : postStore sc = store sc := by simp [postStore, h_capture]
        have h_send : sendPermitted sc = true := by
          simp [sendPermitted, durableAfter, h_post, h_bound]
        refine Trace.step (Step.captureIdempotent (pre := initialMachine sc)
          (post := { initialMachine sc with stage := .durablyCaptured })
          rfl (by simpa [initialMachine] using h_bound) rfl) ?_
        refine Trace.step (Step.send
          (post := { initialMachine sc with stage := .sent })
          rfl (by simpa [initialMachine] using h_bound) rfl) ?_
        have : finalMachine sc = { initialMachine sc with stage := .sent } := by
          simp [finalMachine, initialMachine, finalStage, h_send, h_post]
        rw [this]
        exact Trace.refl
      · have h_capture : capture (store sc) sc.key sc.request = (.rejected, store sc) :=
          capture_rejects_rebinding _ _ _ _ h_bound h_eq
        have h_post : postStore sc = store sc := by simp [postStore, h_capture]
        have h_outcome : outcome sc = .rejected := by simp [outcome, h_capture]
        have h_send : sendPermitted sc = false := (rejected_blocks_send sc h_outcome).1
        refine Trace.step (Step.captureRejected (pre := initialMachine sc)
          (post := initialMachine sc) stored rfl (by simpa [initialMachine] using h_bound)
          (by simpa [initialMachine] using h_eq) rfl) ?_
        have : finalMachine sc = initialMachine sc := by
          simp [finalMachine, initialMachine, finalStage, h_send, h_post, postStage,
            h_outcome, CaptureOutcome.durable]
        rw [this]
        exact Trace.refl

end Scenario

/-- The capture version the writer stamps on every record: its request body and
provenance payload are each a manifest tree of block documents pinned by field
commit (`CAPTURE_VERSION` in gents-protocol). -/
def currentCaptureVersion : Nat := 4

/-- What a stored record holds where the reader expects its capture container:
the manifest-tree container the writer produces, a container whose payload is
some other envelope (the full, delta and flat-manifest envelopes of earlier
writers), or bare JSON (the record of the first writer). -/
inductive StoredRecord where
  | treeContainer
  | nonTreeContainer
  | bareJson
  deriving DecidableEq, Repr

/-- The reader admits a record only at the current capture version and only as
the manifest-tree container, before any block is read. Every other record is
refused, never converted into the current format, so a home holding one is
reported and left as it is. -/
def admitsRecord (captureVersion : Nat) : StoredRecord → Bool
  | .treeContainer => captureVersion == currentCaptureVersion
  | .nonTreeContainer | .bareJson => false

theorem only_current_tree_containers_are_admitted (captureVersion : Nat)
    (record : StoredRecord) :
    admitsRecord captureVersion record = true ↔
      captureVersion = currentCaptureVersion ∧ record = .treeContainer := by
  cases record <;> simp [admitsRecord]

/-- The stored state of the block document one manifest entry names. A
`wrongPayload` block holds bytes that do not hash to the entry's content key,
while its field commit still matches the entry; an `absent` block has no
document at the named id. -/
inductive BlockState where
  | healthy
  | wrongPayload
  | absent
  deriving DecidableEq, Repr

/-- The outcome of decoding one turn, as the reader reports it. -/
inductive TurnOutcome where
  | verbatim
  | altered
  | contentKeyMismatch
  | verificationFailure
  | storeFailure
  deriving DecidableEq, Repr

/-- A turn names one entry whose block is in `state`; every other entry is
healthy. A block whose payload misses its content key fails the turn while the
manifest is read, before anything is cached. An absent block fails the turn as
unresolvable. -/
def turnOutcome : BlockState → TurnOutcome
  | .healthy => .verbatim
  | .wrongPayload => .contentKeyMismatch
  | .absent => .verificationFailure

/-- Three turns resolved in order on one shared cache. Each turn's outcome is
decided by its own manifest, so no earlier turn changes what a later one
decodes to. -/
def sequenceOutcomes (first second third : BlockState) :
    TurnOutcome × TurnOutcome × TurnOutcome :=
  (turnOutcome first, turnOutcome second, turnOutcome third)

theorem a_misreferenced_block_entry_drops_only_its_own_turn :
    sequenceOutcomes .wrongPayload .healthy .absent =
      (.contentKeyMismatch, .verbatim, .verificationFailure) := by
  rfl

theorem content_key_mismatch_fails_closed (first third : BlockState) :
    (sequenceOutcomes first .wrongPayload third).2.1 = .contentKeyMismatch := by
  rfl

theorem neighbor_outcome_ignores_earlier_turns (first third : BlockState) :
    (sequenceOutcomes first .healthy third).2.1 = .verbatim := by
  rfl

/-! ## The capturing transport -/

/-- The completion loop inside a request that armed a capture. -/
inductive ScopeKind where
  | inference
  | compaction
  | compactionFallback
  | title
  | oneshot
  | accessReview
  | recap
  deriving DecidableEq, Repr

/-- Compaction and its strict-JSON fallback send through a provider client built
separately from the request's own client. -/
def ScopeKind.onCompactionClient : ScopeKind → Bool
  | .compaction | .compactionFallback => true
  | _ => false

/-- The provider family a capture's provenance names: the family of the client
that built the request, or none when that client recorded none. -/
inductive RecordedFamily where
  | mainClient
  | compactionClient
  | absent
  deriving DecidableEq, Repr

/-- A compaction scope never inherits the main client's family: the family is
provenance for the client that actually sent the request. -/
def recordedFamily (kind : ScopeKind) (mainFamily compactionFamily : Bool) : RecordedFamily :=
  if kind.onCompactionClient then
    if compactionFamily then .compactionClient else .absent
  else if mainFamily then .mainClient else .absent

/-- The completion path a body is posted to. -/
inductive Route where
  | responses
  | chatCompletions
  deriving DecidableEq, Repr

/-- The provider wire shape a capture records, derived from the route. -/
inductive Source where
  | openaiResponses
  | openaiChatCompletions
  deriving DecidableEq, Repr

def Route.source : Route → Source
  | .responses => .openaiResponses
  | .chatCompletions => .openaiChatCompletions

/-- The bytes the provider client hands the transport. -/
inductive Body where
  | json
  | unparseable
  deriving DecidableEq, Repr

/-- Where a capture failed; the send is refused at any of them. -/
inductive FailureStage where
  | decodeBody
  | buildFact
  | persist
  deriving DecidableEq, Repr

/-- Typed classification of why a pre-send rendered-request capture failed.
`decodeBody`, `buildFact` and `persistIntegrity` are deterministic local or
integrity failures; `persistTransientStore` is a transient store or timeout
failure before any provider send was issued. -/
inductive CaptureFailureKind where
  | decodeBody
  | buildFact
  | persistIntegrity
  | persistTransientStore
  deriving DecidableEq, Repr

structure RecordedCapture where
  family : RecordedFamily
  source : Source
  deriving DecidableEq, Repr

/-- One armed send through the capturing transport. -/
structure SendObservation where
  recorded : Option RecordedCapture
  issued : Bool
  refusedAt : Option FailureStage
  deriving DecidableEq, Repr

/-- A body the transport cannot decode is refused before any capture is built.
A persistence timeout here means reconciliation found no matching durable
fact. An identical fact recovered after a timeout is a successful capture. -/
def transportSend (kind : ScopeKind) (route : Route) (body : Body)
    (mainFamily compactionFamily : Bool) (persistTimedOut : Bool := false) : SendObservation :=
  match body, persistTimedOut with
  | .unparseable, _ => { recorded := none, issued := false, refusedAt := some .decodeBody }
  | .json, true => { recorded := none, issued := false, refusedAt := some .persist }
  | .json, false =>
      { recorded := some { family := recordedFamily kind mainFamily compactionFamily
                         , source := route.source }
      , issued := true
      , refusedAt := none }

theorem compaction_capture_uses_its_separately_built_client_family
    (kind : ScopeKind) (route : Route) (mainFamily : Bool)
    (h : kind.onCompactionClient = true) :
    ((transportSend kind route .json mainFamily true).recorded.map (·.family)) =
      some .compactionClient := by
  cases kind <;> simp_all [ScopeKind.onCompactionClient, transportSend, recordedFamily]

theorem compaction_without_built_client_family_does_not_inherit_main_family
    (kind : ScopeKind) (route : Route) (h : kind.onCompactionClient = true) :
    ((transportSend kind route .json true false).recorded.map (·.family)) = some .absent := by
  cases kind <;> simp_all [ScopeKind.onCompactionClient, transportSend, recordedFamily]

theorem an_unparseable_body_fails_closed_too (kind : ScopeKind) (route : Route)
    (mainFamily compactionFamily : Bool) :
    transportSend kind route .unparseable mainFamily compactionFamily =
      { recorded := none, issued := false, refusedAt := some .decodeBody } := rfl

/-! ## The durable sink -/

/-- What a capture key already names when a request is delivered to the
durable sink. The transport route is part of the canonical capture fact, so the
same body sent to another route is another request. -/
inductive SinkPrior where
  | unbound
  | sameRequest
  | otherRoute
  | otherBody
  deriving DecidableEq, Repr

def deliveredRequest : CanonicalRequest := ⟨0⟩

def SinkPrior.binding : SinkPrior → Option CanonicalRequest
  | .unbound => none
  | .sameRequest => some deliveredRequest
  | .otherRoute => some ⟨1⟩
  | .otherBody => some ⟨2⟩

/-- Why the sink refused a delivery. -/
inductive SinkRefusal where
  | integrityViolation
  | missingBlock
  deriving DecidableEq, Repr

structure SinkDelivery where
  refusal : Option SinkRefusal
  bound : Bool
  blocksWritten : Bool
  redeliveryRefusal : Option SinkRefusal
  boundAfterRedelivery : Bool
  unrelatedDurable : Bool
  deriving DecidableEq, Repr

def SinkDelivery.refusalOf : CaptureOutcome → Option SinkRefusal
  | .rejected => some .integrityViolation
  | _ => none

/-- Deliver `deliveredRequest` at `key`, then deliver it again through a newly
opened sink, then capture an unrelated request at another key. A fresh binding
references every block its request is built from; when one of those blocks was
deleted out from under it the write fails closed and binds nothing, every time
it is retried, while unrelated captures still bind. A refused write rolls back,
so only a fresh binding writes blocks. -/
def sinkDeliver (key : CaptureKey) (prior : SinkPrior) (blockDeleted : Bool) : SinkDelivery :=
  let sc : Scenario := { key, request := deliveredRequest, priorBinding := prior.binding }
  let blocked := blockDeleted && prior.binding.isNone
  let post := if blocked then sc.store else sc.postStore
  let redelivered := if blocked then post else (capture post key deliveredRequest).2
  let unrelated := { key with turnIndex := key.turnIndex + 1 }
  { refusal := if blocked then some .missingBlock else SinkDelivery.refusalOf sc.outcome
  , bound := (post key).isSome
  , blocksWritten := !blocked && sc.outcome == .fresh
  , redeliveryRefusal :=
      if blocked then some .missingBlock
      else SinkDelivery.refusalOf (capture post key deliveredRequest).1
  , boundAfterRedelivery := (redelivered key).isSome
  , unrelatedDurable := (capture redelivered unrelated ⟨3⟩).1.durable }

def sinkKey : CaptureKey := ⟨0, 0, 0, 0, 0⟩

theorem re_delivering_a_capture_is_idempotent :
    (sinkDeliver sinkKey .sameRequest false).refusal = none ∧
      (sinkDeliver sinkKey .sameRequest false).blocksWritten = false := by
  decide

theorem same_capture_key_cannot_rebind_its_transport_route :
    (sinkDeliver sinkKey .otherRoute false).refusal = some .integrityViolation ∧
      (sinkDeliver sinkKey .otherRoute false).redeliveryRefusal = some .integrityViolation := by
  decide

theorem deleted_blocks_never_publish_dangling_references :
    sinkDeliver sinkKey .unbound true =
      { refusal := some .missingBlock, bound := false, blocksWritten := false
      , redeliveryRefusal := some .missingBlock, boundAfterRedelivery := false
      , unrelatedDurable := true } := by
  decide

/-! ## Reading a stored capture back -/

/-- Why a stored capture did not decode. A store that cannot be read is an
operational failure; every other failure means the stored references do not
resolve to their pinned content, and the read fails closed. -/
inductive DecodeFailure where
  | storeRead
  | unverified
  deriving DecidableEq, Repr

def decodeStored (readable : Bool) (store : ArtifactStore) (fuel ref witness : Nat) :
    Except DecodeFailure CanonicalRequest :=
  if readable then
    match resolveRequest store fuel ref witness with
    | some request => .ok request
    | none => .error .unverified
  else .error .storeRead

theorem an_unreadable_store_is_a_store_failure (store : ArtifactStore) (fuel ref witness : Nat) :
    decodeStored false store fuel ref witness = .error .storeRead := rfl

theorem base_resolution_distinguishes_store_reads_from_missing_bases
    (store : ArtifactStore) (fuel ref witness : Nat)
    (h : resolveRequest store fuel ref witness = none) :
    decodeStored true store fuel ref witness = .error .unverified := by
  simp [decodeStored, h]

theorem an_issued_send_was_recorded (kind : ScopeKind) (route : Route) (body : Body)
    (mainFamily compactionFamily persistTimedOut : Bool) :
    (transportSend kind route body mainFamily compactionFamily persistTimedOut).issued = true →
      (transportSend kind route body mainFamily compactionFamily persistTimedOut).recorded.isSome := by
  cases body <;> cases persistTimedOut <;> simp [transportSend]

end RenderedCapture
