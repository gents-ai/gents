import Proofs.Session.Compaction.Strip
import Proofs.Session.PromptAssembly.Properties

namespace Compaction

open Transcript (MessageRow MessageKind ToolResultKey)
open PromptAssembly (sanitizeGlobal sanitizeTurn dropOrphanedFrom filterCallsBy resolvedIn callsIn
                     withKind UniqueCallIds ProviderValid)

section
variable {sizes : ResultSizes}

theorem stripRow_withKind_assistant (row : MessageRow)
    (callIds : Finset ToolExecution.ToolCallId) :
    stripRow sizes (withKind row (.assistantToolCalls callIds))
      = withKind (stripRow sizes row) (.assistantToolCalls callIds) := rfl

theorem strip_dropOrphanedFrom (l : List MessageRow) :
    ∀ pending,
      strip sizes (dropOrphanedFrom pending l) = dropOrphanedFrom pending (strip sizes l) := by
  induction l with
  | nil => intro _; rfl
  | cons row rest ih =>
      intro pending
      cases hk : row.kind with
      | toolResult callId key =>
          rw [strip_cons,
            PromptAssembly.dropOrphanedFrom_cons_result (stripRow sizes row) (strip sizes rest) pending
              callId (stripKey sizes key) (strip_kind_result row callId key hk),
            PromptAssembly.dropOrphanedFrom_cons_result row rest pending callId key hk]
          by_cases hmem : callId ∈ pending
          · rw [if_pos hmem, if_pos hmem, strip_cons, ih (pending.erase callId)]
          · rw [if_neg hmem, if_neg hmem, ih pending]
      | assistantToolCalls callIds =>
          rw [strip_cons,
            PromptAssembly.dropOrphanedFrom_cons_assistant (stripRow sizes row) (strip sizes rest) pending
              callIds (strip_kind_assistant row callIds hk),
            PromptAssembly.dropOrphanedFrom_cons_assistant row rest pending callIds hk,
            strip_cons, ih callIds]
      | ordinary =>
          rw [strip_cons,
            PromptAssembly.dropOrphanedFrom_cons_ordinary (stripRow sizes row) (strip sizes rest) pending
              (strip_kind_ordinary row hk),
            PromptAssembly.dropOrphanedFrom_cons_ordinary row rest pending hk,
            strip_cons, ih ∅]

theorem strip_filterCallsBy (l : List MessageRow) :
    ∀ resolved, strip sizes (filterCallsBy resolved l) = filterCallsBy resolved (strip sizes l) := by
  induction l with
  | nil => intro _; rfl
  | cons row rest ih =>
      intro resolved
      cases hk : row.kind with
      | assistantToolCalls callIds =>
          rw [strip_cons,
            PromptAssembly.filterCallsBy_cons_assistant (stripRow sizes row) (strip sizes rest) resolved
              callIds (strip_kind_assistant row callIds hk),
            PromptAssembly.filterCallsBy_cons_assistant row rest resolved callIds hk]
          by_cases hempty : callIds ∩ resolved = ∅
          · rw [if_pos hempty, if_pos hempty, ih resolved]
          · rw [if_neg hempty, if_neg hempty, strip_cons, ih resolved,
              stripRow_withKind_assistant]
      | toolResult callId key =>
          rw [strip_cons,
            PromptAssembly.filterCallsBy_cons_result (stripRow sizes row) (strip sizes rest) resolved
              callId (stripKey sizes key) (strip_kind_result row callId key hk),
            PromptAssembly.filterCallsBy_cons_result row rest resolved callId key hk,
            strip_cons, ih resolved]
      | ordinary =>
          rw [strip_cons,
            PromptAssembly.filterCallsBy_cons_ordinary (stripRow sizes row) (strip sizes rest) resolved
              (strip_kind_ordinary row hk),
            PromptAssembly.filterCallsBy_cons_ordinary row rest resolved hk,
            strip_cons, ih resolved]

theorem strip_sanitize_commute (msgs : List MessageRow) :
    strip sizes (sanitizeGlobal msgs) = sanitizeGlobal (strip sizes msgs) := by
  have hres : resolvedIn (dropOrphanedFrom ∅ (strip sizes msgs))
      = resolvedIn (dropOrphanedFrom ∅ msgs) := by
    rw [← strip_dropOrphanedFrom, resolvedIn_strip]
  unfold PromptAssembly.sanitizeGlobal PromptAssembly.dropUnpairedCalls
    PromptAssembly.dropOrphanedResults
  rw [strip_filterCallsBy, strip_dropOrphanedFrom, hres]

def providerViewGlobal (sizes : ResultSizes) (msgs : List MessageRow) : List MessageRow :=
  sanitizeGlobal (strip sizes msgs)

def providerViewTurn (sizes : ResultSizes) (msgs : List MessageRow) : List MessageRow :=
  sanitizeTurn (strip sizes msgs)

/-- What a provider view reports of its stubbing: the figures of the results the
view keeps. Decision: a result the sanitizer drops (an orphan, or one whose
call was dropped) is not dispatched, so its stub is not reported even though
stripping replaced it. Stripping never changes call ids, so the results kept
are those of `sanitizeTurn msgs`. -/
def providerViewFigures (sizes : ResultSizes) (msgs : List MessageRow) : StubbingFigures :=
  stripFigures sizes (sanitizeTurn msgs)

theorem providerViewTurn_eq_providerViewGlobal {msgs : List MessageRow}
    (huniq : UniqueCallIds msgs) : providerViewTurn sizes msgs = providerViewGlobal sizes msgs :=
  PromptAssembly.sanitizeTurn_eq_sanitizeGlobal (strip_preserves_uniqueCallIds huniq)

theorem providerViewGlobal_sound {msgs : List MessageRow} (huniq : UniqueCallIds msgs) :
    ProviderValid (providerViewGlobal sizes msgs) :=
  PromptAssembly.sanitizeGlobal_sound (strip_preserves_uniqueCallIds huniq)

theorem providerViewTurn_sound {msgs : List MessageRow} (huniq : UniqueCallIds msgs) :
    ProviderValid (providerViewTurn sizes msgs) := by
  rw [providerViewTurn_eq_providerViewGlobal huniq]
  exact providerViewGlobal_sound huniq

theorem providerViewGlobal_idempotent {msgs : List MessageRow} (huniq : UniqueCallIds msgs) :
    providerViewGlobal sizes (providerViewGlobal sizes msgs) = providerViewGlobal sizes msgs := by
  unfold providerViewGlobal
  rw [strip_sanitize_commute, strip_idempotent]
  exact PromptAssembly.sanitizeGlobal_idempotent (strip_preserves_uniqueCallIds huniq)

theorem providerViewGlobal_nonempty_announcements (msgs : List MessageRow) :
    PromptAssembly.NonemptyAnnouncements (providerViewGlobal sizes msgs) :=
  PromptAssembly.nonemptyAnnouncements_sanitize _

theorem strip_providerView (msgs : List MessageRow) :
    strip sizes (providerViewGlobal sizes msgs) = providerViewGlobal sizes msgs := by
  unfold providerViewGlobal
  rw [strip_sanitize_commute, strip_idempotent]

end

/-! ## Call keys scoped to their turn

A result closes an announcement only inside its own turn, so a key reused by a
later turn is resolved there and nowhere else. -/

inductive ProviderViewStep where
  | calls (callIds : List ToolExecution.ToolCallId)
  | result (callId : ToolExecution.ToolCallId)
  | ordinary

def callScopeRowsFrom (index : Nat) : List ProviderViewStep → List MessageRow
  | [] => []
  | .calls callIds :: rest =>
      ⟨index, 0, index, .assistant, .assistantToolCalls callIds.toFinset⟩
        :: callScopeRowsFrom (index + 1) rest
  | .result callId :: rest =>
      ⟨index, 0, index, .user, .toolResult callId ⟨0, 0, 0⟩⟩
        :: callScopeRowsFrom (index + 1) rest
  | .ordinary :: rest =>
      ⟨index, 0, index, .user, .ordinary⟩ :: callScopeRowsFrom (index + 1) rest

def callScopeRows (steps : List ProviderViewStep) : List MessageRow :=
  callScopeRowsFrom 0 steps

def callCountOf : List MessageRow → Nat
  | [] => 0
  | row :: rest =>
      (match row.kind with
        | .assistantToolCalls callIds => callIds.card
        | _ => 0) + callCountOf rest

def resultCountOf : List MessageRow → Nat
  | [] => 0
  | row :: rest =>
      (match row.kind with
        | .toolResult _ _ => 1
        | _ => 0) + resultCountOf rest

def callKeyReuseAcrossTurns : List ProviderViewStep :=
  [.calls [1], .result 1, .calls [1], .result 1]

def incompleteSecondTurnReusingAKey : List ProviderViewStep :=
  [.calls [1], .result 1, .calls [1]]

theorem callKeyReuseAcrossTurnsSurvives :
    sanitizeTurn (callScopeRows callKeyReuseAcrossTurns)
      = callScopeRows callKeyReuseAcrossTurns := by
  native_decide

theorem incompleteSecondTurnReusingAKeyIsNotResolvedByTheFirst :
    (callCountOf (sanitizeTurn (callScopeRows incompleteSecondTurnReusingAKey)),
      resultCountOf (sanitizeTurn (callScopeRows incompleteSecondTurnReusingAKey)))
      = (1, 1) := by
  native_decide

/-! ## Results the model has not read

A reduction (strip-only or summarizing) runs before a dispatch, after the
latest round of tool results was appended and before the model saw it. -/

/-- Whether each tool result of `steps`, in order, is unread: no assistant
row follows it. Decision: a reduction keeps every unread result verbatim. A
stub stands for output the model already answered; stubbing a result it never
saw leaves it acting on a file or command output it cannot see, and every
re-read is stubbed by the next reduction in turn (issue 4694). The
tool-output truncation limits, not stubbing, bound an unread result. -/
def unreadResults (steps : List ProviderViewStep) : List Bool :=
  (go steps.reverse true).reverse
where
  go : List ProviderViewStep → Bool → List Bool
    | [], _ => []
    | .calls _ :: rest, _ => go rest false
    | .result _ :: rest, unread => unread :: go rest unread
    | .ordinary :: rest, unread => go rest unread

theorem unreadResults_go_without_calls (steps : List ProviderViewStep)
    (h : ∀ step ∈ steps, ∀ ids, step ≠ .calls ids) :
    ∀ flag ∈ unreadResults.go steps true, flag = true := by
  induction steps with
  | nil => simp [unreadResults.go]
  | cons step rest ih =>
      have hrest : ∀ s ∈ rest, ∀ ids, s ≠ .calls ids :=
        fun s hs => h s (List.mem_cons_of_mem _ hs)
      cases step with
      | calls ids => exact absurd rfl (h _ (List.mem_cons_self ..) ids)
      | result id =>
          intro flag hmem
          simp only [unreadResults.go, List.mem_cons] at hmem
          rcases hmem with hf | hf
          · exact hf
          · exact ih hrest flag hf
      | ordinary =>
          simpa [unreadResults.go] using ih hrest

/-- The latest round is unread: after the last assistant row, every result. -/
theorem latest_round_is_unread :
    unreadResults [.calls [1], .result 1, .calls [2, 3], .result 2, .result 3]
      = [false, true, true] := by
  native_decide

theorem answered_round_is_read :
    unreadResults [.calls [1], .result 1, .calls [2]] = [false] := by
  native_decide

end Compaction
