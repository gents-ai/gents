import Lean

namespace Compaction.KeptUserMessages

/-- The user's own words stay outside the summary, so identity and size are all this decision reads. -/
structure Message where
  id : Nat
  tokens : Nat

/-- A kept message records whether it landed under the budget or was cut to fit. -/
structure Kept where
  id : Nat
  tokens : Nat
  cut : Bool

/-- Fitting messages are kept whole; the budget runs out from the newest end and stops there. -/
def walk (cap : Nat) : List Message → List Kept
  | [] => []
  | m :: rest =>
    if m.tokens = 0 then
      { id := m.id, tokens := 0, cut := false } :: walk cap rest
    else if m.tokens ≤ cap then
      { id := m.id, tokens := m.tokens, cut := false } :: walk (cap - m.tokens) rest
    else if 0 < cap then
      [{ id := m.id, tokens := cap, cut := true }]
    else
      []

/-- History is stored oldest first, so the walk runs newest first and the result is restored to that order. -/
def keptUserMessages (cap : Nat) (messages : List Message) : List Kept :=
  (walk cap messages.reverse).reverse

/-- The budget is checked against one running total in conversation order. -/
def tokensOf : List Message → Nat
  | [] => 0
  | m :: rest => m.tokens + tokensOf rest

/-- The same running total over the kept messages, to check the cap holds. -/
def keptTokens : List Kept → Nat
  | [] => 0
  | k :: rest => k.tokens + keptTokens rest

/-- The renderer may mark one truncated message, so the count is part of the contract. -/
def cutCount : List Kept → Nat
  | [] => 0
  | k :: rest => (if k.cut then 1 else 0) + cutCount rest

/-- Only ids and sizes survive a second reduction, so a kept message round-trips as a message. -/
def keptToMessage (k : Kept) : Message :=
  { id := k.id, tokens := k.tokens }

theorem reverse_map {α β : Type} (f : α → β) (l : List α) :
    (l.map f).reverse = l.reverse.map f := by
  induction l with
  | nil => rfl
  | cons x xs ih =>
    rw [List.map_cons, List.reverse_cons, List.reverse_cons, List.map_append, ih]
    rfl

theorem head?_append_of_ne_nil {α : Type} (l m : List α) (h : l ≠ []) :
    (l ++ m).head? = l.head? := by
  cases l with
  | nil => contradiction
  | cons y ys => rfl

theorem reverse_cons_ne_nil {α : Type} (y : α) (ys : List α) :
    (y :: ys).reverse ≠ [] := by
  intro h
  have hlen : (y :: ys).reverse.length = (y :: ys).length := List.length_reverse ..
  rw [h] at hlen
  simp at hlen

theorem getLast?_cons_of_ne_nil {α : Type} (a : α) (l : List α) (h : l ≠ []) :
    (a :: l).getLast? = l.getLast? := by
  cases l with
  | nil => contradiction
  | cons b bs => rfl

theorem head?_reverse {α : Type} (l : List α) :
    l.reverse.head? = l.getLast? := by
  induction l with
  | nil => rfl
  | cons x xs ih =>
    cases xs with
    | nil => rfl
    | cons y ys =>
      rw [List.reverse_cons, head?_append_of_ne_nil _ _ (reverse_cons_ne_nil y ys), ih]
      exact (getLast?_cons_of_ne_nil x (y :: ys) (by simp)).symm

theorem getLast?_reverse {α : Type} (l : List α) :
    l.reverse.getLast? = l.head? := by
  have h := head?_reverse l.reverse
  rw [List.reverse_reverse] at h
  exact h.symm

theorem keptTokens_append (a b : List Kept) :
    keptTokens (a ++ b) = keptTokens a + keptTokens b := by
  induction a with
  | nil => simp [keptTokens]
  | cons k rest ih => simp [keptTokens, ih]; omega

theorem keptTokens_reverse (l : List Kept) :
    keptTokens l.reverse = keptTokens l := by
  induction l with
  | nil => rfl
  | cons k rest ih =>
    rw [List.reverse_cons, keptTokens_append]
    simp [keptTokens, ih]
    omega

theorem cutCount_append (a b : List Kept) :
    cutCount (a ++ b) = cutCount a + cutCount b := by
  induction a with
  | nil => simp [cutCount]
  | cons k rest ih => simp [cutCount, ih]; omega

theorem cutCount_reverse (l : List Kept) :
    cutCount l.reverse = cutCount l := by
  induction l with
  | nil => rfl
  | cons k rest ih =>
    rw [List.reverse_cons, cutCount_append]
    simp [cutCount, ih]
    omega

theorem tokensOf_append (a b : List Message) :
    tokensOf (a ++ b) = tokensOf a + tokensOf b := by
  induction a with
  | nil => simp [tokensOf]
  | cons m rest ih => simp [tokensOf, ih]; omega

theorem tokensOf_reverse (l : List Message) :
    tokensOf l.reverse = tokensOf l := by
  induction l with
  | nil => rfl
  | cons m rest ih =>
    rw [List.reverse_cons, tokensOf_append]
    simp [tokensOf, ih]
    omega

theorem walk_tokens_le_cap (cap : Nat) (messages : List Message) :
    keptTokens (walk cap messages) ≤ cap := by
  induction messages generalizing cap with
  | nil => simp [walk, keptTokens]
  | cons m rest ih =>
    by_cases h0 : m.tokens = 0
    · have hw : walk cap (m :: rest) =
          { id := m.id, tokens := 0, cut := false } :: walk cap rest := by
        simp [walk, h0]
      rw [hw]
      simp [keptTokens]
      exact ih cap
    · by_cases hle : m.tokens ≤ cap
      · have hw : walk cap (m :: rest) =
            { id := m.id, tokens := m.tokens, cut := false } ::
              walk (cap - m.tokens) rest := by
          simp [walk, h0, hle]
        rw [hw]
        simp [keptTokens]
        have := ih (cap - m.tokens)
        omega
      · by_cases hpos : 0 < cap
        · have hw : walk cap (m :: rest) =
              [{ id := m.id, tokens := cap, cut := true }] := by
            simp [walk, h0, hle, hpos]
          rw [hw]
          simp [keptTokens]
        · have hw : walk cap (m :: rest) = [] := by
            simp [walk, h0, hle, hpos]
          rw [hw]
          simp [keptTokens]

theorem kept_tokens_le_cap (cap : Nat) (messages : List Message) :
    keptTokens (keptUserMessages cap messages) ≤ cap := by
  unfold keptUserMessages
  rw [keptTokens_reverse]
  exact walk_tokens_le_cap cap messages.reverse

/-- The walk spends the cap or all the tokens, so the kept total is exactly that minimum. -/
theorem walk_tokens_eq_min (cap : Nat) (messages : List Message) :
    keptTokens (walk cap messages) = min cap (tokensOf messages) := by
  induction messages generalizing cap with
  | nil => simp [walk, keptTokens, tokensOf]
  | cons m rest ih =>
    by_cases h0 : m.tokens = 0
    · have hw : walk cap (m :: rest) =
          { id := m.id, tokens := 0, cut := false } :: walk cap rest := by
        simp [walk, h0]
      rw [hw]
      simp [keptTokens, tokensOf, h0, ih cap]
    · by_cases hle : m.tokens ≤ cap
      · have hw : walk cap (m :: rest) =
            { id := m.id, tokens := m.tokens, cut := false } ::
              walk (cap - m.tokens) rest := by
          simp [walk, h0, hle]
        rw [hw]
        simp [keptTokens, tokensOf, ih (cap - m.tokens)]
        omega
      · by_cases hpos : 0 < cap
        · have hw : walk cap (m :: rest) =
              [{ id := m.id, tokens := cap, cut := true }] := by
            simp [walk, h0, hle, hpos]
          rw [hw]
          simp [keptTokens, tokensOf]
          omega
        · have hw : walk cap (m :: rest) = [] := by
            simp [walk, h0, hle, hpos]
          rw [hw]
          simp [keptTokens, tokensOf]
          omega

/-- Every user message's tokens are spent in the kept selection or counted against the cap. -/
theorem keptTokens_keptUserMessages (cap : Nat) (messages : List Message) :
    keptTokens (keptUserMessages cap messages) = min cap (tokensOf messages) := by
  unfold keptUserMessages
  rw [keptTokens_reverse, ← tokensOf_reverse]
  exact walk_tokens_eq_min cap messages.reverse

theorem walk_of_fits (cap : Nat) (messages : List Message)
    (h : tokensOf messages ≤ cap) :
    walk cap messages =
      messages.map (fun m => ({ id := m.id, tokens := m.tokens, cut := false } : Kept)) := by
  induction messages generalizing cap with
  | nil => rfl
  | cons m rest ih =>
    have hsplit : m.tokens + tokensOf rest ≤ cap := h
    by_cases h0 : m.tokens = 0
    · have hrest : tokensOf rest ≤ cap := by omega
      have hw : walk cap (m :: rest) =
          { id := m.id, tokens := 0, cut := false } :: walk cap rest := by
        simp [walk, h0]
      rw [hw, ih cap hrest]
      simp [h0]
    · have hle : m.tokens ≤ cap := by omega
      have hrest : tokensOf rest ≤ cap - m.tokens := by omega
      have hw : walk cap (m :: rest) =
          { id := m.id, tokens := m.tokens, cut := false } ::
            walk (cap - m.tokens) rest := by
        simp [walk, h0, hle]
      rw [hw, ih (cap - m.tokens) hrest]
      simp

theorem all_fit_keeps_every_message (cap : Nat) (messages : List Message)
    (h : tokensOf messages ≤ cap) :
    keptUserMessages cap messages =
      messages.map (fun m => ({ id := m.id, tokens := m.tokens, cut := false } : Kept)) := by
  unfold keptUserMessages
  have hrev : tokensOf messages.reverse ≤ cap := by
    rw [tokensOf_reverse]
    exact h
  rw [walk_of_fits cap messages.reverse hrev]
  rw [reverse_map (α := Message) (β := Kept) _ messages.reverse]
  simp

theorem walk_ids_prefix (cap : Nat) (messages : List Message) :
    ∃ s, messages.map Message.id = (walk cap messages).map Kept.id ++ s := by
  induction messages generalizing cap with
  | nil => exact ⟨[], rfl⟩
  | cons m rest ih =>
    by_cases h0 : m.tokens = 0
    · obtain ⟨s, hs⟩ := ih cap
      have hw : walk cap (m :: rest) =
          { id := m.id, tokens := 0, cut := false } :: walk cap rest := by
        simp [walk, h0]
      exact ⟨s, by simp [hw, hs]⟩
    · by_cases hle : m.tokens ≤ cap
      · obtain ⟨s, hs⟩ := ih (cap - m.tokens)
        have hw : walk cap (m :: rest) =
            { id := m.id, tokens := m.tokens, cut := false } ::
              walk (cap - m.tokens) rest := by
          simp [walk, h0, hle]
        exact ⟨s, by simp [hw, hs]⟩
      · by_cases hpos : 0 < cap
        · have hw : walk cap (m :: rest) =
              [{ id := m.id, tokens := cap, cut := true }] := by
            simp [walk, h0, hle, hpos]
          exact ⟨rest.map Message.id, by simp [hw]⟩
        · have hw : walk cap (m :: rest) = [] := by
            simp [walk, h0, hle, hpos]
          exact ⟨(m :: rest).map Message.id, by simp [hw]⟩

theorem ids_are_a_suffix (cap : Nat) (messages : List Message) :
    ∃ pre, messages.map Message.id =
      pre ++ (keptUserMessages cap messages).map Kept.id := by
  obtain ⟨s, hs⟩ := walk_ids_prefix cap messages.reverse
  refine ⟨s.reverse, ?_⟩
  have h := congrArg List.reverse hs
  rw [List.reverse_append, reverse_map, reverse_map, List.reverse_reverse] at h
  exact h

theorem walk_head (cap : Nat) (m : Message) (rest : List Message) (hpos : 0 < cap) :
    ∃ tail, walk cap (m :: rest) =
      { id := m.id, tokens := (if m.tokens ≤ cap then m.tokens else cap),
        cut := decide (cap < m.tokens) } :: tail := by
  by_cases h0 : m.tokens = 0
  · have hle : m.tokens ≤ cap := by omega
    exact ⟨walk cap rest, by simp [walk, h0, hle]⟩
  · by_cases hle : m.tokens ≤ cap
    · exact ⟨walk (cap - m.tokens) rest, by simp [walk, h0, hle]⟩
    · have hlt : cap < m.tokens := by omega
      exact ⟨[], by simp [walk, h0, hle, hpos, hlt]⟩

theorem newest_kept (cap : Nat) (older : List Message) (m : Message) (hpos : 0 < cap) :
    ∃ k, (keptUserMessages cap (older ++ [m])).getLast? = some k ∧ k.id = m.id ∧
      k.tokens = (if m.tokens ≤ cap then m.tokens else cap) ∧
      (k.cut = true ↔ cap < m.tokens) := by
  unfold keptUserMessages
  have hrev : (older ++ [m]).reverse = m :: older.reverse := by simp
  rw [hrev, getLast?_reverse]
  obtain ⟨tail, htail⟩ := walk_head cap m older.reverse hpos
  rw [htail]
  refine ⟨{ id := m.id, tokens := (if m.tokens ≤ cap then m.tokens else cap), cut := decide (cap < m.tokens) }, ?_, rfl, rfl, ?_⟩
  · simp
  · by_cases hle : m.tokens ≤ cap
    · have hlt : ¬ cap < m.tokens := by omega
      simp [hle, hlt]
    · have hlt : cap < m.tokens := by omega
      simp [hle, hlt]

theorem walk_count_le_one (cap : Nat) (messages : List Message) :
    cutCount (walk cap messages) ≤ 1 := by
  induction messages generalizing cap with
  | nil => simp [walk, cutCount]
  | cons m rest ih =>
    by_cases h0 : m.tokens = 0
    · have hw : walk cap (m :: rest) =
          { id := m.id, tokens := 0, cut := false } :: walk cap rest := by
        simp [walk, h0]
      rw [hw]
      simp [cutCount]
      exact ih cap
    · by_cases hle : m.tokens ≤ cap
      · have hw : walk cap (m :: rest) =
            { id := m.id, tokens := m.tokens, cut := false } ::
              walk (cap - m.tokens) rest := by
          simp [walk, h0, hle]
        rw [hw]
        simp [cutCount]
        exact ih (cap - m.tokens)
      · by_cases hpos : 0 < cap
        · have hw : walk cap (m :: rest) =
              [{ id := m.id, tokens := cap, cut := true }] := by
            simp [walk, h0, hle, hpos]
          rw [hw]
          simp [cutCount]
        · have hw : walk cap (m :: rest) = [] := by
            simp [walk, h0, hle, hpos]
          rw [hw]
          simp [cutCount]

theorem walk_cut_getLast (cap : Nat) (messages : List Message) :
    ∀ k, k ∈ walk cap messages → k.cut = true → (walk cap messages).getLast? = some k := by
  induction messages generalizing cap with
  | nil => intro k hk; simp [walk] at hk
  | cons m rest ih =>
    intro k hk hcut
    by_cases h0 : m.tokens = 0
    · have hw : walk cap (m :: rest) =
          { id := m.id, tokens := 0, cut := false } :: walk cap rest := by
        simp [walk, h0]
      rw [hw] at hk ⊢
      have hk' : k ∈ walk cap rest := by
        rcases List.mem_cons.mp hk with h | h
        · subst h
          simp at hcut
        · exact h
      have hne : walk cap rest ≠ [] := fun hnil => by
        rw [hnil] at hk'
        simp at hk'
      rw [getLast?_cons_of_ne_nil _ _ hne]
      exact ih cap k hk' hcut
    · by_cases hle : m.tokens ≤ cap
      · have hw : walk cap (m :: rest) =
            { id := m.id, tokens := m.tokens, cut := false } ::
              walk (cap - m.tokens) rest := by
          simp [walk, h0, hle]
        rw [hw] at hk ⊢
        have hk' : k ∈ walk (cap - m.tokens) rest := by
          rcases List.mem_cons.mp hk with h | h
          · subst h
            simp at hcut
          · exact h
        have hne : walk (cap - m.tokens) rest ≠ [] := fun hnil => by
          rw [hnil] at hk'
          simp at hk'
        rw [getLast?_cons_of_ne_nil _ _ hne]
        exact ih (cap - m.tokens) k hk' hcut
      · by_cases hpos : 0 < cap
        · have hw : walk cap (m :: rest) =
              [{ id := m.id, tokens := cap, cut := true }] := by
            simp [walk, h0, hle, hpos]
          rw [hw] at hk ⊢
          rcases List.mem_singleton.mp hk with h
          subst h
          rfl
        · have hw : walk cap (m :: rest) = [] := by
            simp [walk, h0, hle, hpos]
          rw [hw] at hk
          simp at hk

theorem at_most_one_cut_and_it_is_first (cap : Nat) (messages : List Message) :
    cutCount (keptUserMessages cap messages) ≤ 1 ∧
      ∀ k, k ∈ keptUserMessages cap messages → k.cut = true →
        (keptUserMessages cap messages).head? = some k := by
  constructor
  · unfold keptUserMessages
    rw [cutCount_reverse]
    exact walk_count_le_one cap messages.reverse
  · intro k hk hcut
    unfold keptUserMessages at hk ⊢
    have hk' : k ∈ walk cap messages.reverse := List.mem_reverse.mp hk
    rw [head?_reverse]
    exact walk_cut_getLast cap messages.reverse k hk' hcut

theorem tokensOf_map_toMessage (kept : List Kept) :
    tokensOf (kept.map keptToMessage) = keptTokens kept := by
  induction kept with
  | nil => rfl
  | cons k rest ih =>
    simp [tokensOf, keptTokens, keptToMessage, ih]

theorem second_reduction_keeps_same (cap : Nat) (messages : List Message) :
    keptUserMessages cap ((keptUserMessages cap messages).map keptToMessage) =
      (keptUserMessages cap messages).map (fun k => { k with cut := false }) := by
  have hsum : tokensOf ((keptUserMessages cap messages).map keptToMessage) ≤ cap := by
    rw [tokensOf_map_toMessage]
    exact kept_tokens_le_cap cap messages
  rw [all_fit_keeps_every_message cap _ hsum]
  have hfun :
      (fun m : Message => ({ id := m.id, tokens := m.tokens, cut := false } : Kept)) ∘ keptToMessage
        = (fun k : Kept => { k with cut := false }) := by
    funext k
    rfl
  rw [List.map_map, hfun]

end Compaction.KeptUserMessages
