import Proofs.Shared.Basic
import Lean

/-!
# Consolidated `agent`, `process`, and `db` command verb classification

The `agent` tool consolidates session delegation (`new`, `message`) with
read/control verbs (`list`, `sessions`, `read`, `interrupt`, `stop`, `resume`,
`help`). The `process` tool consolidates background spawning (`spawn`) with
bounded waiting (`wait`), inspection (`list`, `read`), cancellation (`cancel`),
and `help`. The `db` tool consolidates DefraDB `schema`, `query`, `mutate`,
`p2p`, and `help`.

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

inductive DbVerb where
  | help
  | schema
  | query
  | mutate
  | p2p
  | unknown
  deriving DecidableEq, Repr

def DbVerb.toWire : DbVerb → String
  | .help => "help"
  | .schema => "schema"
  | .query => "query"
  | .mutate => "mutate"
  | .p2p => "p2p"
  | .unknown => "unknown"

def classifyDbArgv (argv : List String) : DbVerb :=
  if isHelpArgv argv then .help
  else match argv with
  | "schema" :: _ => .schema
  | "query" :: _ => .query
  | "mutate" :: _ => .mutate
  | "p2p" :: _ => .p2p
  | _ => .unknown

/-- Read-only `db schema` inspection aliases rewritten to their canonical
`collection` / `version` read forms before dispatch and read-footprint
classification. Intentionally covers only the common plural/inspection forms
(`collections`, `collections list|get|describe|show`, `collection describe|show`,
`versions list`); other mistakes (`collection inspect`, bare `versions`,
`versions get`) stay on the argument-correction path. Every mutation (`create`,
`update`, `materialize`, `empty`, `remove`, `activate`, `view`, `migration`,
`batch`) stays strictly unrewritten. -/
def normalizeSchemaReadAlias : List String → List String
  | ["collections"] => ["collection", "list"]
  | ["collections", "list"] => ["collection", "list"]
  | ["collections", "get"] => ["collection", "get"]
  | ["collections", "get", name] => ["collection", "get", name]
  | ["collections", "describe"] => ["collection", "get"]
  | ["collections", "describe", name] => ["collection", "get", name]
  | ["collections", "show"] => ["collection", "get"]
  | ["collections", "show", name] => ["collection", "get", name]
  | ["collection", "describe"] => ["collection", "get"]
  | ["collection", "describe", name] => ["collection", "get", name]
  | ["collection", "show"] => ["collection", "get"]
  | ["collection", "show", name] => ["collection", "get", name]
  | ["versions", "list"] => ["version", "list"]
  | ["versions", "list", name] => ["version", "list", name]
  | rest => rest

/-- Read-only `db schema` subcommands (listing, inspecting, or previewing without
mutating schema state). All schema mutations and `batch` stay barrier-scoped. -/
def schemaSubcommandIsRead (rest : List String) : Bool :=
  match normalizeSchemaReadAlias rest with
  | "collection" :: "list" :: _ => true
  | "collection" :: "get" :: _ => true
  | "version" :: "list" :: _ => true
  | "version" :: "get" :: _ => true
  | "collection" :: "preview" :: _ => true
  | "version" :: "preview" :: _ => true
  | "view" :: "list" :: _ => true
  | "view" :: "preview" :: _ => true
  | "migration" :: "preview" :: _ => true
  | _ => false

theorem schema_read_alias_is_idempotent (rest : List String) :
    normalizeSchemaReadAlias (normalizeSchemaReadAlias rest) = normalizeSchemaReadAlias rest := by
  fun_cases normalizeSchemaReadAlias rest <;> simp [normalizeSchemaReadAlias]

theorem schema_read_alias_only_produces_reads (rest : List String)
    (h : normalizeSchemaReadAlias rest ≠ rest) :
    schemaSubcommandIsRead rest = true := by
  fun_cases normalizeSchemaReadAlias rest
  all_goals first | rfl | exact absurd (by simp [normalizeSchemaReadAlias, *]) h

/-- Read-only `db p2p` subcommands (status, discovery, pairing inspection/preview,
enrollment observation). Every mutating P2P verb stays barrier-scoped. -/
def p2pSubcommandIsRead : List String → Bool
  | ["status"] => true
  | ["network", "list"] => true
  | "network" :: "get" :: _ => true
  | ["pairings", "list"] => true
  | "pairings" :: "get" :: _ => true
  | "pairings" :: "preview" :: _ => true
  | ["enrollment", "pending"] => true
  | ["enrollment", "history"] => true
  | _ => false

/-- Pure read/help `db` invocations may execute in parallel read batches.
`mutate` and unknown commands are never read-footprint; `schema` and `p2p`
are read-footprint only for their read-only subcommands. -/
def dbIsReadFootprint (argv : List String) : Bool :=
  if isHelpArgv argv then true
  else match argv with
  | "query" :: _ => true
  | "schema" :: rest => schemaSubcommandIsRead rest
  | "p2p" :: rest => p2pSubcommandIsRead rest
  | "mutate" :: _ => false
  | _ => false

theorem db_help_is_read_footprint (argv : List String)
    (h : isHelpArgv argv = true) :
    classifyDbArgv argv = .help ∧ dbIsReadFootprint argv = true := by
  simp [classifyDbArgv, dbIsReadFootprint, h]

theorem db_query_is_read_footprint (rest : List String)
    (h : isHelpArgv ("query" :: rest) = false) :
    classifyDbArgv ("query" :: rest) = .query ∧ dbIsReadFootprint ("query" :: rest) = true := by
  simp [classifyDbArgv, dbIsReadFootprint, h]

theorem db_mutate_never_read_footprint (rest : List String)
    (h : isHelpArgv ("mutate" :: rest) = false) :
    classifyDbArgv ("mutate" :: rest) = .mutate ∧ dbIsReadFootprint ("mutate" :: rest) = false := by
  simp [classifyDbArgv, dbIsReadFootprint, h]

theorem db_unknown_never_read_footprint (argv : List String)
    (h : classifyDbArgv argv = .unknown) :
    dbIsReadFootprint argv = false := by
  unfold classifyDbArgv at h
  unfold dbIsReadFootprint
  split at h
  · cases h
  · rename_i hNotHelp
    simp only [hNotHelp, Bool.false_eq_true, ↓reduceIte]
    cases argv with
    | nil => rfl
    | cons head tail =>
      by_cases h1 : head = "schema"
      · subst h1; simp at h
      · by_cases h2 : head = "query"
        · subst h2; simp at h
        · by_cases h3 : head = "mutate"
          · subst h3; simp at h
          · by_cases h4 : head = "p2p"
            · subst h4; simp at h
            · simp [h1, h2, h3, h4]

end ToolPolicy.CommandVerbs
