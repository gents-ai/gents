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
    "bash_unrestricted", "spawn_process", "schema", "workflow", "query",
    "Script", "process_extra", ""]
  model := isGateway

@[conformance_family]
def defaults : Conformance.Family String Bool where
  inputs := [ "config", "grep", "glob", "list_files",
    "schema", "query", "write",
    "sessions", "goal", "mailbox", "memory",
    "web_search", "web_fetch", "web_crawl", "browser_exec",
    "charts", "data_tables", "p2p", "provider_limits",
    "read_file", "write_file", "edit_file", "bash_unrestricted", "bash",
    "agent", "process", "script", "load_skill",
    "workflow", "context_budget", "Charts", "P2P",
    "gents/charts", "chart", ""]
  model := defaultHidden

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

end ToolPolicy.CommandVerbs
