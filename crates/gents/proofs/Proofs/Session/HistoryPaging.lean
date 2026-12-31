/-! Where a page of a session's messages starts, and where reading continues
after a message or a part of one. -/

namespace SessionHistoryPaging

/-- The next text to read: `offset` characters into message `sequence`. A
cursor is one of these. -/
structure Position where
  sequence : Nat
  offset : Nat
  deriving DecidableEq, Repr

def Position.before (a b : Position) : Prop :=
  a.sequence < b.sequence ∨ (a.sequence = b.sequence ∧ a.offset < b.offset)

/-- Where a page starts: at its cursor, unless the asked range starts later. -/
def start (cursor : Option Position) (fromSequence : Option Nat) : Position :=
  let lower := fromSequence.getD 0
  match cursor with
  | some at_ => if at_.sequence < lower then ⟨lower, 0⟩ else at_
  | none => ⟨lower, 0⟩

/-- Where reading continues after up to `part` characters of the message at
`read`, whose text is `length` long. -/
def next (read : Position) (length part : Nat) : Position :=
  if read.offset + part < length then
    ⟨read.sequence, read.offset + part⟩
  else
    ⟨read.sequence + 1, 0⟩

theorem a_cursor_alone_is_where_the_page_starts (at_ : Position) :
    start (some at_) none = at_ := by
  simp [start]

theorem a_page_starts_inside_its_range (cursor : Option Position) (lower : Nat) :
    lower ≤ (start cursor (some lower)).sequence := by
  cases cursor with
  | none => simp [start]
  | some at_ =>
    simp only [start, Option.getD_some]
    split
    · exact Nat.le_refl _
    · omega

/-- A message is left only once its whole text was read. -/
theorem a_message_is_left_only_when_read_whole (read : Position) (length part : Nat)
    (left : (next read length part).sequence ≠ read.sequence) :
    length ≤ read.offset + part := by
  unfold next at left
  split at left
  · exact absurd rfl left
  · omega

/-- A message that is not left continues at the first character not yet read. -/
theorem a_split_message_continues_where_it_stopped (read : Position) (length part : Nat)
    (stays : (next read length part).sequence = read.sequence) :
    next read length part = ⟨read.sequence, read.offset + part⟩ := by
  unfold next at stays ⊢
  split
  · rfl
  · rename_i whole
    rw [if_neg whole] at stays
    exact absurd stays (Nat.succ_ne_self _)

theorem reading_always_moves_forward (read : Position) (length part : Nat) (reads : 0 < part) :
    read.before (next read length part) := by
  unfold next Position.before
  split
  · exact Or.inr ⟨rfl, Nat.lt_add_of_pos_right reads⟩
  · exact Or.inl (Nat.lt_succ_self _)

end SessionHistoryPaging
