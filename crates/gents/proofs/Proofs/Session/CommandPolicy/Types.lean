import Proofs.Shared.Basic

namespace CommandPolicy

inductive ExecutionMode where
  | readOnly
  | workspaceWrite
  | artifactWrite
  | unrestricted
  deriving DecidableEq, Repr

namespace ExecutionMode

def toDefraDB : ExecutionMode → String
  | .readOnly => "read_only"
  | .workspaceWrite => "workspace_write"
  | .artifactWrite => "artifact_write"
  | .unrestricted => "unrestricted"

end ExecutionMode

inductive NetworkMode where
  | inherit
  | disabled
  | loopback
  | enabled
  deriving DecidableEq, Repr

namespace NetworkMode

def toDefraDB : NetworkMode → String
  | .inherit => "inherit"
  | .disabled => "disabled"
  | .loopback => "loopback"
  | .enabled => "enabled"

end NetworkMode

structure CommandRequest where
  command : String
  lookupCommand : String
  args : List String
  deriving DecidableEq, Repr

namespace CommandRequest

def argv (request : CommandRequest) : List String :=
  request.command :: request.args

end CommandRequest

inductive DenialReason where
  | forbiddenPrefix (matched : List String)
  | allowedPrefixRequired (argv : List String)
  | readOnlyCommandNotAllowlisted (command : String)
  | readOnlyArgumentNotAllowed (command : String) (argument : String)
  | readOnlySubcommandRequired (command : String)
  | readOnlySubcommandNotAllowlisted (command : String) (subcommand : String)
  | readOnlyUrlRequired (command : String)
  | disabledNetworkUnenforceable
  | disabledNetworkCommand (command : String)
  | workspaceWriteSandboxUnavailable
  | artifactWriteSandboxUnavailable
  | workspaceExecutable
  deriving DecidableEq, Repr

namespace DenialReason

def toContract : DenialReason → String
  | .forbiddenPrefix _ => "forbiddenPrefix"
  | .allowedPrefixRequired _ => "allowedPrefixRequired"
  | .readOnlyCommandNotAllowlisted _ => "readOnlyCommandNotAllowlisted"
  | .readOnlyArgumentNotAllowed _ _ => "readOnlyArgumentNotAllowed"
  | .readOnlySubcommandRequired _ => "readOnlySubcommandRequired"
  | .readOnlySubcommandNotAllowlisted _ _ => "readOnlySubcommandNotAllowlisted"
  | .readOnlyUrlRequired _ => "readOnlyUrlRequired"
  | .disabledNetworkUnenforceable => "disabledNetworkUnenforceable"
  | .disabledNetworkCommand _ => "disabledNetworkCommand"
  | .workspaceWriteSandboxUnavailable => "workspaceWriteSandboxUnavailable"
  | .artifactWriteSandboxUnavailable => "artifactWriteSandboxUnavailable"
  | .workspaceExecutable => "workspaceExecutable"

def matchedPrefix? : DenialReason → Option (List String)
  | .forbiddenPrefix matched => some matched
  | _ => none

def argv? : DenialReason → Option (List String)
  | .allowedPrefixRequired argv => some argv
  | _ => none

def command? : DenialReason → Option String
  | .readOnlyCommandNotAllowlisted command => some command
  | .readOnlyArgumentNotAllowed command _ => some command
  | .readOnlySubcommandRequired command => some command
  | .readOnlySubcommandNotAllowlisted command _ => some command
  | .readOnlyUrlRequired command => some command
  | .disabledNetworkCommand command => some command
  | _ => none

def argument? : DenialReason → Option String
  | .readOnlyArgumentNotAllowed _ argument => some argument
  | _ => none

def subcommand? : DenialReason → Option String
  | .readOnlySubcommandNotAllowlisted _ subcommand => some subcommand
  | _ => none

end DenialReason

inductive Decision where
  | allow
  | deny (reason : DenialReason)
  deriving DecidableEq, Repr

namespace Decision

def toContract : Decision → String
  | .allow => "allow"
  | .deny _ => "deny"

def denialReason? : Decision → Option DenialReason
  | .allow => none
  | .deny reason => some reason

end Decision

structure Policy where
  mode : ExecutionMode
  allowedArgvPrefixes : List (List String)
  forbiddenArgvPrefixes : List (List String)
  networkMode : NetworkMode
  readOnlyAllowlist : List String
  deriving DecidableEq, Repr

inductive SandboxBackend where
  | none
  | macosSeatbelt
  | linuxLandlock
  deriving DecidableEq, Repr

namespace SandboxBackend

def toContract : SandboxBackend → String
  | .none => "none"
  | .macosSeatbelt => "macos_seatbelt"
  | .linuxLandlock => "linux_landlock"

end SandboxBackend

inductive SandboxKind where
  | policyReadOnly
  | macosSeatbeltReadOnly
  | macosSeatbelt
  | linuxLandlockReadOnly
  | linuxLandlock
  | unsandboxedUnrestricted
  deriving DecidableEq, Repr

namespace SandboxKind

def toContract : SandboxKind → String
  | .policyReadOnly => "policy_read_only"
  | .macosSeatbeltReadOnly => "macos_seatbelt_read_only"
  | .macosSeatbelt => "macos_seatbelt"
  | .linuxLandlockReadOnly => "linux_landlock_read_only"
  | .linuxLandlock => "linux_landlock"
  | .unsandboxedUnrestricted => "unsandboxed_unrestricted"

def isWriteKernelSandbox : SandboxKind → Bool
  | .macosSeatbelt | .linuxLandlock => true
  | _ => false

def isReadOnlyKernelSandbox : SandboxKind → Bool
  | .macosSeatbeltReadOnly | .linuxLandlockReadOnly => true
  | _ => false

end SandboxKind

inductive WriteScope where
  | nothing
  | writableRoot
  deriving DecidableEq, Repr

namespace WriteScope

def toContract : WriteScope → String
  | .nothing => "nothing"
  | .writableRoot => "writable_root"

end WriteScope

inductive ProcessScope where
  | sameSandbox
  | all
  deriving DecidableEq, Repr

namespace ProcessScope

def toContract : ProcessScope → String
  | .sameSandbox => "same_sandbox"
  | .all => "all"

end ProcessScope

/-- What a Seatbelt profile lets the command and every process it starts do:
where it writes, whether it opens outbound connections (a write-capable profile
with network also accepts inbound ones), and which processes it may inspect.
Under every profile it reads files, starts processes, which inherit the
profile, and signals only processes in its own sandbox. -/
structure SeatbeltProfile where
  writes : WriteScope
  network : NetworkMode
  processInfo : ProcessScope
  deriving DecidableEq, Repr

inductive SandboxDecision where
  | selected (sandbox : SandboxKind)
  | denied (reason : DenialReason)
  deriving DecidableEq, Repr

namespace SandboxDecision

def toContract : SandboxDecision → String
  | .selected _ => "selected"
  | .denied _ => "denied"

def sandbox? : SandboxDecision → Option SandboxKind
  | .selected sandbox => some sandbox
  | .denied _ => none

def denialReason? : SandboxDecision → Option DenialReason
  | .selected _ => none
  | .denied reason => some reason

end SandboxDecision

structure RuntimeSupport where
  sandboxBackend : SandboxBackend
  deriving DecidableEq, Repr

namespace RuntimeSupport

def workspaceWriteSandboxEnforced (support : RuntimeSupport) : Bool :=
  support.sandboxBackend != .none

end RuntimeSupport

end CommandPolicy
