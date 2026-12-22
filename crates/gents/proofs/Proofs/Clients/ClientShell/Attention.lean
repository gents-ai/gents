/-! Whether the desktop marks its menu bar icon because something waits on
the person (`ui/lib/attention.ts`, set by `hooks/menuBarMark.ts`).

The mark is calm: work that just finished is no reason to come back. It
lights while a top-level session failed and that failure has not been on
screen here, or while an open item that asks something of the person
arrived after this device started keeping what it opened and has not been
opened here. Such an item is a core question put to this reader, open while
no answer is present and it is not withdrawn, or a mailbox item that asks a
look; a mailbox item is never a question, whatever its kind. Looking clears
it: a session on screen is seen (`SessionShown.keepsSeen`), and the questions
it asked and the notices that it failed or finished are opened with it (`shownWithSession`
in `ui/lib/attention.ts`, called from `keepSeen` in `hooks/desktopApp.ts`); an
item opened is opened. The menu bar menu counts the same things (`count`), a
session with its own notices once, and the mark is lit exactly while that count
is above zero. -/

namespace Attention

/-- A session's latest work as the desktop names it (`stateOf`). -/
inductive Turn where
  | working
  | waiting
  | failed
  | stopped
  | finished
  deriving DecidableEq, Repr

/-- A session waits on the person when its latest request failed and that
failure has not been on screen here (`unseen`). A worker, a session another
session started, is its starter's business, so every mark has a row the
person sees; an archived session was put away. -/
def sessionWaits (turn : Turn) (worker archived unseen : Bool) : Bool :=
  turn == .failed && !worker && !archived && unseen

/-- An item waits on the person while it is open (`pending`), is not a notice
that work finished (`notice`, the Mailbox's done items, which ask nothing),
has not been opened here, and arrived after this device started keeping what
it opened (`fresh`): history from before is not news. A question put to this
reader is never a notice, and is pending while no answer is present and it is
not withdrawn; who started the session does not matter. -/
def itemWaits (pending notice opened fresh : Bool) : Bool :=
  pending && !notice && !opened && fresh

structure Session where
  turn : Turn
  worker : Bool
  archived : Bool
  unseen : Bool

structure Item where
  pending : Bool
  notice : Bool
  opened : Bool
  fresh : Bool

def Session.waits (s : Session) : Bool := sessionWaits s.turn s.worker s.archived s.unseen

def Item.waits (i : Item) : Bool := itemWaits i.pending i.notice i.opened i.fresh

/-- The mark is lit while any session or item waits on the person. -/
def lit (sessions : List Session) (items : List Item) : Bool :=
  sessions.any Session.waits || items.any Item.waits

private theorem sessions_without_a_waiting_one (sessions : List Session) (items : List Item)
    (quiet : ∀ s ∈ sessions, s.waits = false) : lit sessions items = lit [] items := by
  have : sessions.any Session.waits = false :=
    List.any_eq_false.mpr fun s mem => by simp [quiet s mem]
  simp [lit, this]

private theorem items_without_a_waiting_one (sessions : List Session) (items : List Item)
    (quiet : ∀ i ∈ items, i.waits = false) : lit sessions items = lit sessions [] := by
  have : items.any Item.waits = false :=
    List.any_eq_false.mpr fun i mem => by simp [quiet i mem]
  simp [lit, this]

/-- Sessions that finished, stopped or are still working never change the
mark, however many there are and whether or not they were seen. -/
theorem finished_alone_never_lights (sessions : List Session) (items : List Item)
    (none_failed : ∀ s ∈ sessions, s.turn ≠ .failed) :
    lit sessions items = lit [] items :=
  sessions_without_a_waiting_one sessions items fun s mem => by
    simp [Session.waits, sessionWaits, none_failed s mem]

/-- A worker's failure never lights the mark. -/
theorem worker_failure_never_lights (sessions : List Session) (items : List Item)
    (workers : ∀ s ∈ sessions, s.worker = true) :
    lit sessions items = lit [] items :=
  sessions_without_a_waiting_one sessions items fun s mem => by
    simp [Session.waits, sessionWaits, workers s mem]

/-- Failures already on screen here never light the mark. -/
theorem seen_failure_is_dark (sessions : List Session) (items : List Item)
    (seen : ∀ s ∈ sessions, s.unseen = false) :
    lit sessions items = lit [] items :=
  sessions_without_a_waiting_one sessions items fun s mem => by
    simp [Session.waits, sessionWaits, seen s mem]

/-- Items opened here never light the mark, open or not. -/
theorem opened_item_is_dark (sessions : List Session) (items : List Item)
    (opened : ∀ i ∈ items, i.opened = true) :
    lit sessions items = lit sessions [] :=
  items_without_a_waiting_one sessions items fun i mem => by
    simp [Item.waits, itemWaits, opened i mem]

/-- Notices that work finished never light the mark, however many arrive. -/
theorem finished_notices_alone_never_light (sessions : List Session) (items : List Item)
    (notices : ∀ i ∈ items, i.notice = true) :
    lit sessions items = lit sessions [] :=
  items_without_a_waiting_one sessions items fun i mem => by
    simp [Item.waits, itemWaits, notices i mem]

/-- Once every session has been on screen and every item opened, the mark is
dark. -/
theorem looking_at_everything_darkens (sessions : List Session) (items : List Item)
    (seen : ∀ s ∈ sessions, s.unseen = false) (opened : ∀ i ∈ items, i.opened = true) :
    lit sessions items = false := by
  rw [seen_failure_is_dark sessions items seen, opened_item_is_dark [] items opened]
  rfl

/-- A top-level session's failure, not yet on screen here, lights the mark
whatever else there is. -/
theorem an_unseen_failure_lights (sessions : List Session) (items : List Item)
    (s : Session) (mem : s ∈ sessions) (failed : s.turn = .failed)
    (own : s.worker = false) (kept : s.archived = false) (unseen : s.unseen = true) :
    lit sessions items = true := by
  have : sessions.any Session.waits = true :=
    List.any_eq_true.mpr ⟨s, mem, by simp [Session.waits, sessionWaits, failed, own, kept, unseen]⟩
  simp [lit, this]

/-- A new open item that asks something of the person lights the mark
whatever else there is. -/
theorem a_new_open_item_lights (sessions : List Session) (items : List Item)
    (i : Item) (mem : i ∈ items) (pending : i.pending = true) (asks : i.notice = false)
    (unopened : i.opened = false) (fresh : i.fresh = true) :
    lit sessions items = true := by
  have : items.any Item.waits = true :=
    List.any_eq_true.mpr
      ⟨i, mem, by simp [Item.waits, itemWaits, pending, asks, unopened, fresh]⟩
  simp [lit, this]

/-- More sessions or items never put a lit mark out. -/
theorem lit_is_monotone (sessions more : List Session) (items extra : List Item)
    (on : lit sessions items = true) : lit (sessions ++ more) (items ++ extra) = true := by
  simp only [lit, Bool.or_eq_true, List.any_append] at *
  rcases on with h | h <;> simp [h]

/-- A session together with the items it shows while on screen
(`shownWithSession`): the questions it asked and the mailbox notices that it
failed or finished. Looking at the session clears them all at once. -/
structure Thread where
  session : Session
  notices : List Item

/-- A thread waits while its session or any of its own notices does. -/
def Thread.waits (t : Thread) : Bool := t.session.waits || t.notices.any Item.waits

/-- How many things wait on the person, the number the menu bar menu shows
(`attentionCount`): each waiting thread is one, however many of its notices
wait, since one look clears it, and each other waiting item (`loose`) is
one. -/
def count (threads : List Thread) (loose : List Item) : Nat :=
  threads.countP Thread.waits + loose.countP Item.waits

/-- The sessions and items the threads and loose items hold, as the mark
sees them. -/
def sessionsOf (threads : List Thread) : List Session := threads.map Thread.session

def itemsOf (threads : List Thread) (loose : List Item) : List Item :=
  threads.flatMap Thread.notices ++ loose

private theorem lit_of_threads (threads : List Thread) (loose : List Item) :
    lit (sessionsOf threads) (itemsOf threads loose) =
      (threads.any Thread.waits || loose.any Item.waits) := by
  rw [Bool.eq_iff_iff]
  simp only [lit, sessionsOf, itemsOf, Thread.waits, Bool.or_eq_true, List.any_eq_true,
    List.mem_map, List.mem_append, List.mem_flatMap]
  constructor
  · rintro (⟨s, ⟨t, mem, rfl⟩, w⟩ | ⟨i, (⟨t, mem, own⟩ | loose), w⟩)
    · exact Or.inl ⟨t, mem, Or.inl w⟩
    · exact Or.inl ⟨t, mem, Or.inr ⟨i, own, w⟩⟩
    · exact Or.inr ⟨i, loose, w⟩
  · rintro (⟨t, mem, w | ⟨i, own, w⟩⟩ | ⟨i, loose, w⟩)
    · exact Or.inl ⟨t.session, ⟨t, mem, rfl⟩, w⟩
    · exact Or.inr ⟨i, Or.inl ⟨t, mem, own⟩, w⟩
    · exact Or.inr ⟨i, Or.inr loose, w⟩

/-- The menu's row and the icon's mark never disagree: the mark over every
session and item the threads and loose items hold is lit exactly while the
count is above zero, so the native side derives both from the count
alone. -/
theorem lit_iff_count_pos (threads : List Thread) (loose : List Item) :
    lit (sessionsOf threads) (itemsOf threads loose) = decide (count threads loose > 0) := by
  rw [lit_of_threads, Bool.eq_iff_iff]
  simp only [count, Bool.or_eq_true, List.any_eq_true, decide_eq_true_eq, gt_iff_lt]
  rw [← List.countP_pos_iff, ← List.countP_pos_iff]
  omega

/-- A waiting thread is one more thing on the count, however many of its
notices wait with its session. -/
theorem a_waiting_thread_adds_one (threads : List Thread) (loose : List Item) (t : Thread)
    (waits : t.waits = true) :
    count (t :: threads) loose = count threads loose + 1 := by
  simp [count, List.countP_cons, waits]
  omega

/-- A failed session and its own failure notice are one thing. -/
theorem a_failure_and_its_notice_are_one (s : Session) (notice : Item)
    (failed : s.waits = true) :
    count [⟨s, [notice]⟩] [] = 1 := by
  simp [count, Thread.waits, failed]

/-- Everything that does not wait leaves the count where it was. -/
theorem quiet_rows_leave_the_count (threads more : List Thread) (loose extra : List Item)
    (quietThreads : ∀ t ∈ more, t.waits = false) (quietItems : ∀ i ∈ extra, i.waits = false) :
    count (threads ++ more) (loose ++ extra) = count threads loose := by
  have : more.countP Thread.waits = 0 := List.countP_eq_zero.mpr fun t mem => by
    simp [quietThreads t mem]
  have : extra.countP Item.waits = 0 := List.countP_eq_zero.mpr fun i mem => by
    simp [quietItems i mem]
  simp [count, List.countP_append, *]

end Attention
