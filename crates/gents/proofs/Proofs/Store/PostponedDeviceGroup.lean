/-! # Postponed device-group admission after a Vera backup promotion

A shared home's device that was active before another device took over can
restart as a backup holding voided requests (`owed_replays > 0`). While those
requests are owed, its Vera provider refuses certified reads of the policies
they touch, so its membership in the account's device group is deferred behind
`PostponedDeviceGroup::settle`.

When the backup later promotes to active:
1. `hosted.is_active()` flips to `true` immediately.
2. The provider's `Follow` deferral (`owed_replays > 0`) clears only once a
   provider call runs `terms::check_with` after the light client observes the
   new active term.

Therefore:
- `beforeProbe`: wait without hammering `admit` while the device is still a
  backup with owed replays; once it is active (or owes nothing), probe `admit`
  so `terms::check_with` can reconcile.
- `afterRefusal`: if `admit` fails while the provider still reports
  `owed_replays > 0`, sleep and retry even if `hosted.is_active()` is already
  `true`; once `owed_replays == 0`, any refusal fails closed. -/

namespace PostponedDeviceGroup

inductive BeforeProbe
  | wait
  | probe
  deriving DecidableEq, Repr

inductive AfterRefusal
  | retry
  | fail
  deriving DecidableEq, Repr

/-- Whether `PostponedDeviceGroup::settle` sleeps or probes `admit`. -/
def beforeProbe (hostedActive providerOwes : Bool) : BeforeProbe :=
  if !hostedActive && providerOwes then .wait else .probe

set_option linter.unusedVariables false in
/-- Whether `PostponedDeviceGroup::settle` retries after `admit` returns an
error, or fails closed. -/
def afterRefusal (hostedActive providerOwes : Bool) : AfterRefusal :=
  if providerOwes then .retry else .fail

theorem backup_owing_waits :
    beforeProbe false true = .wait := by
  decide

theorem active_device_always_probes (providerOwes : Bool) :
    beforeProbe true providerOwes = .probe := by
  cases providerOwes <;> decide

theorem refusal_while_provider_owes_retries_even_when_active (hostedActive : Bool) :
    afterRefusal hostedActive true = .retry := by
  cases hostedActive <;> decide

theorem refusal_once_clear_fails_closed (hostedActive : Bool) :
    afterRefusal hostedActive false = .fail := by
  cases hostedActive <;> decide

end PostponedDeviceGroup
