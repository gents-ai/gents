/-! Which view of the desktop app comes forward when the person asks for the
app itself rather than a place in it: launching it again while it runs,
clicking its Dock icon, or Open Gents in the menu bar menu (`launch_view` in
`apps/gents-desktop/src-tauri/src/bridge/focus.rs`), and whether a Dock click
brings a view forward at all (`reopen_brings_a_view` in `window_close.rs`). A
clicked notification chooses its own view, and a place opened in the main
view brings the main view.

The app's views are the main view and the windows the person opened beside
it, as native tabs or windows; a plugin's own window shows one page and is
never the view that comes forward. -/

namespace ClientShell.ViewForward

/-- The view that comes forward: the main view, or the view the person used
last. -/
inductive Forward where
  | main
  | last
  deriving DecidableEq, Repr

/-- `mainClosed`: the person closed the main view, which stays out of sight
while other windows stay open. With the menu bar icon hidden, these ways are
the only ones back to it, so a closed main view comes back first.
`lastOpen`: the view that had focus last is still open and is a view of the
app, not a plugin's own window.

External premise: the shell remembers the view that had focus last from the
system's focus events, and only macOS reports them to it; elsewhere the main
view comes forward.

External premise: `mainClosed` is the shell's own record of the person's
close, since a native tab that is not selected also reports itself hidden. -/
def comesForward (mainClosed lastOpen : Bool) : Forward :=
  if !mainClosed && lastOpen then .last else .main

/-- A main view the person closed comes back first, whichever view was used
last. -/
theorem a_closed_main_view_comes_back_first (lastOpen : Bool) :
    comesForward true lastOpen = .main := by
  cases lastOpen <;> rfl

/-- The main view comes forward once the view used last is gone. -/
theorem main_comes_forward_once_the_last_view_is_gone (mainClosed : Bool) :
    comesForward mainClosed false = .main := by
  cases mainClosed <;> rfl

/-- Whether a click on the Dock icon brings a view forward (`comesForward`
chooses which). `anyVisible`: a window of the app shows. `mainClosed`: as for
`comesForward`. It acts when no window shows, and when the person closed the
main view while another window stays open, since with the menu bar icon hidden
the Dock is the only way back to it. A window in sight otherwise keeps its
focus: the system brings it forward itself.

External premise: macOS reports a Dock click to the shell with whether any of
the app's windows is visible. -/
def reopenActs (anyVisible mainClosed : Bool) : Bool :=
  !anyVisible || mainClosed

/-- A Dock click with nothing in sight always brings a view forward. -/
theorem the_dock_brings_a_view_when_none_shows (mainClosed : Bool) :
    reopenActs false mainClosed = true := by
  cases mainClosed <;> rfl

/-- A Dock click brings the main view back once the person closed it, even
beside a window in sight. -/
theorem the_dock_brings_back_a_closed_main_view (anyVisible : Bool) :
    reopenActs anyVisible true = true := by
  cases anyVisible <;> rfl

/-- A window in sight beside a main view that was not closed keeps its
focus. -/
theorem a_window_in_sight_keeps_its_focus : reopenActs true false = false := rfl

/-- The view used last comes forward exactly while it is open and the main
view was not closed. -/
theorem the_last_view_comes_forward_iff (mainClosed lastOpen : Bool) :
    comesForward mainClosed lastOpen = .last ↔ mainClosed = false ∧ lastOpen = true := by
  cases mainClosed <;> cases lastOpen <;> simp [comesForward]

end ClientShell.ViewForward
