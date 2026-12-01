import Proofs.Shared.Basic
import Lean

/-!
# Consolidated `agent` and `process` command verb classification

The `agent` tool consolidates session delegation (`new`, `message`) with
read/control verbs (`list`, `sessions`, `read`, `interrupt`, `stop`, `resume`,
`help`). The `process` tool consolidates background spawning (`spawn`) with
bounded waiting (`wait`), inspection (`list`, `read`), cancellation (`cancel`),
and `help`.

Every downstream boundary (session-message background admission, `agent new`
creation receipts, spawned-background parent verification, Goal wait
observation, and read-parallel tool footprint) derives its verb decision from
this pure classifier. Help requests (`help`, `<verb> help`, `--help`, `-h`)
never trigger side-effecting classifications.
-/

namespace ToolPolicy.CommandVerbs

def isHelpArgv (argv : List String) : Bool :=
  match argv with
  | [] => false
  | "help" :: _ => true
  | _ :: "help" :: _ => true
  | _ => argv.any fun word => word == "--help" || word == "-h"

inductive AgentVerb where
  | help
  | list
  | new
  | message
  | sessions
  | read
  | interrupt
  | stop
  | resume
  | unknown
  deriving DecidableEq, Repr

def AgentVerb.toWire : AgentVerb → String
  | .help => "help"
  | .list => "list"
  | .new => "new"
  | .message => "message"
  | .sessions => "sessions"
  | .read => "read"
  | .interrupt => "interrupt"
  | .stop => "stop"
  | .resume => "resume"
  | .unknown => "unknown"

def classifyAgentArgv (argv : List String) : AgentVerb :=
  if isHelpArgv argv then .help
  else match argv with
  | "list" :: _ => .list
  | "new" :: _ => .new
  | "message" :: _ => .message
  | "sessions" :: _ => .sessions
  | "read" :: _ => .read
  | "interrupt" :: _ => .interrupt
  | "stop" :: _ => .stop
  | "resume" :: _ => .resume
  | _ => .unknown

/-- Only `agent new` and `agent message` admit detached background
`SessionMessage` rows; all other verbs run foreground. -/
def agentIsSessionMessage (verb : AgentVerb) : Bool :=
  match verb with
  | .new | .message => true
  | _ => false

/-- Only `agent new` may produce an `AgentNew` session-creation receipt. -/
def agentIsNew (verb : AgentVerb) : Bool :=
  verb == .new

/-- Pure read/help verbs may execute in parallel read batches. -/
def agentIsReadFootprint (verb : AgentVerb) : Bool :=
  match verb with
  | .help | .list | .sessions | .read => true
  | _ => false

theorem agent_help_never_session_message (argv : List String)
    (h : isHelpArgv argv = true) :
    agentIsSessionMessage (classifyAgentArgv argv) = false := by
  simp [classifyAgentArgv, h, agentIsSessionMessage]

theorem agent_read_verbs_never_session_message (verb : AgentVerb)
    (h : agentIsReadFootprint verb = true) :
    agentIsSessionMessage verb = false := by
  cases verb <;> simp_all [agentIsReadFootprint, agentIsSessionMessage]

theorem agent_new_implies_session_message (verb : AgentVerb)
    (h : agentIsNew verb = true) :
    agentIsSessionMessage verb = true := by
  cases verb <;> simp_all [agentIsNew, agentIsSessionMessage]

inductive ProcessVerb where
  | help
  | spawn
  | wait
  | read
  | list
  | cancel
  | unknown
  deriving DecidableEq, Repr

def ProcessVerb.toWire : ProcessVerb → String
  | .help => "help"
  | .spawn => "spawn"
  | .wait => "wait"
  | .read => "read"
  | .list => "list"
  | .cancel => "cancel"
  | .unknown => "unknown"

def classifyProcessArgv (argv : List String) : ProcessVerb :=
  if isHelpArgv argv then .help
  else match argv with
  | "spawn" :: _ => .spawn
  | "wait" :: _ => .wait
  | "read" :: _ => .read
  | "list" :: _ => .list
  | "cancel" :: _ => .cancel
  | _ => .unknown

/-- Only `process spawn` may admit or own a `.spawnedBackground` child row. -/
def processMaySpawnBackground (verb : ProcessVerb) : Bool :=
  verb == .spawn

/-- Only `process wait` is observed as a Goal bounded-wait control. -/
def processIsWaitControl (verb : ProcessVerb) : Bool :=
  verb == .wait

/-- Pure read/help verbs may execute in parallel read batches. -/
def processIsReadFootprint (verb : ProcessVerb) : Bool :=
  match verb with
  | .help | .list | .read => true
  | _ => false

theorem process_help_never_spawns_or_waits (argv : List String)
    (h : isHelpArgv argv = true) :
    processMaySpawnBackground (classifyProcessArgv argv) = false ∧
      processIsWaitControl (classifyProcessArgv argv) = false := by
  simp [classifyProcessArgv, h, processMaySpawnBackground, processIsWaitControl]

theorem process_spawn_and_wait_disjoint (verb : ProcessVerb) :
    !(processMaySpawnBackground verb && processIsWaitControl verb) = true := by
  cases verb <;> rfl

theorem process_read_verbs_never_spawn_or_wait (verb : ProcessVerb)
    (h : processIsReadFootprint verb = true) :
    processMaySpawnBackground verb = false ∧ processIsWaitControl verb = false := by
  cases verb <;> simp_all [processIsReadFootprint, processMaySpawnBackground, processIsWaitControl]

end ToolPolicy.CommandVerbs
