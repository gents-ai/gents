import Proofs.Shared.ToolPolicy.Presentation
import Proofs.Shared.ToolPolicy.CommandVerbs
import Proofs.Shared.AccountRotation.Policy
import Proofs.Shared.AccountRotation.Pool
import Proofs.Shared.CompletionRetry.OutputObligation
import Proofs.Conformance.Family

namespace AccountRotation

deriving instance Lean.ToJson for Family, Claim, Overage, LiveLimitStatus, Tier,
  CursorAction, CapStatus, SessionMapAction, Reselection

attribute [conformance_function] Claim.binds Overage.serves tierOfStatus Tier.rank
  cursorAction sessionMapAction markRotatedOnFailure

end AccountRotation

namespace CompletionRetry.OutputObligation

structure GateConfiguration where
  obligations : List ConfiguredObligation

deriving instance Lean.ToJson for ConfiguredObligation, TerminalHandling, TerminalAnswer
deriving instance Lean.ToJson for GateConfiguration

@[conformance_family]
def loopTerminal : Conformance.Family GateConfiguration TerminalAnswer where
  inputs := terminalAnswerCases.map fun obligations => { obligations }
  model := fun configuration => terminalAnswer configuration.obligations

end CompletionRetry.OutputObligation

namespace ToolPresentation

deriving instance Lean.ToJson for Origin, AdmissionDecision

attribute [conformance_function] admissionDecision effectiveHidden configurationValid
  listedAfterWiring

@[conformance_family]
def gateways : Conformance.Family String Bool where
  inputs := ["script", "load_skill", "process", "agent", "config", "read_file",
    "bash_unrestricted", "spawn_process", "db", "workflow",
    "Script", "process_extra", ""]
  model := isGateway

@[conformance_family]
def defaults : Conformance.Family String Bool where
  inputs := [ "config", "grep", "glob",
    "db",
    "sessions", "goal", "mailbox", "memory",
    "web_search", "web_fetch", "web_crawl", "browser_exec",
    "charts", "data_tables", "provider_limits", "ask",
    "list_files", "read", "write", "edit", "bash",
    "read_file", "write_file", "edit_file", "bash_unrestricted",
    "agent", "process", "script", "load_skill",
    "workflow", "context_budget", "p2p", "Charts", "DB",
    "gents/charts", "chart", ""]
  model := defaultHidden

@[conformance_family]
def pluginDefaults : Conformance.Family String Bool where
  inputs := [ "script", "load_skill", "process", "agent",
    "darwin", "decision", "workflow", "charts", "web_search",
    "custom_pack", "Script", "" ]
  model := defaultHiddenPlugin

end ToolPresentation

namespace ToolPolicy.CommandVerbs

structure AgentVerbOutput where
  verb : String
  isSessionMessage : Bool
  isAgentNew : Bool
  isReadFootprint : Bool
  deriving Lean.ToJson

@[conformance_family]
def agentVerbs : Conformance.Family (List String) AgentVerbOutput where
  inputs :=
    [ []
    , ["help"]
    , ["help", "new"]
    , ["new", "--help"]
    , ["new", "-h"]
    , ["message", "help"]
    , ["list"]
    , ["new", "engineer"]
    , ["new"]
    , ["message", "s1"]
    , ["sessions"]
    , ["read", "s1"]
    , ["interrupt", "s1"]
    , ["stop", "s1"]
    , ["resume", "s1"]
    , ["unknown"] ]
  model := fun argv =>
    let verb := classifyAgentArgv argv
    { verb := verb.toWire
      isSessionMessage := agentIsSessionMessage verb
      isAgentNew := agentIsNew verb
      isReadFootprint := agentIsReadFootprint verb }

structure ProcessVerbOutput where
  verb : String
  maySpawnBackground : Bool
  isWaitControl : Bool
  isReadFootprint : Bool
  deriving Lean.ToJson

@[conformance_family]
def processVerbs : Conformance.Family (List String) ProcessVerbOutput where
  inputs :=
    [ []
    , ["help"]
    , ["help", "spawn"]
    , ["spawn", "--help"]
    , ["wait", "-h"]
    , ["spawn", "help"]
    , ["spawn", "bash"]
    , ["spawn"]
    , ["wait", "spawned:1"]
    , ["read", "spawned:1"]
    , ["list"]
    , ["cancel", "spawned:1"]
    , ["unknown"] ]
  model := fun argv =>
    let verb := classifyProcessArgv argv
    { verb := verb.toWire
      maySpawnBackground := processMaySpawnBackground verb
      isWaitControl := processIsWaitControl verb
      isReadFootprint := processIsReadFootprint verb }

structure DbVerbOutput where
  verb : String
  isReadFootprint : Bool
  deriving Lean.ToJson

@[conformance_family]
def dbVerbs : Conformance.Family (List String) DbVerbOutput where
  inputs :=
    [ []
    , ["help"]
    , ["help", "query"]
    , ["help", "mutate"]
    , ["help", "schema"]
    , ["help", "p2p"]
    , ["schema", "help"]
    , ["p2p", "help", "enrollment"]
    , ["mutate", "create", "--help"]
    , ["p2p", "status", "-h"]
    , ["query"]
    , ["query", "fields"]
    , ["query", "find"]
    , ["query", "count"]
    , ["query", "search"]
    , ["query", "explain"]
    , ["mutate"]
    , ["mutate", "preview", "create"]
    , ["mutate", "create"]
    , ["mutate", "update"]
    , ["mutate", "delete"]
    , ["schema", "collection", "list"]
    , ["schema", "collection", "get", "Invoice"]
    , ["schema", "collections"]
    , ["schema", "collections", "list"]
    , ["schema", "collections", "get", "Invoice"]
    , ["schema", "collections", "describe", "Invoice"]
    , ["schema", "collections", "show", "Invoice"]
    , ["schema", "collection", "describe", "Invoice"]
    , ["schema", "collection", "show", "Invoice"]
    , ["schema", "collection", "preview", "create"]
    , ["schema", "collection", "create"]
    , ["schema", "collections", "create"]
    , ["schema", "collection", "update", "Invoice"]
    , ["schema", "collection", "materialize", "Invoice"]
    , ["schema", "collection", "empty", "Invoice"]
    , ["schema", "collection", "remove", "Invoice"]
    , ["schema", "collections", "remove", "Invoice"]
    , ["schema", "version", "list"]
    , ["schema", "versions", "list"]
    , ["schema", "versions", "list", "Invoice"]
    , ["schema", "version", "get", "v1"]
    , ["schema", "version", "preview", "activate", "v1"]
    , ["schema", "version", "activate", "v1"]
    , ["schema", "versions", "activate", "v1"]
    , ["schema", "view", "list"]
    , ["schema", "view", "preview", "create"]
    , ["schema", "view", "create"]
    , ["schema", "migration", "preview", "set"]
    , ["schema", "migration", "set"]
    , ["schema", "batch"]
    , ["schema", "unknown"]
    , ["p2p", "status"]
    , ["p2p", "network", "list"]
    , ["p2p", "network", "get", "peer1"]
    , ["p2p", "pairings", "list"]
    , ["p2p", "pairings", "get", "peer1"]
    , ["p2p", "pairings", "preview", "peer1"]
    , ["p2p", "pairings", "apply", "peer1"]
    , ["p2p", "pairings", "revoke", "peer1"]
    , ["p2p", "enrollment", "pending"]
    , ["p2p", "enrollment", "history"]
    , ["p2p", "enrollment", "offer"]
    , ["p2p", "enrollment", "request"]
    , ["p2p", "enrollment", "approve", "req1"]
    , ["p2p", "enrollment", "deny", "req1"]
    , ["p2p", "enrollment", "revoke", "req1"]
    , ["p2p", "enrollment", "renewal-policy"]
    , ["p2p", "unknown"]
    , ["unknown"] ]
  model := fun argv =>
    let verb := classifyDbArgv argv
    { verb := verb.toWire
      isReadFootprint := dbIsReadFootprint argv }

@[conformance_family]
def schemaReadAliases : Conformance.Family (List String) (List String) where
  inputs :=
    [ []
    , ["collections"]
    , ["collections", "list"]
    , ["collections", "get"]
    , ["collections", "get", "Invoice"]
    , ["collections", "describe"]
    , ["collections", "describe", "Invoice"]
    , ["collections", "show"]
    , ["collections", "show", "Invoice"]
    , ["collection", "describe"]
    , ["collection", "describe", "Invoice"]
    , ["collection", "show"]
    , ["collection", "show", "Invoice"]
    , ["versions", "list"]
    , ["versions", "list", "Invoice"]
    , ["collection", "list"]
    , ["collection", "get", "Invoice"]
    , ["collections", "create"]
    , ["collections", "update", "Invoice"]
    , ["collections", "remove", "Invoice"]
    , ["collections", "materialize", "Invoice"]
    , ["collections", "empty", "Invoice"]
    , ["collections", "add"]
    , ["collections", "delete", "Invoice"]
    , ["collection", "add"]
    , ["collection", "delete", "Invoice"]
    , ["versions", "activate", "v1"]
    , ["views", "create"]
    , ["migrations", "set"]
    , ["batch"]
    , ["versions"]
    , ["versions", "get", "v1"]
    , ["collection", "inspect", "Invoice"]
    , ["collections", "list", "extra"]
    , ["collections", "get", "Invoice", "extra"] ]
  model := normalizeSchemaReadAlias

end ToolPolicy.CommandVerbs
