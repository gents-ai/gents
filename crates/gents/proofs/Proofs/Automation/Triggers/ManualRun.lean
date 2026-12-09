/-! Firing one Task now, on a person's or an Agent's request. Every client
reaches the one handler: it decides whether the Task may run, which Task a
Schedule names, and how the session the fire opens is titled. -/

namespace Triggers.ManualRun

/-- A Task or Agent as read under the selected node. A document another node
owns under the same name is `missing`. -/
inductive Presence where
  | missing
  | disabled
  | enabled
  deriving DecidableEq, Repr

inductive RunDecision where
  | run
  | taskMissing
  | taskDisabled
  | agentMissing
  | agentDisabled
  deriving DecidableEq, Repr

/-- A Task runs when it is enabled, and if it is an agent Task its Agent is
enabled too. The Task is judged first, so a refusal names the document the
caller chose; an enabled command Task runs on the Node without an Agent. -/
def runDecision (task agent : Presence) (command : Bool) : RunDecision :=
  match task, command, agent with
  | .missing, _, _ => .taskMissing
  | .disabled, _, _ => .taskDisabled
  | .enabled, true, _ => .run
  | .enabled, false, .missing => .agentMissing
  | .enabled, false, .disabled => .agentDisabled
  | .enabled, false, .enabled => .run

theorem run_requires_enabled_task_and_agent_when_not_command
    (task agent : Presence) (command : Bool)
    (h : runDecision task agent command = .run) :
    task = .enabled ∧ (command = true ∨ agent = .enabled) := by
  cases task <;> cases agent <;> cases command <;> simp_all [runDecision]

/-- A command Task runs a host command on the Node with no Agent, no session
and no prompt template, so a manual run accepts neither session options nor
template arguments. -/
def commandOptionsAllowed (hasSession hasContinue hasArgs : Bool) : Bool :=
  !hasSession && !hasContinue && !hasArgs

theorem command_run_rejects_session_and_args (hasSession hasContinue hasArgs : Bool)
    (h : commandOptionsAllowed hasSession hasContinue hasArgs = true) :
    hasSession = false ∧ hasContinue = false ∧ hasArgs = false := by
  cases hasSession <;> cases hasContinue <;> cases hasArgs <;> simp_all [commandOptionsAllowed]

inductive Matches where
  | none
  | one
  | many
  deriving DecidableEq, Repr

inductive ScheduleDecision where
  | run
  | scheduleMissing
  | scheduleAmbiguous
  | noEnabledTrigger
  /-- Several enabled Triggers share the Schedule; the caller names a Task. -/
  | manyEnabledTriggers
  deriving DecidableEq, Repr

/-- Running a Schedule now runs the Task of its one enabled Trigger. -/
def scheduleDecision (schedules enabledTriggers : Matches) : ScheduleDecision :=
  match schedules, enabledTriggers with
  | .none, _ => .scheduleMissing
  | .many, _ => .scheduleAmbiguous
  | .one, .none => .noEnabledTrigger
  | .one, .many => .manyEnabledTriggers
  | .one, .one => .run

theorem schedule_run_is_unambiguous (schedules enabledTriggers : Matches)
    (h : scheduleDecision schedules enabledTriggers = .run) :
    schedules = .one ∧ enabledTriggers = .one := by
  cases schedules <;> cases enabledTriggers <;> simp_all [scheduleDecision]

inductive TitleKind where
  /-- The fire joins a session that already has its title. -/
  | unchanged
  /-- A new session, titled with the Task's label as a placeholder, as a
  Trigger's fire titles it. -/
  | run
  /-- A new goal-backed session, titled with the Task's label as a placeholder,
  which a retried fire signs again unchanged. -/
  | goal
  deriving DecidableEq, Repr

/-- A manual fire titles the session it opens exactly as a Trigger's fire of
the same Task does, whichever client asked. -/
def sessionTitle (continuesSession goalBacked : Bool) : TitleKind :=
  if continuesSession then .unchanged
  else if goalBacked then .goal
  else .run

theorem continued_session_keeps_its_title (goalBacked : Bool) :
    sessionTitle true goalBacked = .unchanged := rfl

end Triggers.ManualRun
