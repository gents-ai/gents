/-! When the desktop app may tell the person through the system's
notifications, and when it may ask the system for permission
(`ui/lib/notify/permission.ts`, used by `ui/lib/notify/pace.ts` for the app's
own notices and packs' notices, and by the Notifications settings).

Every window of the desktop app runs the app, so each one sees the same event.
This decision is one window's: it tells or offers only if that window speaks
for the event and no window that would show the event itself is in front, so a
person looking at such a window is not told through the system. That one event
is told once rests on the premise on `notifyDue` that at most one window of an
app instance speaks for it.

A notification falls due while the window is in the background. The system's
permission request is a prompt the person must understand, so the app never
raises it from the background: before the person was ever asked, the app
offers in its own window, once, the next time the person comes back, and only
the person's Turn on (in that offer or in Settings) asks the system. -/

namespace ClientShell.NotifyPermission

/-- The system's answer for this app, as the platform reports it. -/
inductive Permission where
  | granted
  | denied
  | default
  deriving DecidableEq, Repr

/-- What a notification that fell due in the background becomes: told
through the system, offered in the app when the person comes back, or
dropped. -/
inductive Due where
  | tell
  | offer
  | drop
  deriving DecidableEq, Repr

/-- `supported`: the platform can show system notifications at all (not on
phones or tablets). `offered`: this device already offered to turn them on, or
the person pressed Turn on in Settings.
`speaks`: this window is the one that tells about the event: the main window
for the app's own events and for a plugin without a window of its own, the
plugin's own window while it is open, and a browser tab for itself.
`appInFront`: a window of the app that would show the event itself has focus.
For the app's own events that is the main window or another view of the app;
a plugin's own window shows one page, never the fleet, so it does not count.
For a plugin's notice any window of the app counts, since the one in front
shows the notice in the app.

External premise: at most one window of an app instance speaks for an event.
The desktop shell names its windows by label, and the speaker is chosen from
the labels (the main window, or the plugin's own window while the shell
reports it open). Each browser tab is an app instance of its own, so every
open tab speaks and tells the event once more.

External premise: Not now leaves the system unasked, and a browser whose own
prompt was dismissed still reports `default`, so the permission alone cannot
tell an offer the person turned down from one never made; `offered` is what
keeps either from being offered again.

External premise: the desktop shell answers `appInFront` from the focus of
every window it holds, a hidden window having none, and tells a plugin's own
window from the app's views by its label. -/
def notifyDue (supported : Bool) (permission : Permission) (offered : Bool)
    (speaks : Bool) (appInFront : Bool) : Due :=
  if !speaks || appInFront then .drop
  else if !supported then .drop
  else match permission with
    | .granted => .tell
    | .denied => .drop
    | .default => if offered then .drop else .offer

/-- Whether the app asks the system for permission now. `turnOn`: the person
pressed Turn on, in the offer or in Settings; showing the offer, opening
Settings or a notification falling due are not it. -/
def asksSystem (supported : Bool) (permission : Permission) (turnOn : Bool) : Bool :=
  supported && permission == .default && turnOn

/-- The system is told only with its permission, on a platform that has it,
by the window that speaks, while the app is in the background. -/
theorem told_only_when_granted (supported : Bool) (permission : Permission) (offered : Bool)
    (speaks appInFront : Bool) :
    notifyDue supported permission offered speaks appInFront = .tell ↔
      supported = true ∧ permission = .granted ∧ speaks = true ∧ appInFront = false := by
  cases supported <;> cases permission <;> cases offered <;> cases speaks <;>
    cases appInFront <;> simp [notifyDue]

/-- In one window, nothing is told or offered unless the window speaks for the
event and no window that would show it itself is in front. With the premise on
`notifyDue` that at most one window speaks, an event is told at most once per
app instance. -/
theorem told_only_by_the_speaker_in_the_background (supported : Bool)
    (permission : Permission) (offered speaks appInFront : Bool) :
    notifyDue supported permission offered speaks appInFront ≠ .drop →
      speaks = true ∧ appInFront = false := by
  cases speaks <;> cases appInFront <;> simp [notifyDue]

/-- The offer is made exactly when a supported platform was never asked, this
device never offered, and the speaking window finds the app in the
background. -/
theorem offered_only_before_asking_and_once (supported : Bool) (permission : Permission)
    (offered speaks appInFront : Bool) :
    notifyDue supported permission offered speaks appInFront = .offer ↔
      supported = true ∧ permission = .default ∧ offered = false ∧ speaks = true ∧
        appInFront = false := by
  cases supported <;> cases permission <;> cases offered <;> cases speaks <;>
    cases appInFront <;> simp [notifyDue]

/-- A denial is final for the app: nothing is told or offered again. -/
theorem a_denial_drops_everything (supported offered speaks appInFront : Bool) :
    notifyDue supported .denied offered speaks appInFront = .drop := by
  cases supported <;> cases speaks <;> cases appInFront <;> rfl

/-- Without the person's Turn on nothing asks the system: not a notification
falling due, not the offer being shown, not Settings opening. -/
theorem only_turn_on_asks (supported : Bool) (permission : Permission) (turnOn : Bool) :
    asksSystem supported permission turnOn = true → turnOn = true := by
  cases turnOn <;> simp [asksSystem]

/-- Turn on asks only a supported platform that has not answered yet, so a
granted or denied permission is never asked again. -/
theorem turn_on_asks_only_the_unasked (supported : Bool) (permission : Permission)
    (turnOn : Bool) :
    asksSystem supported permission turnOn = true ↔
      supported = true ∧ permission = .default ∧ turnOn = true := by
  cases supported <;> cases permission <;> cases turnOn <;> simp [asksSystem]

/-- Turn on asks only where a device that never offered would offer, in the
speaking window with the app in the background: a platform that tells or drops
what falls due has nothing to ask. -/
theorem asking_happens_only_where_the_offer_is_made (supported : Bool)
    (permission : Permission) :
    asksSystem supported permission true = true →
      notifyDue supported permission false true false = .offer := by
  cases supported <;> cases permission <;> simp [asksSystem, notifyDue]

end ClientShell.NotifyPermission
