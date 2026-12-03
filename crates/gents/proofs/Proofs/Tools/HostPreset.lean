import Proofs.Session.CommandPolicy.Sandbox

namespace Tools.HostPreset
open CommandPolicy

/-- The host tool packages a User names: `init --tool-package` (`--write`,
`--yolo`) and the self-config `preset` of `agent create`/`edit`. -/
inductive Package where
  | readOnly
  | write
  | unrestricted
  deriving DecidableEq, Repr

/-- The bash a package writes into its Tools document: the bash mode, the
command execution mode and whether commands may run in the background. -/
structure Commands where
  bashMode : String
  execution : Option ExecutionMode
  background : Bool
  deriving DecidableEq, Repr

/-- The bash a package grants on a host that does or does not enforce the
workspace-write sandbox (`selectSandbox`'s host fact).

The write package grants commands only on hosts that enforce the workspace-write
sandbox. The unrestricted package requires an explicit choice (`--yolo`). -/
def bash (package : Package) (workspaceWriteSandboxEnforced : Bool) : Option Commands :=
  match package with
  | .readOnly => some ⟨"read_only", none, false⟩
  | .write =>
      if workspaceWriteSandboxEnforced then some ⟨"unrestricted", some .workspaceWrite, true⟩
      else none
  | .unrestricted => some ⟨"unrestricted", some .unrestricted, true⟩

/-- Every command the write package grants runs under the sandbox the host
selects for it. -/
theorem write_commands_run_sandboxed (backend : SandboxBackend) (c : Commands)
    (h : bash .write (RuntimeSupport.workspaceWriteSandboxEnforced ⟨backend⟩) = some c) :
    c.execution = some .workspaceWrite ∧
      ∃ sandbox, selectSandbox ⟨backend⟩ .workspaceWrite = .selected sandbox := by
  cases backend <;> simp [RuntimeSupport.workspaceWriteSandboxEnforced, bash, selectSandbox] at h ⊢
  all_goals cases h <;> rfl

theorem write_without_sandbox_grants_no_commands : bash .write false = none := rfl

/-- Only the unrestricted package grants unsandboxed commands, on any host. -/
theorem only_unrestricted_runs_unsandboxed (package : Package) (enforced : Bool) (c : Commands)
    (h : bash package enforced = some c) (unsandboxed : c.execution = some .unrestricted) :
    package = .unrestricted := by
  cases package with
  | unrestricted => rfl
  | readOnly =>
    simp [bash] at h
    subst h
    simp at unsandboxed
  | write =>
    cases enforced with
    | false => simp [bash] at h
    | true =>
      simp [bash] at h
      subst h
      simp at unsandboxed

/-- The host fact changes only the write package. -/
theorem host_changes_only_write (package : Package) (h : package ≠ .write) :
    bash package true = bash package false := by
  cases package <;> simp_all [bash]

end Tools.HostPreset
