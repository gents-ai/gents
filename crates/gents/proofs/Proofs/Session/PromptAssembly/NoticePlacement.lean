import Lean.Data.Json

/-! Where a background notice stands in a session's provider history
(production `gents_session::session::place_notices`).

A turn's first provider request starts with the previous turn's last request:
the provider's prompt cache and the reasoning replay guard both compare that
prefix. A notice is published while some turn runs and is not part of that
turn's input, so it stands after that turn's rows, directly before the first
row of a request that had read it. It moves to a turn boundary only, so it
never comes between a turn's tool calls and their results.

External premises: a session runs one request at a time, a request publishes
its own rows after it is claimed, and a wake's claim snapshots the newest
sequence it reads. -/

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

/-- Whether a turn had read a pending notice. The flag records that a row of an
earlier turn follows it: the later turn was admitted after that row, so it read
the notice whatever the clocks say. -/
def reads (sight : Sight) (pending : Row × Bool) : Bool := pending.2 || saw sight pending.1

def followed (pending : List (Row × Bool)) : List (Row × Bool) :=
  pending.map fun p => (p.1, true)

/-- `previous` owns the last row placed and `pending` holds the notices no turn
has taken. A notice the current request has not read either is left out, as is
every pending one once that request has rows of its own. -/
def place (sight : Nat → Sight) (current : Nat) :
    Option Nat → List (Row × Bool) → List Row → List Row
  | previous, pending, [] =>
    if previous = some current then []
    else (pending.filter (reads (sight current))).map Prod.fst
  | previous, pending, row :: rows =>
    if row.isNotice then place sight current previous (pending ++ [(row, false)]) rows
    else if previous = some row.owner then
      row :: place sight current previous (followed pending) rows
    else
      (pending.filter (reads (sight row.owner))).map Prod.fst ++
        row :: place sight current (some row.owner)
          (followed (pending.filter fun p => !reads (sight row.owner) p)) rows

def providerRows (sight : Nat → Sight) (current : Nat) (log : List Row) : List Row :=
  place sight current none [] log

/-- The provider rows of a turn, up to the last row it published or read as
input, are a prefix of the provider rows of every later turn over the
appended log. -/
theorem earlier_turn_is_prefix (sight : Nat → Sight) (current : Nat) (last : Row)
    (own : last.isNotice = false) (head later : List Row) (previous : Option Nat)
    (pending : List (Row × Bool)) :
    place sight last.owner previous pending (head ++ [last]) <+:
      place sight current previous pending (head ++ last :: later) := by
  induction head generalizing previous pending with
  | nil => by_cases same : previous = some last.owner <;> simp [place, own, same]
  | cons row head ih =>
    cases h : row.isNotice
    · by_cases same : previous = some row.owner <;> simp [place, h, same, ih]
    · simp [place, h, ih]

/-- What a turn loaded before it published anything, its first row after it, is
a prefix of every later load: a notice it was sent never moves. -/
theorem turn_load_is_prefix (sight : Nat → Sight) (current : Nat) (first : Row)
    (plain : first.isNotice = false) (head later : List Row) (previous : Option Nat)
    (pending : List (Row × Bool)) (new : previous ≠ some first.owner)
    (fresh : ∀ row ∈ head, row.isNotice = false → row.owner ≠ first.owner) :
    place sight first.owner previous pending head ++ [first] <+:
      place sight current previous pending (head ++ first :: later) := by
  induction head generalizing previous pending with
  | nil => simp [place, plain, new]
  | cons row head ih =>
    have rest := fun r hr => fresh r (List.mem_cons_of_mem _ hr)
    cases h : row.isNotice
    · have other : some row.owner ≠ some first.owner := by
        simpa using fresh row (by simp) h
      by_cases same : previous = some row.owner
      · subst same
        simpa [place, h] using ih (some row.owner) (followed pending) other rest
      · simpa [place, h, same] using
          ih (some row.owner)
            (followed (pending.filter fun p => !reads (sight row.owner) p)) other rest
    · simpa [place, h] using ih previous (pending ++ [(row, false)]) new rest

/-- Once a turn has published a row, no notice comes before its later rows,
whatever any request had read. -/
theorem turn_rows_stay_together (sight : Nat → Sight) (current owner : Nat)
    (turn rest : List Row) (pending : List (Row × Bool))
    (own : ∀ row ∈ turn, row.isNotice = false → row.owner = owner) :
    ∃ held, place sight current (some owner) pending (turn ++ rest) =
      turn.filter (fun row => !row.isNotice) ++
        place sight current (some owner) held rest := by
  induction turn generalizing pending with
  | nil => exact ⟨pending, by simp⟩
  | cons row turn ih =>
    have tail := fun r hr => own r (List.mem_cons_of_mem _ hr)
    cases h : row.isNotice
    · obtain ⟨held, eq⟩ := ih (followed pending) tail
      have same : row.owner = owner := own row (by simp) h
      exact ⟨held, by simp [place, h, same, eq]⟩
    · obtain ⟨held, eq⟩ := ih (pending ++ [(row, false)]) tail
      exact ⟨held, by simp [place, h, eq]⟩

/-- The notices a request that has published nothing is the first to send:
those after the last turn's rows. -/
def firstSent (sight : Nat → Sight) (current : Nat) (log : List Row) : List Row :=
  ((providerRows sight current log).reverse.takeWhile Row.isNotice).reverse

def lastOwner (log : List Row) : Nat :=
  ((log.filter fun r => !r.isNotice).getLast?.map (·.owner)).getD 0

/-- A compaction cursor covers every row through its sequence, except a notice
that a row published after it follows and that was not yet among the provider
rows then: the summary holds the rows it now follows, and not the notice. -/
def covered (sight : Nat → Sight) (log : List Row) (cursor : Nat) (row : Row) : Bool :=
  let through := log.filter fun r => decide (r.sequence ≤ cursor)
  decide (row.sequence ≤ cursor) &&
    !(row.isNotice &&
      (through.any fun later => !later.isNotice && decide (row.sequence < later.sequence)) &&
      !(providerRows sight (lastOwner through) through).contains row)

def loadedRows (sight : Nat → Sight) (current : Nat) (cursor : Option Nat) (log : List Row) :
    List Row :=
  (providerRows sight current log).filter fun row =>
    !cursor.any fun c => covered sight log c row

/-- Appending rows past a cursor changes nothing the cursor covers, so the
prefix rule holds within one compaction generation. -/
theorem append_keeps_coverage (sight : Nat → Sight) (log later : List Row) (cursor : Nat)
    (row : Row) (past : ∀ r ∈ later, cursor < r.sequence) :
    covered sight (log ++ later) cursor row = covered sight log cursor row := by
  have none : (later.filter fun r => decide (r.sequence ≤ cursor)) = [] := by
    rw [List.filter_eq_nil_iff]
    intro r hr
    have := past r hr
    simp
    omega
  simp only [covered, List.filter_append, none, List.append_nil]

/-- The cursor that expresses a split of the provider rows after `k` of them:
the newest sequence of the prefix, when loading past it leaves exactly the
rest. A reduction keeps a summary only at such a split. -/
def splitCursor (sight : Nat → Sight) (current : Nat) (log : List Row) (k : Nat) : Option Nat :=
  let rows := providerRows sight current log
  ((rows.take k).map (·.sequence)).max?.filter fun cursor =>
    decide (loadedRows sight current (some cursor) log = rows.drop k)

/-- Where a history read past `cursor` starts. Reading from the last turn row
through the cursor keeps the rows after it inside their turn. When a notice of
that turn has a row behind it, which the cursor may hold, the read starts at the
row before the turn instead. -/
def loadFloor (log : List Row) (cursor : Nat) : Nat :=
  let through := log.filter fun r => decide (r.sequence ≤ cursor)
  let turns := through.filter fun r => !r.isNotice
  let before := ((turns.filter fun r =>
    r.owner != lastOwner through).getLast?.map (·.sequence)).getD 0
  if through.any fun n => n.isNotice && decide (before ≤ n.sequence) &&
      turns.any fun later => decide (n.sequence < later.sequence) then before
  else (turns.getLast?.map (·.sequence)).getD 0

end PromptAssembly.NoticePlacement
