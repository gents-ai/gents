/-! Handing a local store from the process that holds it to the next process
that opens it. The store is excluded by an OS advisory lock on
`<data dir>.lock`, which the kernel drops when its holder exits, so a holder
that died never excludes anyone. The lock file also carries what the holder
last declared: its process id and holder kind (`runtime` or `cli`, plus any
CLI command label) on line 1, then, once it has begun to stop, that it is
releasing on line 2. The interleaving of a runtime holder and its successors
is `tla/StoreHandoff.tla`; the interleaving of a starting service and offline
CLI commands is `tla/ServiceCliLockPriority.tla`. This module owns the
acquirer's sequential choice (`decide` / `decideHeld`), an offline CLI
command's startup-yield choice (`cliOfflineAction`), and the holder's release
(`mayRelease`). The holder's order (declare, release, then acknowledge) is
`ClientInstallation.step` for the client installation. -/

namespace StoreHandoff

/-- What kind of process holds the store lock. A `runtime` is a long-lived
serving process (`gents runtime server`, `ServedHome`, desktop client journal)
that holds the store until asked to stop; a `cli` holder is a short-lived
offline CLI command (`resolve_config_access`) that closes its local node before
blocking output and releases the store on its own; `unknown` is an empty or
unpublished header (between lock acquisition and header write, or a stale header
from a dead process) that must never be misclassified as a live serving runtime. -/
inductive HolderKind where
  | runtime
  | cli
  | unknown
  deriving DecidableEq, Repr

/-- What a process finds when it tries the store lock without waiting. -/
inductive Observation where
  | free
  /-- Held by another process of `kind`; `releasing` when that process
  declared, before it began to release the store, that it is stopping. -/
  | held (kind : HolderKind) (releasing : Bool)
  deriving DecidableEq, Repr

inductive Decision where
  /-- The try took the lock. -/
  | acquire
  /-- Wait for the holder's release, within the opening operation's own
  deadline; past it, report the holder still using or releasing the store. -/
  | wait
  /-- Refuse at once, naming the holder and how to stop it. -/
  | refuse
  deriving DecidableEq, Repr

/-- Decision when `try_lock` found the store lock already held by `kind` with
release declaration `releasing`. A serving runtime is refused at once: waiting
for it would wait for something nobody asked to happen. A runtime that declared
its release is shutting down, a transient CLI command finishes on its own, and
an `unknown` (in-flight or stale) header may belong to a CLI or releasing
holder, so in all those cases the opener waits on the lock's release instead of
failing with "already using" (`RefusalNamesLiveHolder`,
`ServiceNeverRefusedByCli`). The wait is bounded because a shutdown or CLI
command can wedge, and a third process can take the store first
(`AcquirerSettles`; premise: an offline CLI closes its local node before
blocking output so ordinary commands finish well within the service's wait
budget). -/
def decideHeld (kind : HolderKind) (releasing : Bool) : Decision :=
  match kind, releasing with
  | .runtime, false => .refuse
  | .runtime, true => .wait
  | .cli, _ => .wait
  | .unknown, _ => .wait

/-- Acquirer decision for any store lock observation. -/
def decide : Observation → Decision
  | .free => .acquire
  | .held kind releasing => decideHeld kind releasing

/-- What the holder's lock file says in each of its phases. The declaration is
written before the release begins and never withdrawn, so every read that
finds the lock held by a stopping holder finds it declared. -/
inductive HolderPhase where
  | serving | releasing
  deriving DecidableEq, Repr

def declares : HolderPhase → Bool
  | .serving => false
  | .releasing => true

theorem a_free_store_is_taken : decide .free = .acquire := rfl

theorem a_releasing_holder_is_awaited (kind : HolderKind) (phase : HolderPhase)
    (h : phase = .releasing) :
    decide (.held kind (declares phase)) = .wait := by
  subst h; cases kind <;> rfl

theorem a_cli_holder_is_awaited (releasing : Bool) :
    decide (.held .cli releasing) = .wait := by
  cases releasing <;> rfl

theorem an_unknown_holder_is_awaited (releasing : Bool) :
    decide (.held .unknown releasing) = .wait := by
  cases releasing <;> rfl

theorem only_a_serving_runtime_is_refused (kind : HolderKind) (phase : HolderPhase)
    (h : decide (.held kind (declares phase)) = .refuse) :
    kind = .runtime ∧ phase = .serving := by
  cases kind <;> cases phase <;> simp_all [decide, decideHeld, declares]

theorem a_held_store_is_never_taken_without_its_release (kind : HolderKind) (releasing : Bool) :
    decide (.held kind releasing) ≠ .acquire := by
  cases kind <;> cases releasing <;> simp [decide, decideHeld]

/-- What an offline CLI command does after `recorded_access` found no live
runtime endpoint, given whether a runtime startup reservation
(`runtime-startup.lock`) is currently held, whether the CLI already acquired
the store lock (`data.lock`), and whether the caller holds the exclusive plugin
store lock (`plugins.lock`). A starting runtime wins the home:
- if the caller holds the exclusive plugin store lock while startup is reserved,
  it must fail fast immediately so it releases `plugins.lock` rather than
  causing the starting runtime's `try_lock_store_shared` to abort boot;
- otherwise if startup is reserved before trying `data.lock`, the CLI waits for
  startup to finish without contending for `data.lock`;
- if startup became reserved in the race window before or while the CLI acquired
  `data.lock`, the CLI immediately yields `data.lock` before opening the storage
  engine (`tla/ServiceCliLockPriority.tla`). -/
inductive CliOfflineAction where
  | waitForStartup
  | yieldToStartup
  | failFastForStartup
  | proceedOffline
  deriving DecidableEq, Repr

def cliOfflineAction
    (startupReserved holdingStoreLock holdingPluginGuard : Bool) : CliOfflineAction :=
  match startupReserved, holdingStoreLock, holdingPluginGuard with
  | true, _, true => .failFastForStartup
  | true, false, false => .waitForStartup
  | true, true, false => .yieldToStartup
  | false, _, _ => .proceedOffline

theorem startup_reservation_prevents_cli_offline_open
    (holdingStoreLock holdingPluginGuard : Bool) :
    cliOfflineAction true holdingStoreLock holdingPluginGuard ≠ .proceedOffline := by
  cases holdingStoreLock <;> cases holdingPluginGuard <;> simp [cliOfflineAction]

theorem plugin_guard_fails_fast_when_startup_reserved (holdingStoreLock : Bool) :
    cliOfflineAction true holdingStoreLock true = .failFastForStartup := by
  cases holdingStoreLock <;> rfl

theorem cli_yields_store_lock_when_startup_reserved :
    cliOfflineAction true true false = .yieldToStartup := rfl

theorem cli_waits_for_startup_before_taking_store_lock :
    cliOfflineAction true false false = .waitForStartup := rfl

theorem cli_proceeds_offline_when_no_startup_reserved
    (holdingStoreLock holdingPluginGuard : Bool) :
    cliOfflineAction false holdingStoreLock holdingPluginGuard = .proceedOffline := by
  cases holdingStoreLock <;> cases holdingPluginGuard <;> rfl

/-- Whether the storage engine inside the holder's node still holds its own
lock on the data directory (regolith's `<data dir>/LOCK`) when the holder
would release the store lock. -/
inductive Directory where
  | free | held
  deriving DecidableEq, Repr

/-- The store lock is released only once the engine's directory lock is free.
Every opener takes the store lock before it builds its node, so a store lock
released while the engine still holds the directory hands the successor a
store it cannot open: its engine fails with "database directory is already
locked", read-only or read-write (`SuccessorOpensStore`; the TLC
counterexamples are `MCStoreHandoffSuccessorCurrent`, a shutdown that released
on return while the closed engine still held the directory, and
`MCStoreHandoffReleaseBeforeDirectory`). External premise: regolith keeps the
directory locked after `Db::close` until the engine drops with the node's
last handle, so whoever acknowledges a stop lets go of its node handles before
it awaits the release (`MCStoreHandoffHolderOutlivesAck` is the hang when it
keeps them). Were the close to release the directory, the shutdown alone
would free the store (`MCStoreHandoffCloseReleasesDirectory`). -/
def mayRelease : Directory → Bool
  | .free => true
  | .held => false

theorem a_store_is_released_only_after_its_directory (directory : Directory)
    (h : mayRelease directory = true) : directory = .free := by
  cases directory <;> simp_all [mayRelease]

theorem a_free_directory_never_delays_the_release : mayRelease .free = true := rfl

end StoreHandoff
