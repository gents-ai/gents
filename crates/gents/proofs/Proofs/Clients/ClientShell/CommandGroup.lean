/-! What becomes of the process group of a `!` command the shell runs, from how
far the shell's close has gone. The close only advances: it hangs the recorded
groups up, then kills them. `tla/ProcessGroupEnd.tla` takes these decisions and
owns their interleaving with the processes. -/

namespace ClientShell.CommandGroup

inductive Closing where
  | no | hungUp | killing
  deriving DecidableEq, Repr

/-- What becomes of a recorded group whose run, its leader exited or ended,
asks to let it go. `held`: the group stays recorded and the run asks again.
`kill`: the run ends the group whole before it forgets it. -/
inductive LetGo where
  | forgotten | held | kill
  deriving DecidableEq, Repr

/-- `lives` is whether a process of the group still runs. After a hang-up it has
the rest of the grace to end by itself. -/
def letGo (stage : Closing) (lives : Bool) : LetGo :=
  match stage with
  | .no => .forgotten
  | .hungUp => if lives then .held else .forgotten
  | .killing => .kill

/-- Whether a command may run. Asked before it is spawned and again once its
group is recorded: a group recorded after the close began is ended whole. -/
def admits (stage : Closing) : Bool :=
  stage == .no

theorem killing_forgets_nothing (lives : Bool) : letGo .killing lives ≠ .forgotten := by
  cases lives <;> decide

theorem a_hung_up_live_group_is_held : letGo .hungUp true = .held := rfl

theorem without_a_close_a_group_is_forgotten (lives : Bool) : letGo .no lives = .forgotten := rfl

theorem only_a_hung_up_live_group_is_held (stage : Closing) (lives : Bool) :
    letGo stage lives = .held ↔ stage = .hungUp ∧ lives = true := by
  cases stage <;> cases lives <;> decide

theorem a_command_runs_only_before_the_close (stage : Closing) :
    admits stage = true ↔ stage = .no := by
  cases stage <;> decide

end ClientShell.CommandGroup
