import Lean.Data.Json

/-! Where a background notice stands in a session's provider history
(production `gents_session::session::place_notices`).

A turn's first provider request starts with the previous turn's last request:
the provider's prompt cache and the reasoning replay guard both compare that
prefix. A notice is published while some turn runs and is not part of that
turn's input, so it stands after that turn's rows, directly before the first
row of a request that had read it.

External premise: a request publishes its own rows after it is claimed, and a
wake's claim snapshots the newest sequence it reads. -/

namespace PromptAssembly.NoticePlacement

/-- What a request had read of its session when it built its input: a wake
reads through the sequence its claim snapshotted, any other request what was
published by the time it was claimed. -/
inductive Sight where
  | through (sequence : Nat)
  | claimedAt (time : Nat)
  | unknown
  deriving Repr

/-- One canonical message header, in sequence order. `published` marks a
completion notice with its publication time; `owner` is the request that
published any other row. -/
structure Row where
  sequence : Nat
  owner : Nat
  published : Option Nat
  deriving Repr, DecidableEq, Lean.ToJson

def Row.isNotice (row : Row) : Bool := row.published.isSome

def saw (sight : Sight) (notice : Row) : Bool :=
  match sight with
  | .through sequence => notice.sequence ≤ sequence
  | .claimedAt time => notice.published.all (· ≤ time)
  | .unknown => true

/-- `pending` holds the notices no row has read yet. A notice the current
request has not read either is left out. -/
def place (sight : Nat → Sight) (current : Nat) : List Row → List Row → List Row
  | pending, [] => pending.filter (saw (sight current))
  | pending, row :: rows =>
    if row.isNotice then place sight current (pending ++ [row]) rows
    else pending.filter (saw (sight row.owner)) ++
      row :: place sight current (pending.filter fun n => !saw (sight row.owner) n) rows

def providerRows (sight : Nat → Sight) (current : Nat) (log : List Row) : List Row :=
  place sight current [] log

/-- The provider rows of a turn, up to the last row it published or read as
input, are a prefix of the provider rows of every later turn over the
appended log. -/
theorem earlier_turn_is_prefix (sight : Nat → Sight) (current : Nat) (last : Row)
    (own : last.isNotice = false) (head later pending : List Row) :
    place sight last.owner pending (head ++ [last]) <+:
      place sight current pending (head ++ last :: later) := by
  induction head generalizing pending with
  | nil =>
    have unseen : (pending.filter fun n => !saw (sight last.owner) n).filter
        (saw (sight last.owner)) = [] := by
      simp [List.filter_filter]
    simp [place, own, unseen]
  | cons row head ih =>
    cases h : row.isNotice <;> simp [place, h, ih]

/-- A notice a turn had not read never stands among that turn's rows, so
nothing comes between its tool calls and their results. -/
theorem unseen_notices_do_not_split_a_turn (sight : Nat → Sight) (current owner : Nat)
    (turn rest pending : List Row)
    (own : ∀ row ∈ turn, row.isNotice = false ∧ row.owner = owner)
    (unseen : ∀ n ∈ pending, saw (sight owner) n = false) :
    place sight current pending (turn ++ rest) = turn ++ place sight current pending rest := by
  induction turn with
  | nil => simp
  | cons row turn ih =>
    obtain ⟨plain, owned⟩ := own row (by simp)
    have none : pending.filter (saw (sight owner)) = [] := by
      simpa [List.filter_eq_nil_iff] using unseen
    have all : pending.filter (fun n => !saw (sight owner) n) = pending := by
      simpa [List.filter_eq_self] using unseen
    simp [place, plain, owned, none, all, ih fun r hr => own r (by simp [hr])]

/-- A compaction cursor covers every row through its sequence, except a notice
that follows a covered row published after it: the summary holds the rows it
now follows, and not the notice. -/
def covered (sight : Nat → Sight) (log : List Row) (cursor : Nat) (row : Row) : Bool :=
  let between := log.filter fun later =>
    !later.isNotice && decide (row.sequence < later.sequence) && decide (later.sequence ≤ cursor)
  decide (row.sequence ≤ cursor) &&
    !(row.isNotice && !between.isEmpty && between.all fun later => !saw (sight later.owner) row)

def loadedRows (sight : Nat → Sight) (current : Nat) (cursor : Option Nat) (log : List Row) :
    List Row :=
  (providerRows sight current log).filter fun row =>
    !cursor.any fun c => covered sight log c row

/-- Appending rows past a cursor changes nothing the cursor covers, so the
prefix rule holds within one compaction generation. -/
theorem append_keeps_coverage (sight : Nat → Sight) (log later : List Row) (cursor : Nat)
    (row : Row) (past : ∀ r ∈ later, cursor < r.sequence) :
    covered sight (log ++ later) cursor row = covered sight log cursor row := by
  have none : (later.filter fun r =>
      !r.isNotice && decide (row.sequence < r.sequence) && decide (r.sequence ≤ cursor)) = [] := by
    rw [List.filter_eq_nil_iff]
    intro r hr
    have := past r hr
    simp
    omega
  simp only [covered, List.filter_append, none, List.append_nil]

end PromptAssembly.NoticePlacement
