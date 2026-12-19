/-! Whether the selected session is on screen, and so whether the desktop
keeps its seen mark (`hooks/sessionShown.ts`, `keepSeen` in
`hooks/desktopApp.ts`) and stays quiet about it (`onScreen` in
`ui/lib/notify/watch.ts`).

A window shows one page at a time, at any width: going from a session to the
sessions list, the mailbox or settings leaves the session selected but out of
sight. The seen mark follows the selected session only while it is on screen
and the window is visible, so a reply that lands while another page is open
reads as new, and is told. -/

namespace SessionShown

/-- The page a window shows: the session's own page, or any other. -/
inductive Page where
  | session
  | other
  deriving DecidableEq, Repr

/-- External premise: the desktop draws one page per route (`RouteScreen` in
`App.tsx`); no page keeps the selected session beside it. -/
def shown (page : Page) : Bool :=
  page == .session

/-- Whether the seen mark is set to the selected session's latest work now:
the window is visible, the session is on screen, and the list holds it. -/
def keepsSeen (visible : Bool) (page : Page) (listed : Bool) : Bool :=
  visible && shown page && listed

/-- A window showing another page never marks the selected session seen, so
a reply landing then reads as new. -/
theorem another_page_never_marks_it_seen (visible listed : Bool) :
    keepsSeen visible .other listed = false := by
  cases visible <;> rfl

/-- A visible window showing the selected session keeps it seen. -/
theorem the_shown_session_is_seen : keepsSeen true .session true = true := rfl

end SessionShown
