/-! What becomes of the process group of a `!` command the shell runs, from how
far the shell's close and a stop of the command have gone. The close only
advances: it hangs the recorded groups up, then kills them.
`tla/ProcessGroupEnd.tla` takes these decisions and owns their interleaving
with the processes. -/

namespace ClientShell.CommandGroup

inductive Closing where
  | no | hungUp | killing
  deriving DecidableEq, Repr

/-- A stop of the command, whose grace is `pending` or `spent`. A command that
ends by itself was stopped by `no` one. -/
inductive Stop where
  | no | pending | spent
  deriving DecidableEq, Repr

/-- What becomes of a recorded group whose run, its leader exited or ended,
asks to let it go. `held`: the group stays recorded and the run asks again.
`kill`: the run ends the group whole before it forgets it. -/
inductive LetGo where
  | forgotten | held | kill
  deriving DecidableEq, Repr

/-- `lives` is whether a process of the group still runs. What the leader of a
stopped command leaves has the rest of the stop's grace to end by itself, and
after a hang-up a group has the rest of that grace. A command that ended by
itself keeps what it left running. -/
def letGo (stage : Closing) (stop : Stop) (lives : Bool) : LetGo :=
  match stage with
  | .killing => .kill
  | stage =>
    if !lives then .forgotten
    else match stop with
      | .spent => .kill
      | .pending => .held
      | .no => if stage == .hungUp then .held else .forgotten

/-- Whether a command may run. Asked before it is spawned and again once its
group is recorded: a group recorded after the close began is ended whole. -/
def admits (stage : Closing) : Bool :=
  stage == .no

theorem killing_forgets_nothing (stop : Stop) (lives : Bool) :
    letGo .killing stop lives ≠ .forgotten := by
  cases stop <;> cases lives <;> decide

theorem a_command_that_ended_by_itself_keeps_what_it_left (lives : Bool) :
    letGo .no .no lives = .forgotten := by
  cases lives <;> decide

theorem a_stop_forgets_no_live_group (stage : Closing) (stop : Stop) (h : stop ≠ .no) :
    letGo stage stop true ≠ .forgotten := by
  cases stage <;> cases stop <;> simp_all [letGo]

theorem a_group_left_empty_is_forgotten_at_once (stage : Closing) (stop : Stop)
    (h : stage ≠ .killing) : letGo stage stop false = .forgotten := by
  cases stage <;> cases stop <;> simp_all [letGo]

theorem a_spent_stop_never_holds (stage : Closing) (lives : Bool) :
    letGo stage .spent lives ≠ .held := by
  cases stage <;> cases lives <;> decide

theorem only_a_live_group_owed_time_is_held (stage : Closing) (stop : Stop) (lives : Bool) :
    letGo stage stop lives = .held ↔
      lives = true ∧ stage ≠ .killing ∧ (stop = .pending ∨ (stop = .no ∧ stage = .hungUp)) := by
  cases stage <;> cases stop <;> cases lives <;> decide

theorem a_command_runs_only_before_the_close (stage : Closing) :
    admits stage = true ↔ stage = .no := by
  cases stage <;> decide

end ClientShell.CommandGroup
