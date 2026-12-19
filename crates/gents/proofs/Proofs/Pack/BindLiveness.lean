/-! # Plugin bind folder liveness

A private bind folder is owned by the live `BoundDir` that created it, which
holds an OS lock beside the folder for its lifetime. Sweeping after the grace
window removes only a folder whose owning lock is no longer held. Age alone
never removes a live binding, and a fresh folder stays until its grace window
passes. -/

namespace Pack.BindLiveness

inductive SweepAction where
  | keep
  | remove
  deriving DecidableEq, Repr

def sweepAction (olderThanThreshold ownerAlive : Bool) : SweepAction :=
  if ownerAlive then .keep
  else if olderThanThreshold then .remove
  else .keep

theorem live_binding_never_removed (olderThanThreshold : Bool) :
    sweepAction olderThanThreshold true = .keep := by
  cases olderThanThreshold <;> rfl

theorem fresh_binding_never_removed (ownerAlive : Bool) :
    sweepAction false ownerAlive = .keep := by
  cases ownerAlive <;> rfl

theorem expired_owner_removed (olderThanThreshold : Bool) :
    sweepAction olderThanThreshold false =
      if olderThanThreshold then .remove else .keep := by
  cases olderThanThreshold <;> rfl

end Pack.BindLiveness
