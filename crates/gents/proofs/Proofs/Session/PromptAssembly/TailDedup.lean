namespace PromptAssembly.TailDedup

/-!
Deterministic, prefix-preserving forward deduplication of read-only tool
results (`dedup`/`cases`).

Applied as a pure provider-view projection over the live post-compaction,
post-prune message list (`assemble_chat_history`) so that:
1. Canonical full outputs remain intact in storage (`DefraDB`), `history`,
   `new_messages`, and `ProviderContextReduction` checkpoints.
2. Appending new turns or resuming a follow-up request over the same stored
   history extends the previously rendered prefix byte-for-byte
   (`dedup_append_extends_prefix`), keeping warm prompt/KV caches hot across
   both intra-request turns and cross-request follow-ups.
3. If compaction or cold-cache pruning later drops or stubs an earlier anchor,
   a subsequent identical read in the retained suffix automatically renders in
   full as the new anchor (`receipt_anchor_soundness`), so no receipt can ever
   dangle after compaction or pruning.
-/

/-- Decision: minimum UTF-8 byte length of a read-only tool result before
forward deduplication replaces a later duplicate with a compact receipt.
Chosen above the typical ~120-byte receipt length so small outputs stay inline
verbatim without churn. -/
def minDedupBytes : Nat := 200

/-- A tool-result observation in live post-compaction, post-prune context order.
Every field is directly observable from the rendered `Message` rows and tool
registry, with no unobservable runtime state. -/
structure Observation where
  callId : String
  validAnchorId : Bool
  tool : String
  args : String
  body : String
  isRead : Bool
  hasAttachments : Bool
  isStubbed : Bool
  deriving DecidableEq, Repr

/-- Compact model-facing receipt emitted when a later duplicate read in the
same write epoch is replaced. -/
def receipt (tool earlierCallId : String) (originalBytes : Nat) : String :=
  s!"[unchanged from earlier {tool} call {earlierCallId}; original_bytes={originalBytes}; reuse that output or re-run {tool} if needed]"

/-- Whether an observation may anchor or be replaced by forward dedup. -/
def eligible (obs : Observation) : Bool :=
  obs.isRead && !obs.hasAttachments && !obs.isStubbed &&
    obs.body.utf8ByteSize ≥ minDedupBytes

private structure SeenEntry where
  epoch : Nat
  tool : String
  args : String
  body : String
  callId : String
  index : Nat
  deriving DecidableEq, Repr

private def lookupSeen (seen : List SeenEntry) (epoch : Nat)
    (tool args body : String) : Option SeenEntry :=
  seen.find? fun entry =>
    entry.epoch == epoch && entry.tool == tool && entry.args == args && entry.body == body

private def step (idx epoch : Nat) (seen : List SeenEntry)
    (obs : Observation) : Nat × List SeenEntry × String :=
  if !obs.isRead then
    (epoch + 1, seen, obs.body)
  else if !eligible obs then
    (epoch, seen, obs.body)
  else
    match lookupSeen seen epoch obs.tool obs.args obs.body with
    | some earlier =>
      let stub := receipt obs.tool earlier.callId obs.body.utf8ByteSize
      if stub.utf8ByteSize < obs.body.utf8ByteSize then
        (epoch, seen, stub)
      else
        (epoch, seen, obs.body)
    | none =>
      if obs.validAnchorId then
        let entry : SeenEntry :=
          { epoch, tool := obs.tool, args := obs.args, body := obs.body,
            callId := obs.callId, index := idx }
        (epoch, seen ++ [entry], obs.body)
      else
        (epoch, seen, obs.body)

private def dedupGo (idx epoch : Nat) (seen : List SeenEntry) :
    List Observation → List String
  | [] => []
  | obs :: rest =>
    let (epoch', seen', out) := step idx epoch seen obs
    out :: dedupGo (idx + 1) epoch' seen' rest

/-- Pure forward deduplication over live post-compaction, post-prune
observations. The earliest eligible observation with a valid wire anchor ID in
each write epoch stays verbatim; later identical eligible observations in the
same epoch become compact receipts when strictly shorter. -/
def dedup (history : List Observation) : List String :=
  dedupGo 0 0 [] history

private theorem step_no_expansion (idx epoch : Nat) (seen : List SeenEntry)
    (obs : Observation) :
    (step idx epoch seen obs).2.2.utf8ByteSize ≤ obs.body.utf8ByteSize := by
  unfold step
  split
  · exact Nat.le_refl _
  · split
    · exact Nat.le_refl _
    · cases hlook : lookupSeen seen epoch obs.tool obs.args obs.body with
      | none =>
        simp only [hlook]
        split <;> exact Nat.le_refl _
      | some earlier =>
        simp only [hlook]
        by_cases hlt : (receipt obs.tool earlier.callId obs.body.utf8ByteSize).utf8ByteSize <
            obs.body.utf8ByteSize
        · simp [hlt, Nat.le_of_lt]
        · simp [hlt]

private theorem step_ineligible_unchanged (idx epoch : Nat) (seen : List SeenEntry)
    (obs : Observation) (h : eligible obs = false) :
    (step idx epoch seen obs).2.2 = obs.body := by
  unfold step
  split
  · rfl
  · simp [h]

private theorem dedupGo_length (idx epoch : Nat) (seen : List SeenEntry)
    (history : List Observation) :
    (dedupGo idx epoch seen history).length = history.length := by
  induction history generalizing idx epoch seen with
  | nil => rfl
  | cons obs rest ih =>
    simp [dedupGo, ih]

theorem dedup_length (history : List Observation) :
    (dedup history).length = history.length :=
  dedupGo_length 0 0 [] history

private theorem dedupGo_append_take (idx epoch : Nat) (seen : List SeenEntry)
    (h1 h2 : List Observation) :
    (dedupGo idx epoch seen (h1 ++ h2)).take h1.length = dedupGo idx epoch seen h1 := by
  induction h1 generalizing idx epoch seen with
  | nil => rfl
  | cons obs rest ih =>
    simp only [List.cons_append, dedupGo, List.length_cons, List.take_succ_cons]
    congr 1
    exact ih (idx + 1) _ _

/-- Append-only prefix stability: appending new turns `h2` after `h1` leaves
every rendered output in `h1` byte-for-byte identical, preserving warm prompt
caches across intra-request turns and cross-request replays. -/
theorem dedup_append_extends_prefix (h1 h2 : List Observation) :
    (dedup (h1 ++ h2)).take h1.length = dedup h1 :=
  dedupGo_append_take 0 0 [] h1 h2

private theorem dedupGo_no_expansion (idx epoch : Nat) (seen : List SeenEntry)
    (history : List Observation) (i : Nat) (out : String) (obs : Observation)
    (hout : (dedupGo idx epoch seen history)[i]? = some out)
    (hobs : history[i]? = some obs) :
    out.utf8ByteSize ≤ obs.body.utf8ByteSize := by
  induction history generalizing idx epoch seen i with
  | nil => cases hobs
  | cons head rest ih =>
    cases i with
    | zero =>
      simp only [dedupGo, List.getElem?_cons_zero, Option.some.injEq] at hout hobs
      subst hobs
      subst hout
      exact step_no_expansion idx epoch seen head
    | succ j =>
      simp only [dedupGo, List.getElem?_cons_succ] at hout hobs
      exact ih (idx + 1) _ _ j hout hobs

theorem no_expansion (history : List Observation) (i : Nat)
    (out : String) (obs : Observation)
    (hout : (dedup history)[i]? = some out)
    (hobs : history[i]? = some obs) :
    out.utf8ByteSize ≤ obs.body.utf8ByteSize :=
  dedupGo_no_expansion 0 0 [] history i out obs hout hobs

private theorem dedupGo_ineligible_unchanged (idx epoch : Nat) (seen : List SeenEntry)
    (history : List Observation) (i : Nat) (obs : Observation)
    (hobs : history[i]? = some obs) (hinel : eligible obs = false) :
    (dedupGo idx epoch seen history)[i]? = some obs.body := by
  induction history generalizing idx epoch seen i with
  | nil => cases hobs
  | cons head rest ih =>
    cases i with
    | zero =>
      simp only [List.getElem?_cons_zero, Option.some.injEq] at hobs
      subst hobs
      simp only [dedupGo, List.getElem?_cons_zero]
      exact congrArg some (step_ineligible_unchanged idx epoch seen head hinel)
    | succ j =>
      simp only [dedupGo, List.getElem?_cons_succ] at hobs ⊢
      exact ih (idx + 1) _ _ j hobs

theorem ineligible_never_rewritten (history : List Observation) (i : Nat)
    (obs : Observation) (hobs : history[i]? = some obs) (hinel : eligible obs = false) :
    (dedup history)[i]? = some obs.body :=
  dedupGo_ineligible_unchanged 0 0 [] history i obs hobs hinel

/-- Invariant linking every `SeenEntry` to an earlier verbatim anchor in `full`. -/
private def SeenSound (full : List Observation) (fullOut : List String)
    (idx : Nat) (seen : List SeenEntry) : Prop :=
  ∀ e ∈ seen,
    e.index < idx ∧
    ∃ anchor,
      full[e.index]? = some anchor ∧
      fullOut[e.index]? = some anchor.body ∧
      eligible anchor = true ∧
      anchor.validAnchorId = true ∧
      anchor.callId = e.callId ∧
      anchor.tool = e.tool ∧
      anchor.args = e.args ∧
      anchor.body = e.body

private theorem dedupGo_anchor_soundness (full : List Observation) (fullOut : List String)
    (idx epoch : Nat) (seen : List SeenEntry) (rest : List Observation)
    (hsound : SeenSound full fullOut idx seen)
    (halign : ∀ k, rest[k]? = full[idx + k]?)
    (houtAlign : ∀ k, (dedupGo idx epoch seen rest)[k]? = fullOut[idx + k]?)
    (k : Nat) (obs : Observation) (out : String)
    (hobs : rest[k]? = some obs)
    (hout : (dedupGo idx epoch seen rest)[k]? = some out)
    (hne : out ≠ obs.body) :
    ∃ j < idx + k, ∃ anchor,
      full[j]? = some anchor ∧
      fullOut[j]? = some anchor.body ∧
      eligible anchor = true ∧
      anchor.validAnchorId = true ∧
      anchor.tool = obs.tool ∧
      anchor.args = obs.args ∧
      anchor.body = obs.body ∧
      out = receipt obs.tool anchor.callId obs.body.utf8ByteSize := by
  induction rest generalizing idx epoch seen k with
  | nil => cases hobs
  | cons head tail ih =>
    cases k with
    | zero =>
      simp only [List.getElem?_cons_zero, Option.some.injEq] at hobs
      subst hobs
      simp only [dedupGo, List.getElem?_cons_zero, Option.some.injEq] at hout
      subst hout
      unfold step at hne ⊢
      split at hne
      · exact absurd rfl hne
      · split at hne
        · exact absurd rfl hne
        · cases hlook : lookupSeen seen epoch head.tool head.args head.body with
          | none =>
            simp only [hlook] at hne
            split at hne <;> exact absurd rfl hne
          | some earlier =>
            simp only [hlook] at hne ⊢
            by_cases hlt : (receipt head.tool earlier.callId head.body.utf8ByteSize).utf8ByteSize <
                head.body.utf8ByteSize
            · have hlook' : seen.find? (fun entry =>
                  entry.epoch == epoch && entry.tool == head.tool &&
                    entry.args == head.args && entry.body == head.body) = some earlier := hlook
              have hmem : earlier ∈ seen := List.mem_of_find?_eq_some hlook'
              have hpred := List.find?_some hlook'
              simp only [Bool.and_eq_true, beq_iff_eq] at hpred
              obtain ⟨⟨⟨_, htool⟩, hargs⟩, hbody⟩ := hpred
              obtain ⟨hidx, anchor, hfull, hfullOut, helig, hval, hcid, hatool, haargs, habody⟩ :=
                hsound earlier hmem
              refine ⟨earlier.index, by omega, anchor, hfull, hfullOut, helig, hval,
                hatool.trans htool, haargs.trans hargs, habody.trans hbody, ?_⟩
              cases hread : head.isRead <;> cases hel : eligible head <;>
                simp_all [hlt, hcid]
            · simp only [hlt, ↓reduceIte] at hne
              exact absurd rfl hne
    | succ m =>
      simp only [List.getElem?_cons_succ] at hobs
      simp only [dedupGo, List.getElem?_cons_succ] at hout
      have hnextSound : SeenSound full fullOut (idx + 1) (step idx epoch seen head).2.1 := by
        intro e he
        have hstep := step idx epoch seen head
        unfold step at he
        split at he
        · obtain ⟨hidx, restProps⟩ := hsound e he
          exact ⟨by omega, restProps⟩
        · split at he
          · obtain ⟨hidx, restProps⟩ := hsound e he
            exact ⟨by omega, restProps⟩
          · cases hlook : lookupSeen seen epoch head.tool head.args head.body with
            | some earlier =>
              simp only [hlook] at he
              split at he
              · obtain ⟨hidx, restProps⟩ := hsound e he
                exact ⟨by omega, restProps⟩
              · obtain ⟨hidx, restProps⟩ := hsound e he
                exact ⟨by omega, restProps⟩
            | none =>
              simp only [hlook] at he
              split at he
              · next hvalid =>
                simp only [List.mem_append, List.mem_singleton] at he
                rcases he with hold | rfl
                · obtain ⟨hidx, restProps⟩ := hsound e hold
                  exact ⟨by omega, restProps⟩
                · have hheadFull : full[idx]? = some head := by
                    have := halign 0
                    simpa using this.symm
                  have hheadOut : fullOut[idx]? = some head.body := by
                    have h0 := houtAlign 0
                    simp only [Nat.add_zero, dedupGo, List.getElem?_cons_zero] at h0
                    have hstepEq : (step idx epoch seen head).2.2 = head.body := by
                      unfold step
                      cases hread : head.isRead <;> cases helig : eligible head <;>
                        simp [hread, helig, hlook, hvalid]
                    rw [← h0, hstepEq]
                  have helig : eligible head = true := by
                    rename_i _ hneElig
                    cases heq : eligible head
                    · simp [heq] at hneElig
                    · rfl
                  exact ⟨Nat.lt_succ_self idx, head, hheadFull, hheadOut, helig, hvalid, rfl, rfl, rfl, rfl⟩
              · obtain ⟨hidx, restProps⟩ := hsound e he
                exact ⟨by omega, restProps⟩
      have halign' : ∀ k, tail[k]? = full[idx + 1 + k]? := by
        intro j
        have := halign (j + 1)
        simp only [List.getElem?_cons_succ] at this
        simpa [Nat.add_assoc, Nat.add_comm 1 j] using this
      have houtAlign' : ∀ k,
          (dedupGo (idx + 1) (step idx epoch seen head).1 (step idx epoch seen head).2.1 tail)[k]? =
            fullOut[idx + 1 + k]? := by
        intro j
        have := houtAlign (j + 1)
        simp only [dedupGo, List.getElem?_cons_succ] at this
        simpa [Nat.add_assoc, Nat.add_comm 1 j] using this
      have hres := ih (idx + 1) (step idx epoch seen head).1 (step idx epoch seen head).2.1
        hnextSound halign' houtAlign' m hobs hout
      simpa [Nat.add_assoc, Nat.add_comm 1 m] using hres

/-- Receipt soundness: every emitted receipt at index `i` points to an earlier
eligible observation `j < i` with a valid anchor ID, identical `(tool, args,
body)`, and whose output is verbatim in `dedup history` (never dangling). -/
theorem receipt_anchor_soundness (history : List Observation) (i : Nat)
    (obs : Observation) (out : String)
    (hobs : history[i]? = some obs)
    (hout : (dedup history)[i]? = some out)
    (hne : out ≠ obs.body) :
    ∃ j < i, ∃ anchor,
      history[j]? = some anchor ∧
      (dedup history)[j]? = some anchor.body ∧
      eligible anchor = true ∧
      anchor.validAnchorId = true ∧
      anchor.tool = obs.tool ∧
      anchor.args = obs.args ∧
      anchor.body = obs.body ∧
      out = receipt obs.tool anchor.callId obs.body.utf8ByteSize := by
  have hsound0 : SeenSound history (dedup history) 0 [] := by
    intro e he
    cases he
  have hres := dedupGo_anchor_soundness history (dedup history) 0 0 [] history
    hsound0 (fun k => by simp) (fun k => by simp [dedup]) i obs out hobs hout hne
  simpa using hres

structure DedupCase where
  name : String
  history : List Observation
  appendSuffix : List Observation
  deriving Repr

private def repeatChar (c : Char) (n : Nat) : String :=
  String.mk (List.replicate n c)

private def readObs (callId tool args body : String) : Observation :=
  { callId, validAnchorId := true, tool, args, body, isRead := true,
    hasAttachments := false, isStubbed := false }

private def writeObs (callId tool args body : String) : Observation :=
  { callId, validAnchorId := true, tool, args, body, isRead := false,
    hasAttachments := false, isStubbed := false }

def cases : List DedupCase :=
  let body200 := repeatChar 'x' minDedupBytes
  let body199 := repeatChar 'x' (minDedupBytes - 1)
  let multibyte200 := repeatChar 'é' 100
  let longId := repeatChar 'i' 140
  [ { name := "empty_history"
      history := []
      appendSuffix := [readObs "call_1" "read" "{\"path\":\"a.rs\"}" body200] }
  , { name := "duplicate_read_replaced_with_earliest_anchor"
      history := [readObs "call_1" "read" "{\"path\":\"a.rs\"}" body200]
      appendSuffix := [readObs "call_2" "read" "{\"path\":\"a.rs\"}" body200] }
  , { name := "three_reads_all_point_to_earliest_anchor"
      history :=
        [ readObs "call_1" "read" "{\"path\":\"a.rs\"}" body200
        , readObs "call_2" "read" "{\"path\":\"a.rs\"}" body200 ]
      appendSuffix := [readObs "call_3" "read" "{\"path\":\"a.rs\"}" body200] }
  , { name := "write_epoch_blocks_cross_write_dedup"
      history :=
        [ readObs "call_1" "read" "{\"path\":\"a.rs\"}" body200
        , writeObs "call_2" "edit" "{\"path\":\"a.rs\"}" "ok" ]
      appendSuffix := [readObs "call_3" "read" "{\"path\":\"a.rs\"}" body200] }
  , { name := "multiple_epochs_anchor_resets_to_latest_epoch"
      history :=
        [ readObs "call_1" "read" "{\"path\":\"a.rs\"}" body200
        , writeObs "call_w" "edit" "{\"path\":\"a.rs\"}" "ok"
        , readObs "call_2" "read" "{\"path\":\"a.rs\"}" body200 ]
      appendSuffix := [readObs "call_3" "read" "{\"path\":\"a.rs\"}" body200] }
  , { name := "changed_body_not_deduped"
      history := [readObs "call_1" "read" "{\"path\":\"a.rs\"}" body200]
      appendSuffix := [readObs "call_2" "read" "{\"path\":\"a.rs\"}" (repeatChar 'y' minDedupBytes)] }
  , { name := "changed_args_not_deduped"
      history := [readObs "call_1" "read" "{\"path\":\"a.rs\"}" body200]
      appendSuffix := [readObs "call_2" "read" "{\"path\":\"b.rs\"}" body200] }
  , { name := "below_min_bytes_not_deduped"
      history := [readObs "call_1" "read" "{\"path\":\"a.rs\"}" body199]
      appendSuffix := [readObs "call_2" "read" "{\"path\":\"a.rs\"}" body199] }
  , { name := "multibyte_200_bytes_deduped"
      history := [readObs "call_1" "read" "{\"path\":\"a.rs\"}" multibyte200]
      appendSuffix := [readObs "call_2" "read" "{\"path\":\"a.rs\"}" multibyte200] }
  , { name := "stubbed_prefix_never_anchors_later_read_renders_full"
      history := [{ readObs "call_1" "read" "{\"path\":\"a.rs\"}" body200 with isStubbed := true }]
      appendSuffix := [readObs "call_2" "read" "{\"path\":\"a.rs\"}" body200] }
  , { name := "invalid_anchor_id_never_anchors"
      history := [{ readObs "bad id" "read" "{\"path\":\"a.rs\"}" body200 with validAnchorId := false }]
      appendSuffix := [readObs "call_2" "read" "{\"path\":\"a.rs\"}" body200] }
  , { name := "attachment_prefix_never_anchors"
      history := [{ readObs "call_1" "read" "{\"path\":\"a.rs\"}" body200 with hasAttachments := true }]
      appendSuffix := [readObs "call_2" "read" "{\"path\":\"a.rs\"}" body200] }
  , { name := "attachment_tail_never_deduped"
      history := [readObs "call_1" "read" "{\"path\":\"a.rs\"}" body200]
      appendSuffix := [{ readObs "call_2" "read" "{\"path\":\"a.rs\"}" body200 with hasAttachments := true }] }
  , { name := "no_expansion_floor_keeps_body_when_receipt_not_shorter"
      history := [readObs longId "read" "{\"path\":\"a.rs\"}" body200]
      appendSuffix := [readObs "call_2" "read" "{\"path\":\"a.rs\"}" body200] }
  , { name := "same_turn_write_barrier_separates_reads"
      history := []
      appendSuffix :=
        [ readObs "call_1" "read" "{\"path\":\"a.rs\"}" body200
        , writeObs "call_w" "edit" "{\"path\":\"a.rs\"}" "ok"
        , readObs "call_2" "read" "{\"path\":\"a.rs\"}" body200 ] }
  , { name := "non_read_duplicate_never_deduped"
      history := [writeObs "call_1" "bash" "{\"command\":\"ls\"}" body200]
      appendSuffix := [writeObs "call_2" "bash" "{\"command\":\"ls\"}" body200] } ]

end PromptAssembly.TailDedup
