import Proofs.Session.CommandPolicy.Types

namespace CommandPolicy

/-- A bounded command inherits the sandbox's offline default, not the host's
network authority. Explicit network configuration still meets the existing tool
ceiling before launch. A read-only command's kernel network is `kernelNetwork`;
an unrestricted command has no kernel owner. -/
def effectiveNetworkMode (mode : ExecutionMode) (network : NetworkMode) : NetworkMode :=
  match mode, network with
  | .workspaceWrite, .inherit | .artifactWrite, .inherit => .disabled
  | _, network => network

/-- The native adapter supplies the credential namespace from host-owned home
and identity configuration. Every Seatbelt profile a mode selects excludes both
its names and resolved targets, independently of optional workspace consent:
the read-only profile reads everywhere else, so it excludes them as the
workspace and artifact profiles do. A read-only launch on a host with no sandbox
backend has no kernel to enforce the exclusion
(`contained_commands_protect_credentials`).
Filesystem namespace replacement by an outside host process after inspection is
an external premise; the child may not move protected ancestors or create
hard-link aliases. -/
def protectsCredentials (mode : ExecutionMode) : Bool :=
  mode != .unrestricted

theorem bounded_inherits_no_network :
    effectiveNetworkMode .workspaceWrite .inherit = .disabled ∧
    effectiveNetworkMode .artifactWrite .inherit = .disabled := by decide

theorem disabled_network_is_never_enabled (mode : ExecutionMode) :
    effectiveNetworkMode mode .disabled = .disabled := by cases mode <;> rfl

theorem explicit_network_preserved (mode : ExecutionMode) :
    effectiveNetworkMode mode .enabled = .enabled := by cases mode <;> rfl

theorem contained_modes_protect_credentials :
    protectsCredentials .readOnly = true ∧
    protectsCredentials .workspaceWrite = true ∧
    protectsCredentials .artifactWrite = true := by decide

/-- A selected project may narrow a sandboxed command's writable root but
cannot widen its configured tool ceiling. Canonical host containment supplies
the path relation. Full access retains that ceiling; unrestricted commands and
artifact grants retain their existing execution owners. -/
def useWorkspaceRoot (mode : ExecutionMode) (configured fullAccess withinToolRoot : Bool) : Bool :=
  mode == .workspaceWrite && configured && !fullAccess && withinToolRoot

theorem unconfigured_workspace_preserves_tool_root (mode : ExecutionMode) (full within : Bool) :
    useWorkspaceRoot mode false full within = false := by simp [useWorkspaceRoot]

theorem workspace_root_cannot_widen_tool_root (mode : ExecutionMode) (configured full : Bool) :
    useWorkspaceRoot mode configured full false = false := by simp [useWorkspaceRoot]

theorem full_access_preserves_tool_root (mode : ExecutionMode) (configured within : Bool) :
    useWorkspaceRoot mode configured true within = false := by simp [useWorkspaceRoot]

theorem unrestricted_preserves_execution_root (configured full within : Bool) :
    useWorkspaceRoot .unrestricted configured full within = false := by simp [useWorkspaceRoot]

def selectSandbox
    (support : RuntimeSupport)
    (mode : ExecutionMode) : SandboxDecision :=
  match mode, support.sandboxBackend with
  | .readOnly, .macosSeatbelt => .selected .macosSeatbeltReadOnly
  | .readOnly, .linuxLandlock => .selected .linuxLandlockReadOnly
  | .readOnly, .none => .selected .policyReadOnly
  | .unrestricted, _ => .selected .unsandboxedUnrestricted
  | .workspaceWrite, .macosSeatbelt => .selected .macosSeatbelt
  | .workspaceWrite, .linuxLandlock => .selected .linuxLandlock
  | .workspaceWrite, .none => .denied .workspaceWriteSandboxUnavailable
  | .artifactWrite, .macosSeatbelt => .selected .macosSeatbelt
  | .artifactWrite, .linuxLandlock => .selected .linuxLandlock
  | .artifactWrite, .none => .denied .artifactWriteSandboxUnavailable

/-- A read-only command reads the workspace and the host; reaching the network
is a read only for the commands whose purpose it is: `curl` fetches a URL and
every `tailscale` subcommand asks the local daemon over its socket. -/
def readOnlyReachesNetwork (request : CommandRequest) : Bool :=
  ["curl", "tailscale"].contains request.lookupCommand

/-- Bounded loopback requires a kernel boundary with only local connections.
External premise: Seatbelt limits the local bind and remote destination but
cannot filter inbound peers on wildcard listeners. A Linux network namespace
has no external interfaces. Failure to establish containment denies launch. -/
def kernelNetwork (mode : ExecutionMode) (network : NetworkMode) (reachesNetwork : Bool) : NetworkMode :=
  if mode == .readOnly && !reachesNetwork then .disabled
  else match effectiveNetworkMode mode network with
    | .inherit => .enabled
    | scope => scope

theorem workspace_loopback_is_local (reader : Bool) :
    kernelNetwork .workspaceWrite .loopback reader = .loopback := rfl

/-- The Seatbelt profile each sandbox applies. A workspace or artifact command
writes only under its writable root and sees only its own processes. A
read-only command writes nothing: no file is created, written, renamed, linked,
unlinked or changed in mode, owner or time anywhere, and the only file it may
open for writing is `/dev/null`; it may inspect every process, which `lsof` and
other diagnostics need, but signal only its own. -/
def seatbeltProfile (sandbox : SandboxKind) (network : NetworkMode) : Option SeatbeltProfile :=
  match sandbox with
  | .macosSeatbelt | .linuxLandlock =>
      some { writes := .writableRoot, network, processInfo := .sameSandbox }
  | .macosSeatbeltReadOnly | .linuxLandlockReadOnly =>
      some { writes := .nothing, network, processInfo := .all }
  | .policyReadOnly | .unsandboxedUnrestricted => none

/-- The kernel profile a command runs under: the selected sandbox's profile with
its network decision, or none when no profile contains it. -/
def commandProfile
    (support : RuntimeSupport)
    (policy : Policy)
    (request : CommandRequest) : Option SeatbeltProfile :=
  match selectSandbox support policy.mode with
  | .selected sandbox =>
      seatbeltProfile sandbox
        (kernelNetwork policy.mode policy.networkMode (readOnlyReachesNetwork request))
  | .denied _ => none

/-- Whatever profile contains a command excludes the credential namespace. -/
theorem contained_commands_protect_credentials
    (support : RuntimeSupport)
    (policy : Policy)
    (request : CommandRequest)
    (profile : SeatbeltProfile)
    (contained : commandProfile support policy request = some profile) :
    protectsCredentials policy.mode = true := by
  cases h : policy.mode with
  | unrestricted => simp [commandProfile, selectSandbox, h, seatbeltProfile] at contained
  | readOnly => decide
  | workspaceWrite => decide
  | artifactWrite => decide

/-- Effective command execution mode when a request runs under
`unrestrictedRun` (`gents --yolo`).

Decision (gents#3629): `--yolo` reuses the Engineer itself and disables
command sandboxing for that run without mutating its persisted `Tools`
document. Write-capable sandboxed commands (`workspaceWrite`) run
`unrestricted` (unsandboxed); `readOnly` and `artifactWrite` retain their own
modes so `--yolo` never widens a read-only tool or breaks an artifact grant. -/
def effectiveModeForRun (mode : ExecutionMode) (unrestrictedRun : Bool) : ExecutionMode :=
  match mode, unrestrictedRun with
  | .workspaceWrite, true => .unrestricted
  | mode, _ => mode

theorem normal_run_keeps_configured_mode (mode : ExecutionMode) :
    effectiveModeForRun mode false = mode := by
  cases mode <;> rfl

theorem unrestricted_run_lifts_workspace_write_sandbox :
    effectiveModeForRun .workspaceWrite true = .unrestricted := rfl

theorem unrestricted_run_preserves_read_only :
    effectiveModeForRun .readOnly true = .readOnly := rfl

theorem unrestricted_run_preserves_artifact_write :
    effectiveModeForRun .artifactWrite true = .artifactWrite := rfl

theorem unrestricted_run_selects_unsandboxed_for_workspace_write (support : RuntimeSupport) :
    selectSandbox support (effectiveModeForRun .workspaceWrite true) =
      .selected .unsandboxedUnrestricted := by
  cases support with
  | mk backend => cases backend <;> rfl

end CommandPolicy
