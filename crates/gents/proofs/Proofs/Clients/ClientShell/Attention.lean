/-! Whether the desktop marks its menu bar icon because something waits on
the person (`ui/lib/attention.ts`, set by `hooks/menuBarMark.ts`).

The mark is calm: work that just finished is no reason to come back. It
lights while a top-level session failed and that failure has not been on
screen here, or while an open mailbox item that asks something of the
person, a question among them, arrived after this device started keeping
what it opened and has not been opened here. Looking clears it: a session
on screen is seen (`SessionShown.keepsSeen`), and so are the questions it
asked and the notices that it failed or finished; an item opened is
opened. -/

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

/-- A mailbox item waits on the person while it is open (`pending`), is not a
notice that work finished (`notice`, the Mailbox's done items, which ask
nothing), has not been opened here, and arrived after this device started
keeping what it opened (`fresh`): history from before is not news. -/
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

end Attention
