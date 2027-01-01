import Proofs.Shared.ReceiptStubIds
import Proofs.Shared.ToolResultText
import Proofs.Session.PromptAssembly.ToolCallIdentity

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
4. Anchor IDs follow `PromptAssembly.ToolCallIdentity.project` and are validated
   by `Shared.ReceiptStubIds.validReceiptId`, and `eligible` rejects tool names
   containing `{`, guaranteeing every emitted receipt contains no `{` and
   therefore passes through `ToolResultText.wire` verbatim
   (`receipt_survives_tool_result_text`).
-/

/-- Decision: minimum UTF-8 byte length of a read-only tool result before
forward deduplication replaces a later duplicate with a compact receipt.
Chosen above the typical ~120-byte receipt length so small outputs stay inline
verbatim without churn. -/
def minDedupBytes : Nat := 200

/-- Wire-visible anchor ID derived from `PromptAssembly.ToolCallIdentity.project`:
Responses wires address tool results by `call_id` (falling back to `nativeId`
only when `call_id` is absent), while Claude/Chat wires address them by
`nativeId`. An explicit empty `call_id` stays empty so
`Shared.ReceiptStubIds.validReceiptId` rejects it rather than anchoring on a
`nativeId` absent from the Responses wire. -/
def anchorId (responses : Bool) (identity : PromptAssembly.ToolCallIdentity.Identity) : String :=
  let projected := PromptAssembly.ToolCallIdentity.project responses identity
  if responses then
    projected.callId.getD projected.nativeId
  else
    projected.nativeId

theorem anchorId_non_responses (identity : PromptAssembly.ToolCallIdentity.Identity) :
    anchorId false identity = identity.nativeId := rfl

theorem anchorId_responses_prefers_call_id (native call : String) :
    anchorId true ⟨native, some call⟩ = call := rfl

theorem anchorId_responses_falls_back_on_none (native : String) :
    anchorId true ⟨native, none⟩ = native := rfl

theorem anchorId_responses_empty_call_id_invalid (native : String) :
    Shared.ReceiptStubIds.validReceiptId (anchorId true ⟨native, some ""⟩) = false := rfl

/-- A tool-result observation in live post-compaction, post-prune context order.
Every field is directly observable from the rendered `Message` rows and tool
registry, with anchor validity decided by `Shared.ReceiptStubIds.validReceiptId`. -/
structure Observation where
  callId : String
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
  "[unchanged from earlier " ++ tool ++ " call " ++ earlierCallId ++
    "; original_bytes=" ++ toString originalBytes ++
    "; reuse that output or re-run " ++ tool ++ " if needed]"

private theorem allowed_receipt_id_char_ne_open_brace (c : Char)
    (h : Shared.ReceiptStubIds.isAllowedReceiptIdChar c = true) : c ≠ '{' := by
  intro heq
  subst heq
  simp [Shared.ReceiptStubIds.isAllowedReceiptIdChar] at h

private theorem digit_chars_no_open_brace (n : Nat) :
    ∀ c ∈ (toString n).toList, c ≠ '{' := by
  intro c hc heq
  subst heq
  have hmem : '{' ∈ (Nat.toDigits 10 n) := by
    simpa [toString, Nat.repr] using hc
  have hdig : ∀ cs, cs = Nat.toDigits 10 n → '{' ∉ cs := by
    intro cs hcs
    subst hcs
    unfold Nat.toDigits
    have hgo : ∀ fuel m acc, '{' ∉ acc → '{' ∉ Nat.toDigitsCore 10 fuel m acc := by
      intro fuel
      induction fuel with
      | zero => intro m acc hacc; exact hacc
      | succ f ih =>
        intro m acc hacc
        unfold Nat.toDigitsCore
        have hd : Nat.digitChar (m % 10) ≠ '{' := by
          have hlt : m % 10 < 10 := Nat.mod_lt m (by decide)
          have hcases : m % 10 = 0 ∨ m % 10 = 1 ∨ m % 10 = 2 ∨ m % 10 = 3 ∨ m % 10 = 4 ∨
              m % 10 = 5 ∨ m % 10 = 6 ∨ m % 10 = 7 ∨ m % 10 = 8 ∨ m % 10 = 9 := by omega
          rcases hcases with h | h | h | h | h | h | h | h | h | h <;> simp [h, Nat.digitChar]
        dsimp only
        split
        · intro hmem'
          rcases List.mem_cons.mp hmem' with heq' | htail
          · exact hd heq'.symm
          · exact hacc htail
        · exact ih (m / 10) (Nat.digitChar (m % 10) :: acc) (by
            intro hmem'
            rcases List.mem_cons.mp hmem' with heq' | htail
            · exact hd heq'.symm
            · exact hacc htail)
    exact hgo (n + 1) n [] (by simp)
  exact hdig _ rfl hmem

private theorem valid_receipt_id_no_open_brace (id : String)
    (hvalid : Shared.ReceiptStubIds.validReceiptId id = true) :
    ∀ c ∈ id.toList, c ≠ '{' := by
  unfold Shared.ReceiptStubIds.validReceiptId at hvalid
  simp only [Bool.and_eq_true, List.all_eq_true] at hvalid
  intro c hc
  exact allowed_receipt_id_char_ne_open_brace c (hvalid.2 c hc)

private theorem receipt_no_open_brace (tool earlierCallId : String) (originalBytes : Nat)
    (htool : ∀ c ∈ tool.toList, c ≠ '{')
    (hvalid : Shared.ReceiptStubIds.validReceiptId earlierCallId = true) :
    ((receipt tool earlierCallId originalBytes).toList.any (· == '{')) = false := by
  have hno : ∀ c ∈ (receipt tool earlierCallId originalBytes).toList, c ≠ '{' := by
    intro c hc
    have hcid := valid_receipt_id_no_open_brace earlierCallId hvalid
    have hnum := digit_chars_no_open_brace originalBytes
    have hlit1 : ∀ x ∈ "[unchanged from earlier ".toList, x ≠ '{' := by decide
    have hlit2 : ∀ x ∈ " call ".toList, x ≠ '{' := by decide
    have hlit3 : ∀ x ∈ "; original_bytes=".toList, x ≠ '{' := by decide
    have hlit4 : ∀ x ∈ "; reuse that output or re-run ".toList, x ≠ '{' := by decide
    have hlit5 : ∀ x ∈ " if needed]".toList, x ≠ '{' := by decide
    have hexpand : (receipt tool earlierCallId originalBytes).toList =
        "[unchanged from earlier ".toList ++ tool.toList ++ " call ".toList ++
          earlierCallId.toList ++ "; original_bytes=".toList ++
          (toString originalBytes).toList ++
          "; reuse that output or re-run ".toList ++ tool.toList ++
          " if needed]".toList := by
      simp only [receipt, String.toList, String.data_append, List.append_assoc]
    rw [hexpand] at hc
    simp only [List.mem_append] at hc
    rcases hc with (((((((h | h) | h) | h) | h) | h) | h) | h) | h
    · exact hlit1 c h
    · exact htool c h
    · exact hlit2 c h
    · exact hcid c h
    · exact hlit3 c h
    · exact hnum c h
    · exact hlit4 c h
    · exact htool c h
    · exact hlit5 c h
  cases h : (receipt tool earlierCallId originalBytes).toList.any (· == '{') with
  | false => rfl
  | true =>
    obtain ⟨c, hc, heq⟩ := List.any_eq_true.mp h
    exact absurd (beq_iff_eq.mp heq) (hno c hc)

/-- Whether an observation may anchor or be replaced by forward dedup. -/
def eligible (obs : Observation) : Bool :=
  obs.isRead && !obs.hasAttachments && !obs.isStubbed &&
    !obs.tool.toList.any (· == '{') &&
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
      if Shared.ReceiptStubIds.validReceiptId obs.callId then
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
observations. The earliest eligible observation whose wire anchor ID passes
`Shared.ReceiptStubIds.validReceiptId` in each write epoch stays verbatim;
later identical eligible observations in the same epoch become compact receipts
when strictly shorter. -/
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
      Shared.ReceiptStubIds.validReceiptId anchor.callId = true ∧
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
      Shared.ReceiptStubIds.validReceiptId anchor.callId = true ∧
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
eligible observation `j < i` whose anchor ID passes
`Shared.ReceiptStubIds.validReceiptId`, with identical `(tool, args, body)`,
and whose output is verbatim in `dedup history` (never dangling). -/
theorem receipt_anchor_soundness (history : List Observation) (i : Nat)
    (obs : Observation) (out : String)
    (hobs : history[i]? = some obs)
    (hout : (dedup history)[i]? = some out)
    (hne : out ≠ obs.body) :
    ∃ j < i, ∃ anchor,
      history[j]? = some anchor ∧
      (dedup history)[j]? = some anchor.body ∧
      eligible anchor = true ∧
      Shared.ReceiptStubIds.validReceiptId anchor.callId = true ∧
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

/-- Knitting theorem with `Shared.ReceiptStubIds` and `Shared.ToolResultText`:
every receipt emitted by `dedup` contains no `{` (guaranteed by `eligible`
forbidding `{` in `obs.tool` and `Shared.ReceiptStubIds.validReceiptId` on the
anchor ID) and is therefore sent verbatim (`ToolResultText.Wire.asIs`) by
`tool_result_text`. -/
theorem receipt_survives_tool_result_text (history : List Observation) (i : Nat)
    (obs : Observation) (out : String)
    (hobs : history[i]? = some obs)
    (hout : (dedup history)[i]? = some out)
    (hne : out ≠ obs.body) :
    (out.toList.any (· == '{')) = false ∧
      ∀ oneJsonContainer,
        ToolResultText.wire .one (out.toList.any (· == '{')) oneJsonContainer = .asIs := by
  obtain ⟨_, _, anchor, _, _, helig, hvalid, hatool, _, _, houtEq⟩ :=
    receipt_anchor_soundness history i obs out hobs hout hne
  have hnoBraceAnchor : anchor.tool.toList.any (· == '{') = false := by
    unfold eligible at helig
    simp only [Bool.and_eq_true, Bool.not_eq_true'] at helig
    exact helig.1.2
  have htool : ∀ c ∈ obs.tool.toList, c ≠ '{' := by
    rw [← hatool]
    intro c hc heq
    have hany : anchor.tool.toList.any (· == '{') = true :=
      List.any_eq_true.mpr ⟨c, hc, beq_iff_eq.mpr heq⟩
    rw [hnoBraceAnchor] at hany
    cases hany
  have hany : (out.toList.any (· == '{')) = false := by
    rw [houtEq]
    exact receipt_no_open_brace obs.tool anchor.callId obs.body.utf8ByteSize htool hvalid
  exact ⟨hany, fun oneJsonContainer => by
    rw [hany]
    exact ToolResultText.text_without_braces_is_never_touched .one oneJsonContainer⟩

structure CaseObservation where
  nativeId : String
  callId : Option String
  tool : String
  args : String
  body : String
  isRead : Bool
  hasAttachments : Bool
  isStubbed : Bool
  deriving DecidableEq, Repr

def CaseObservation.toObservation (responses : Bool) (obs : CaseObservation) : Observation :=
  { callId := anchorId responses ⟨obs.nativeId, obs.callId⟩
    tool := obs.tool
    args := obs.args
    body := obs.body
    isRead := obs.isRead
    hasAttachments := obs.hasAttachments
    isStubbed := obs.isStubbed }

structure DedupCase where
  name : String
  responses : Bool
  history : List CaseObservation
  appendSuffix : List CaseObservation
  deriving Repr

private def repeatChar (c : Char) (n : Nat) : String :=
  String.mk (List.replicate n c)

private def readObs (callId tool args body : String) : CaseObservation :=
  { nativeId := callId
    callId := some callId
    tool
    args
    body
    isRead := true
    hasAttachments := false
    isStubbed := false }

private def writeObs (callId tool args body : String) : CaseObservation :=
  { nativeId := callId
    callId := some callId
    tool
    args
    body
    isRead := false
    hasAttachments := false
    isStubbed := false }

def cases : List DedupCase :=
  let body200 := repeatChar 'x' minDedupBytes
  let body199 := repeatChar 'x' (minDedupBytes - 1)
  let multibyte200 := repeatChar 'é' 100
  let validLongId := repeatChar 'i' 120
  let overMaxId := repeatChar 'i' (Shared.ReceiptStubIds.maxReceiptIdBytes + 1)
  let stubBody :=
    "[tool: read, call_id: call_1, session_id: " ++ repeatChar 's' 50 ++
      ", request_id: " ++ repeatChar 'r' 50 ++
      ", 900 bytes, pruned for context — full output: sessions {\"argv\":[\"transcript\"]}]"
  [ { name := "empty_history"
      responses := true
      history := []
      appendSuffix := [readObs "call_1" "read" "{\"path\":\"a.rs\"}" body200] }
  , { name := "duplicate_read_replaced_with_earliest_anchor"
      responses := true
      history := [readObs "call_1" "read" "{\"path\":\"a.rs\"}" body200]
      appendSuffix := [readObs "call_2" "read" "{\"path\":\"a.rs\"}" body200] }
  , { name := "three_reads_all_point_to_earliest_anchor"
      responses := true
      history :=
        [ readObs "call_1" "read" "{\"path\":\"a.rs\"}" body200
        , readObs "call_2" "read" "{\"path\":\"a.rs\"}" body200 ]
      appendSuffix := [readObs "call_3" "read" "{\"path\":\"a.rs\"}" body200] }
  , { name := "write_epoch_blocks_cross_write_dedup"
      responses := true
      history :=
        [ readObs "call_1" "read" "{\"path\":\"a.rs\"}" body200
        , writeObs "call_2" "edit" "{\"path\":\"a.rs\"}" "ok" ]
      appendSuffix := [readObs "call_3" "read" "{\"path\":\"a.rs\"}" body200] }
  , { name := "multiple_epochs_anchor_resets_to_latest_epoch"
      responses := true
      history :=
        [ readObs "call_1" "read" "{\"path\":\"a.rs\"}" body200
        , writeObs "call_w" "edit" "{\"path\":\"a.rs\"}" "ok"
        , readObs "call_2" "read" "{\"path\":\"a.rs\"}" body200 ]
      appendSuffix := [readObs "call_3" "read" "{\"path\":\"a.rs\"}" body200] }
  , { name := "changed_body_not_deduped"
      responses := true
      history := [readObs "call_1" "read" "{\"path\":\"a.rs\"}" body200]
      appendSuffix := [readObs "call_2" "read" "{\"path\":\"a.rs\"}" (repeatChar 'y' minDedupBytes)] }
  , { name := "changed_args_not_deduped"
      responses := true
      history := [readObs "call_1" "read" "{\"path\":\"a.rs\"}" body200]
      appendSuffix := [readObs "call_2" "read" "{\"path\":\"b.rs\"}" body200] }
  , { name := "below_min_bytes_not_deduped"
      responses := true
      history := [readObs "call_1" "read" "{\"path\":\"a.rs\"}" body199]
      appendSuffix := [readObs "call_2" "read" "{\"path\":\"a.rs\"}" body199] }
  , { name := "multibyte_200_bytes_deduped"
      responses := true
      history := [readObs "call_1" "read" "{\"path\":\"a.rs\"}" multibyte200]
      appendSuffix := [readObs "call_2" "read" "{\"path\":\"a.rs\"}" multibyte200] }
  , { name := "stubbed_prefix_never_anchors_later_stub_renders_verbatim"
      responses := true
      history := [{ readObs "call_1" "read" "{\"path\":\"a.rs\"}" stubBody with isStubbed := true }]
      appendSuffix := [{ readObs "call_2" "read" "{\"path\":\"a.rs\"}" stubBody with isStubbed := true }] }
  , { name := "invalid_anchor_id_never_anchors"
      responses := true
      history := [readObs "bad id" "read" "{\"path\":\"a.rs\"}" body200]
      appendSuffix := [readObs "call_2" "read" "{\"path\":\"a.rs\"}" body200] }
  , { name := "over_128_byte_anchor_id_never_anchors"
      responses := true
      history := [readObs overMaxId "read" "{\"path\":\"a.rs\"}" body200]
      appendSuffix := [readObs "call_2" "read" "{\"path\":\"a.rs\"}" body200] }
  , { name := "attachment_prefix_never_anchors"
      responses := true
      history := [{ readObs "call_1" "read" "{\"path\":\"a.rs\"}" body200 with hasAttachments := true }]
      appendSuffix := [readObs "call_2" "read" "{\"path\":\"a.rs\"}" body200] }
  , { name := "attachment_tail_never_deduped"
      responses := true
      history := [readObs "call_1" "read" "{\"path\":\"a.rs\"}" body200]
      appendSuffix := [{ readObs "call_2" "read" "{\"path\":\"a.rs\"}" body200 with hasAttachments := true }] }
  , { name := "no_expansion_floor_keeps_body_when_receipt_not_shorter"
      responses := true
      history := [readObs validLongId "read" "{\"path\":\"a.rs\"}" body200]
      appendSuffix := [readObs "call_2" "read" "{\"path\":\"a.rs\"}" body200] }
  , { name := "same_turn_write_barrier_separates_reads"
      responses := true
      history := []
      appendSuffix :=
        [ readObs "call_1" "read" "{\"path\":\"a.rs\"}" body200
        , writeObs "call_w" "edit" "{\"path\":\"a.rs\"}" "ok"
        , readObs "call_2" "read" "{\"path\":\"a.rs\"}" body200 ] }
  , { name := "non_read_duplicate_never_deduped"
      responses := true
      history := [writeObs "call_1" "bash" "{\"command\":\"ls\"}" body200]
      appendSuffix := [writeObs "call_2" "bash" "{\"command\":\"ls\"}" body200] }
  , { name := "responses_distinct_native_and_call_id_anchors_on_call_id"
      responses := true
      history := [{ readObs "fc_1" "read" "{\"path\":\"a.rs\"}" body200 with callId := some "call_1" }]
      appendSuffix := [{ readObs "fc_2" "read" "{\"path\":\"a.rs\"}" body200 with callId := some "call_2" }] }
  , { name := "claude_distinct_native_and_call_id_anchors_on_native_id"
      responses := false
      history := [{ readObs "fc_1" "read" "{\"path\":\"a.rs\"}" body200 with callId := some "call_1" }]
      appendSuffix := [{ readObs "fc_2" "read" "{\"path\":\"a.rs\"}" body200 with callId := some "call_2" }] }
  , { name := "responses_absent_call_id_falls_back_to_native_id"
      responses := true
      history := [{ readObs "fc_1" "read" "{\"path\":\"a.rs\"}" body200 with callId := none }]
      appendSuffix := [{ readObs "fc_2" "read" "{\"path\":\"a.rs\"}" body200 with callId := none }] }
  , { name := "responses_empty_call_id_never_anchors_on_native_id"
      responses := true
      history := [{ readObs "fc_1" "read" "{\"path\":\"a.rs\"}" body200 with callId := some "" }]
      appendSuffix := [{ readObs "fc_2" "read" "{\"path\":\"a.rs\"}" body200 with callId := some "call_2" }] }
  , { name := "tool_name_with_open_brace_never_deduped"
      responses := true
      history := [readObs "call_1" "read{raw}" "{\"path\":\"a.rs\"}" body200]
      appendSuffix := [readObs "call_2" "read{raw}" "{\"path\":\"a.rs\"}" body200] } ]

end PromptAssembly.TailDedup
