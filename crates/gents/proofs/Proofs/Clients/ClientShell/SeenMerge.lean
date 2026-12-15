/-! What every desktop window keeps of the mailbox items this device opened
(`ui/app/mailboxSeen.ts`, saved through `ui/lib/sharedStore.ts`).

Each window holds its own copy, saved under one localStorage key, and hears
another window's save only afterwards, through a `storage` event. A change is
applied to what storage holds now, and a save heard from another window is
joined with the copy, never put in its place: the opened items only grow, so
a window behind on another's save neither drops it nor loses its own. The
interleaving of the windows is `tla/SeenStoreWindows.tla`.

External premise (WebKit): a localStorage read in one window returns another
window's last save. Where a read lags, a save can still drop what another
window opened; the join brings it back once that window hears the save. -/

namespace SeenMerge

/-- What storage holds, then what only this window's copy holds, each in its
own order. -/
def union (own stored : List String) : List String :=
  stored ++ own.filter fun key => !stored.contains key

/-- One window's opened items and what storage holds, as one list, the latest
first: what storage holds keeps its place, and what only this copy holds
follows it, so the `cap` kept drop it first. A copy that adds nothing leaves
storage's list as it is (`join_of_subset`), so another window's save that
opened nothing changes nothing here. -/
def openedJoin (cap : Nat) (own stored : List String) : List String :=
  (union own stored).take cap

theorem mem_union (own stored : List String) (key : String) :
    key ∈ union own stored ↔ key ∈ own ∨ key ∈ stored := by
  by_cases held : key ∈ stored <;> simp [union, held]

/-- Within the cap, the join holds exactly what either side holds: nothing
another window opened, and nothing this one did, is lost. -/
theorem join_holds_both (cap : Nat) (own stored : List String) (key : String)
    (fits : (union own stored).length ≤ cap) :
    key ∈ openedJoin cap own stored ↔ key ∈ own ∨ key ∈ stored := by
  rw [openedJoin, List.take_of_length_le fits, mem_union]

/-- Within the cap, which side is this window's and which is storage's never
changes what the join holds. -/
theorem join_comm_mem (cap : Nat) (own stored : List String) (key : String)
    (fits : (union own stored).length ≤ cap) (fitsSwapped : (union stored own).length ≤ cap) :
    key ∈ openedJoin cap own stored ↔ key ∈ openedJoin cap stored own := by
  rw [join_holds_both cap own stored key fits, join_holds_both cap stored own key fitsSwapped]
  exact Or.comm

/-- A list joined with itself is itself, cut to the cap. -/
theorem join_self (cap : Nat) (list : List String) :
    openedJoin cap list list = list.take cap := by
  have : list.filter (fun key => !decide (key ∈ list)) = [] :=
    List.filter_eq_nil_iff.mpr fun key mem => by simp [mem]
  simp [openedJoin, union, this]

/-- A copy holding nothing storage lacks leaves storage's list as it is. -/
theorem join_of_subset (cap : Nat) (own stored : List String)
    (held : ∀ key ∈ own, key ∈ stored) (fits : stored.length ≤ cap) :
    openedJoin cap own stored = stored := by
  have : own.filter (fun key => !decide (key ∈ stored)) = [] :=
    List.filter_eq_nil_iff.mpr fun key mem => by simp [held key mem]
  simp [openedJoin, union, this, List.take_of_length_le fits]

/-- Storage holding the cap or more is never owed anything: the join is
storage's list cut to the cap, so a window behind on a full list writes
nothing back, and two windows at the cap never answer each other's saves. -/
theorem join_of_full (cap : Nat) (own stored : List String) (full : cap ≤ stored.length) :
    openedJoin cap own stored = stored.take cap := by
  simp [openedJoin, union, List.take_append_eq_append_take, Nat.sub_eq_zero_of_le full]

/-- Joining a copy with what it just wrote back changes nothing, so two
windows never pass the same items back and forth, even at the cap. -/
theorem join_settles (cap : Nat) (own stored : List String) :
    openedJoin cap own (openedJoin cap own stored) = openedJoin cap own stored := by
  by_cases fits : (union own stored).length ≤ cap
  · apply join_of_subset
    · intro key mem
      exact (join_holds_both cap own stored key fits).mpr (Or.inl mem)
    · exact List.length_take_le cap _
  · have full : (openedJoin cap own stored).length = cap := by
      simp [openedJoin, List.length_take]
      omega
    rw [openedJoin, union, List.take_append_eq_append_take, full]
    simp [openedJoin, List.take_take]

end SeenMerge
