/-! When the desktop app may tell the person through the system's
notifications, and when it may ask the system for permission
(`ui/lib/notify/permission.ts`, used by `ui/lib/notify/watch.ts` and the
Notifications settings).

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
phones or tablets). `offered`: this device already offered to turn them on.

External premise: Not now leaves the system unasked, and a browser whose own
prompt was dismissed still reports `default`, so the permission alone cannot
tell an offer the person turned down from one never made; `offered` is what
keeps either from being offered again. -/
def notifyDue (supported : Bool) (permission : Permission) (offered : Bool) : Due :=
  if !supported then .drop
  else match permission with
    | .granted => .tell
    | .denied => .drop
    | .default => if offered then .drop else .offer

/-- Whether the app asks the system for permission now. `turnOn`: the person
pressed Turn on, in the offer or in Settings; showing the offer, opening
Settings or a notification falling due are not it. -/
def asksSystem (supported : Bool) (permission : Permission) (turnOn : Bool) : Bool :=
  supported && permission == .default && turnOn

/-- The system is told only with its permission, on a platform that has it. -/
theorem told_only_when_granted (supported : Bool) (permission : Permission) (offered : Bool) :
    notifyDue supported permission offered = .tell ↔
      supported = true ∧ permission = .granted := by
  cases supported <;> cases permission <;> cases offered <;> simp [notifyDue]

/-- The offer is made exactly when a supported platform was never asked and
this device never offered. -/
theorem offered_only_before_asking_and_once (supported : Bool) (permission : Permission)
    (offered : Bool) :
    notifyDue supported permission offered = .offer ↔
      supported = true ∧ permission = .default ∧ offered = false := by
  cases supported <;> cases permission <;> cases offered <;> simp [notifyDue]

/-- A denial is final for the app: nothing is told or offered again. -/
theorem a_denial_drops_everything (supported offered : Bool) :
    notifyDue supported .denied offered = .drop := by
  cases supported <;> rfl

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

/-- Turn on asks only where a device that never offered would offer: a
platform that tells or drops what falls due has nothing to ask. -/
theorem asking_happens_only_where_the_offer_is_made (supported : Bool)
    (permission : Permission) :
    asksSystem supported permission true = true →
      notifyDue supported permission false = .offer := by
  cases supported <;> cases permission <;> simp [asksSystem, notifyDue]

end ClientShell.NotifyPermission
