import Lean
import Proofs.Runtime.RuntimeReconcile.UpdateHandoff
import Proofs.Store.StoreMigration.UpgradeContract

namespace InstallRepair

/-- `olderStore` is an older store that automatic startup cannot open or migrate in place
(unmigratable older lineages, Solo Vera homes awaiting explicit `gents migrate`, and Shared Vera
homes), decided read-only before anything opens it for writing and left exactly as it was.
Migratable Local homes are admitted directly into automatic staged migration on start.
`insecureKey` is a key file other users can read; the user fixes its mode.
`unfinishedSetup` is a home whose setup stopped before it installed every core pack. -/
inductive HomeState where
  | absent | healthy | interrupted | unreadableSettings | missingSettings
  | missingStoreKey | olderStore | newerStore | insecureKey | corruptStore | unfinishedSetup
  deriving Repr, DecidableEq, Lean.ToJson

inductive Version where
  | unknown | older | same | newer
  deriving Repr, DecidableEq, Lean.ToJson

inductive Step where
  | drain | backup | stop | coldBackup | updateService | archiveHome | start | health | rollback
  deriving Repr, DecidableEq, Lean.ToJson

/-- `ask` is a question to the user at a terminal; `unattended` is the same home with nobody to
ask, which stops with what is wrong and the call that fixes it. -/
inductive Blocker where
  | none | newerVersion | olderStore | insecureKey | ask | unattended | unfinishedSetup
  | busy | keychain | foreignProcess | unreadableHome
  deriving Repr, DecidableEq, Lean.ToJson

/-- What the user answered at a terminal about a home that cannot be used as it is. Only an answer
moves a home aside; continuing an unfinished setup installs the core packs it did not reach. -/
inductive Answer where
  | none | setAside | continueSetup
  deriving Repr, DecidableEq, Lean.ToJson

/-- What the user asked for. `run` is any command against a home, `gents --home X` among them;
`repoint` is `gents runtime service repoint`, the one operation that moves the per-user service to
another home. -/
inductive Operation where
  | run | repoint
  deriving Repr, DecidableEq, Lean.ToJson

structure Observation where
  home : HomeState
  version : Version
  /-- A terminal the question can be asked on. -/
  interactive : Bool
  answer : Answer
  busy : Bool
  keychainLocked : Bool
  foreignProcess : Bool
  readable : Bool
  servicePresent : Bool
  serviceRunning : Bool
  serviceProgramPresent : Bool
  serviceSameHome : Bool
  managedUpdate : Bool
  drainSupported : Bool
  /-- The home the service definition names, when it is not the chosen home, still exists. -/
  servedHomePresent : Bool
  operation : Operation
  deriving Repr, DecidableEq, Lean.ToJson

structure Plan where
  steps : List Step
  blocker : Blocker
  needsSetup : Bool
  deriving Repr, DecidableEq, Lean.ToJson

/-- A home that cannot be used as it is and that setup can replace once it is moved aside. An older
store is not among them: it is reported and kept as it is, never moved. -/
def needsArchive : HomeState → Bool
  | .interrupted | .unreadableSettings | .missingSettings | .missingStoreKey | .corruptStore => true
  | _ => false

/-- The answer that counts is one given at a terminal: nothing else stands for the user's choice. -/
def answered (o : Observation) : Answer := if o.interactive then o.answer else .none

/-- The home is moved aside only when the user asked for it. -/
def setsAside (o : Observation) : Bool :=
  (needsArchive o.home || o.home == .unfinishedSetup) && answered o == .setAside

def continuesSetup (o : Observation) : Bool :=
  o.home == .unfinishedSetup && answered o == .continueSetup

/-- An unfinished setup still holds a working node, which is used while nobody chose otherwise. -/
def usable (o : Observation) (archive : Bool) : Bool :=
  o.home == .healthy || (o.home == .unfinishedSetup && !archive)

def opt (c : Bool) (s : Step) : List Step := if c then [s] else []

theorem mem_opt (x s : Step) (c : Bool) : x ∈ opt c s ↔ c = true ∧ x = s := by
  cases c <;> simp [opt]

/-- The per-user service serves one home. When it serves another home that still exists, that
home's node is someone's working node (the smoke test of #3670 took a live node offline by
repointing it from `gents --home X`), so only the operation the user asks for by name moves it.
A service whose home is gone is repaired as before. -/
def keepsServedHome (o : Observation) : Bool :=
  o.servicePresent && !o.serviceSameHome && o.servedHomePresent && o.operation != .repoint

/-- Continuing a setup installs packs through the home's own store, so its node stops first, as it
does before the home is moved aside. -/
def serviceSteps (o : Observation) (archive setup : Bool) : List Step :=
  let update := !o.managedUpdate &&
    (o.version == .older || !o.serviceProgramPresent || !o.serviceSameHome)
  let stop := o.serviceRunning && (setup || update)
  let drain := stop && usable o archive
  let restart := update && o.serviceRunning && !setup
  opt (drain && !o.drainSupported) .backup ++ opt (drain && o.drainSupported) .drain ++
    opt stop .stop ++
    opt (update && usable o archive) .coldBackup ++
    opt archive .archiveHome ++
    opt update .updateService ++
    opt restart .start ++ opt restart .health

/-- What stops a repair before it changes anything. A home that cannot be used as it is waits for
the user's answer: a question at a terminal, else a refusal that names the call. An unfinished
setup with nobody to ask is used as it is; the caller says what it lacks. -/
def blockerOf (o : Observation) : Option Blocker :=
  if o.version == .newer || o.home == .newerStore then some .newerVersion
  else if o.home == .olderStore then some .olderStore
  else if o.home == .insecureKey then some .insecureKey
  else if !o.readable then some .unreadableHome
  else if o.keychainLocked then some .keychain
  else if o.foreignProcess then some .foreignProcess
  else if needsArchive o.home && !setsAside o then
    some (if o.interactive then .ask else .unattended)
  else if o.home == .unfinishedSetup && answered o == .none && o.interactive then
    some .unfinishedSetup
  else none

def runsSetup (o : Observation) : Bool :=
  setsAside o || continuesSetup o || o.home == .absent

def planSteps (o : Observation) : List Step :=
  if o.servicePresent && !keepsServedHome o then serviceSteps o (setsAside o) (runsSetup o)
  else if setsAside o then [.archiveHome] else []

/-- A process holding the home (`busy`) blocks only a plan that would change the home or the
service; a node the user started by hand for this home is used as it is. -/
def plan (o : Observation) : Plan :=
  match blockerOf o with
  | some blocker => ⟨[], blocker, false⟩
  | none =>
    if o.busy && (runsSetup o || !(planSteps o).isEmpty) then ⟨[], .busy, false⟩
    else ⟨planSteps o, .none, runsSetup o⟩

/-- Setup takes the chosen home when the plan moves it aside or continues its unfinished setup. An
absent home has nothing to take: the service is repaired for it as for any other home. -/
def takesHome (o : Observation) : Bool := (plan o).needsSetup && o.home != .absent

theorem service_steps_set_aside_only_when_told (o : Observation) (archive setup : Bool)
    (h : Step.archiveHome ∈ serviceSteps o archive setup) : archive = true := by
  simp [serviceSteps, mem_opt] at h
  exact h

theorem plan_steps_are_planned (o : Observation) (x : Step) (h : x ∈ (plan o).steps) :
    x ∈ planSteps o := by
  unfold plan at h
  split at h
  · simp at h
  · split at h <;> simp_all

theorem blocked_plan_changes_nothing (o : Observation) (blocker : Blocker)
    (h : blockerOf o = some blocker) : plan o = ⟨[], blocker, false⟩ := by
  simp [plan, h]

/-- No plan moves a home aside unless the user, at a terminal, asked for it. -/
theorem set_aside_only_when_asked (o : Observation) (h : Step.archiveHome ∈ (plan o).steps) :
    setsAside o = true := by
  have h := plan_steps_are_planned o _ h
  unfold planSteps at h
  split at h
  · exact service_steps_set_aside_only_when_told _ _ _ h
  · split at h
    · assumption
    · simp at h

theorem unattended_plan_never_sets_aside (o : Observation) (h : o.interactive = false) :
    Step.archiveHome ∉ (plan o).steps := by
  intro mem
  have := set_aside_only_when_asked o mem
  simp [setsAside, answered, h] at this

theorem older_store_is_blocked (o : Observation) (h : o.home = .olderStore) :
    ∃ blocker, blockerOf o = some blocker := by
  unfold blockerOf
  split <;> simp_all

/-- A home an older, incompatible Gents made is left exactly as it is: no step changes it or the
service, and no setup runs over it. -/
theorem older_store_is_left_as_it_is (o : Observation) (h : o.home = .olderStore) :
    (plan o).steps = [] ∧ (plan o).needsSetup = false := by
  obtain ⟨blocker, hb⟩ := older_store_is_blocked o h
  simp [blocked_plan_changes_nothing o blocker hb]

theorem insecure_key_is_blocked (o : Observation) (h : o.home = .insecureKey) :
    ∃ blocker, blockerOf o = some blocker := by
  unfold blockerOf
  split <;> simp_all

theorem insecure_key_is_left_as_it_is (o : Observation) (h : o.home = .insecureKey) :
    (plan o).steps = [] ∧ (plan o).needsSetup = false := by
  obtain ⟨blocker, hb⟩ := insecure_key_is_blocked o h
  simp [blocked_plan_changes_nothing o blocker hb]

/-- The steps that change what the per-user service runs or which home it serves. -/
def changesService (p : Plan) : Bool :=
  p.steps.any fun s => s == .drain || s == .stop || s == .updateService || s == .start

theorem plan_keeps_served_home (o : Observation) (h : keepsServedHome o = true) :
    changesService (plan o) = false := by
  unfold changesService
  rw [List.any_eq_false]
  intro x hx
  have hs := plan_steps_are_planned o x hx
  simp only [planSteps, h, Bool.not_true, Bool.and_false, Bool.false_eq_true, ite_false] at hs
  split at hs <;> simp_all

theorem a_home_is_taken_only_on_an_answer (o : Observation) (h : takesHome o = true) :
    setsAside o = true ∨ continuesSetup o = true := by
  have setup : runsSetup o = true := by
    unfold takesHome plan at h
    split at h
    · simp at h
    · split at h
      · simp at h
      · simp at h
        exact h.1
  have present : o.home ≠ .absent := by
    intro absent
    simp [takesHome, absent] at h
  cases a : setsAside o
  · cases c : continuesSetup o
    · simp [runsSetup, a, c, present] at setup
    · exact .inr rfl
  · exact .inl rfl

theorem a_setup_stop_of_this_homes_running_job_is_planned (o : Observation)
    (present : o.servicePresent = true) (same : o.serviceSameHome = true)
    (running : o.serviceRunning = true) (setup : runsSetup o = true) :
    Step.stop ∈ planSteps o := by
  simp [planSteps, keepsServedHome, serviceSteps, mem_opt, present, same, running, setup]

theorem only_repoint_moves_a_present_served_home (o : Observation)
    (present : o.servicePresent = true) (other : o.serviceSameHome = false)
    (served : o.servedHomePresent = true) (asked : o.operation = .run) :
    changesService (plan o) = false :=
  plan_keeps_served_home o (by simp [keepsServedHome, present, other, served, asked])

structure Inventory where
  keys : List Nat
  nodeIdentities : List Nat
  documents : List Nat
  archivedKeys : List Nat
  archivedIdentities : List Nat
  archivedDocuments : List Nat
  deriving Repr, DecidableEq

def applyStep (s : Inventory) : Step → Inventory
  | .archiveHome =>
    { keys := []
      nodeIdentities := []
      documents := []
      archivedKeys := s.archivedKeys ++ s.keys
      archivedIdentities := s.archivedIdentities ++ s.nodeIdentities
      archivedDocuments := s.archivedDocuments ++ s.documents }
  | _ => s

def keys (s : Inventory) : List Nat := s.archivedKeys ++ s.keys
def identities (s : Inventory) : List Nat := s.archivedIdentities ++ s.nodeIdentities
def documents (s : Inventory) : List Nat := s.archivedDocuments ++ s.documents

theorem step_never_deletes_keys (s : Inventory) (a : Step) :
    keys (applyStep s a) = keys s := by cases a <;> simp [applyStep, keys]

theorem step_never_deletes_node_identity (s : Inventory) (a : Step) :
    identities (applyStep s a) = identities s := by cases a <;> simp [applyStep, identities]

theorem step_never_deletes_documents (s : Inventory) (a : Step) :
    documents (applyStep s a) = documents s := by cases a <;> simp [applyStep, documents]

def applyPlan (s : Inventory) (steps : List Step) : Inventory := steps.foldl applyStep s

theorem repair_never_deletes_keys (steps : List Step) (s : Inventory) :
    keys (applyPlan s steps) = keys s := by
  induction steps generalizing s with
  | nil => rfl
  | cons a rest ih =>
    simp only [applyPlan, List.foldl_cons]
    exact (ih (applyStep s a)).trans (step_never_deletes_keys s a)

theorem repair_never_deletes_node_identity (steps : List Step) (s : Inventory) :
    identities (applyPlan s steps) = identities s := by
  induction steps generalizing s with
  | nil => rfl
  | cons a rest ih =>
    simp only [applyPlan, List.foldl_cons]
    exact (ih (applyStep s a)).trans (step_never_deletes_node_identity s a)

theorem repair_never_deletes_documents (steps : List Step) (s : Inventory) :
    documents (applyPlan s steps) = documents s := by
  induction steps generalizing s with
  | nil => rfl
  | cons a rest ih =>
    simp only [applyPlan, List.foldl_cons]
    exact (ih (applyStep s a)).trans (step_never_deletes_documents s a)

def healthy (running : Bool) : Observation :=
  ⟨.healthy, .same, false, .none, false, false, false, true, true, running, true, true, false,
   true, false, .run⟩

theorem healthy_repair_is_noop (running : Bool) :
    plan (healthy running) = ⟨[], .none, false⟩ := by
  cases running <;> decide

theorem older_running_backup_precedes_stop :
    plan { (healthy true) with version := .older, drainSupported := false } =
      ⟨[.backup, .stop, .coldBackup, .updateService, .start, .health], .none, false⟩ := by decide

theorem modern_running_drains_before_cold_backup :
    plan { (healthy true) with version := .older } =
      ⟨[.drain, .stop, .coldBackup, .updateService, .start, .health], .none, false⟩ := by decide

theorem repoint_moves_a_running_served_home :
    plan { healthy true with
      serviceSameHome := false
      servedHomePresent := true
      operation := .repoint } =
      ⟨[.drain, .stop, .coldBackup, .updateService, .start, .health], .none, false⟩ := by decide

theorem explicit_home_leaves_a_running_served_home :
    plan { healthy true with
      serviceSameHome := false
      servedHomePresent := true
      interactive := true } = ⟨[], .none, false⟩ := by decide

theorem hand_started_node_is_used_as_it_is :
    plan { (healthy false) with busy := true } = ⟨[], .none, false⟩ := by decide

/-- The onboarding test of #3670 chmodded a key, removed `init.json` or the store key, and a
non-interactive `gents -p` moved the whole home aside. Now it stops and says why. -/
theorem unattended_broken_home_is_refused :
    plan { healthy true with home := .missingSettings } = ⟨[], .unattended, false⟩ := by decide

theorem a_broken_home_is_asked_about_at_a_terminal :
    plan { healthy true with home := .missingStoreKey, interactive := true } =
      ⟨[], .ask, false⟩ := by decide

theorem an_answered_broken_home_is_set_aside :
    plan { healthy true with home := .missingStoreKey, interactive := true, answer := .setAside } =
      ⟨[.stop, .archiveHome], .none, true⟩ := by decide

theorem an_unfinished_setup_is_offered_to_continue :
    plan { healthy true with home := .unfinishedSetup, interactive := true } =
      ⟨[], .unfinishedSetup, false⟩ := by decide

theorem continuing_a_setup_stops_its_node_first :
    plan { healthy true with
      home := .unfinishedSetup, interactive := true, answer := .continueSetup } =
      ⟨[.drain, .stop], .none, true⟩ := by decide

theorem an_unattended_unfinished_setup_is_used_as_it_is :
    plan { healthy true with home := .unfinishedSetup } = ⟨[], .none, false⟩ := by decide

theorem an_rc2_home_upgrade_changes_nothing :
    plan { healthy true with
      home := .olderStore
      version := .older
      interactive := true
      answer := .setAside } = ⟨[], .olderStore, false⟩ := by decide

theorem newer_store_is_untouched (o : Observation) (h : o.home = .newerStore) :
    plan o = ⟨[], .newerVersion, false⟩ := by simp [plan, blockerOf, h]

theorem newer_node_is_untouched (o : Observation) (h : o.version = .newer) :
    plan o = ⟨[], .newerVersion, false⟩ := by simp [plan, blockerOf, h]

end InstallRepair

namespace InstallRepair

/-- What a read-only look at the home's store and keys found, before anything opens the store for
writing: the backend's own markers, the lineage marker, the store-encryption record, the key file
modes, and the store's collection policies and schema checked on a copy. `fine` covers no store yet
and a store this version opens. -/
inductive StoreVerdict where
  | fine | older | newer | corrupt | insecureKey | missingKey
  deriving Repr, DecidableEq, Lean.ToJson

structure HomeObservation where
  present : Bool
  ownedEntries : Bool
  bootstrapConsumed : Bool
  pending : Bool
  settingsPresent : Bool
  settingsReadable : Bool
  dataPresent : Bool
  keysPresent : Bool
  missingKeyRefusal : Bool
  /-- Setup recorded that it had core packs left to install when it stopped. -/
  setupUnfinished : Bool
  store : StoreVerdict
  deriving Repr, DecidableEq, Lean.ToJson

/-- A store made by another version is named before anything about the files around it, so a home
an older Gents made is reported as that and never moved aside as broken. -/
def classifyHome (o : HomeObservation) : HomeState :=
  if !o.present || (!o.ownedEntries && !o.bootstrapConsumed) then .absent
  else if o.store == .newer then .newerStore
  else if o.store == .older then .olderStore
  else if o.store == .insecureKey then .insecureKey
  else if o.pending || (o.bootstrapConsumed && !o.settingsPresent) then .interrupted
  else if !o.settingsReadable then .unreadableSettings
  else if !o.settingsPresent then
    if !o.dataPresent && !o.keysPresent then .absent else .missingSettings
  else if o.missingKeyRefusal || o.store == .missingKey then .missingStoreKey
  else if o.store == .corrupt then .corruptStore
  else if o.setupUnfinished then .unfinishedSetup
  else .healthy

theorem an_older_store_is_never_classified_as_broken (o : HomeObservation)
    (present : o.present = true) (owned : o.ownedEntries = true) (h : o.store = .older) :
    classifyHome o = .olderStore := by
  simp [classifyHome, present, owned, h]

inductive ServedNode where
  | none | same | different
  deriving Repr, DecidableEq, Lean.ToJson

/-- Which home the job the service manager holds under the per-user label serves, as the manager
records it. The label is per user, not per home: launchd addresses `gui/<uid>/<label>` and systemd
the `--user` manager whatever `HOME` the asking process has. On 2026-11-13 the CLI's test binaries
ran `gents` with a temporary `HOME` on machines whose user's node was loaded; finding no definition
under that `HOME`, the repair took the user's job for one whose definition had been deleted (#3737)
and booted it out, thirteen times. So the home is read from the manager's record of the job itself:
launchd's `launchctl print` names the plist it loaded the job from and the job's program arguments,
`--home` among them; systemd's `systemctl --user show` names the unit's fragment path and its
`ExecStart`. A record whose home cannot be read is `other`, with its home taken to exist. -/
inductive RecordedHome where
  | none | chosen | other
  deriving Repr, DecidableEq, Lean.ToJson

structure ManagerRecord where
  recorded : RecordedHome
  /-- The definition file the manager loaded the job from still exists. -/
  definitionPresent : Bool
  /-- That file is the definition path of the asking process, under its own `HOME`. -/
  atExpectedPath : Bool
  /-- The home the record names still exists. -/
  homePresent : Bool
  deriving Repr, DecidableEq, Lean.ToJson

/-- Whose the held job is. `another` is another home's service: its definition lives under another
`HOME`, or it serves another home that still exists. `stale` is this `HOME`'s definition serving a
home that is gone; `orphan` is a job whose definition is gone and that serves no existing home, the
#3737 case. -/
inductive Holder where
  | free | chosen | stale | orphan | another
  deriving Repr, DecidableEq, Lean.ToJson

def holder (r : ManagerRecord) : Holder :=
  if r.recorded == .none then .free
  else if r.definitionPresent && !r.atExpectedPath then .another
  else if r.recorded == .chosen then .chosen
  else if r.homePresent then .another
  else if r.definitionPresent then .stale
  else .orphan

/-- The service manager is asked to change the label (stop, start, enable, disable, remove) only
while the job it holds is not another home's: every such request from any client goes through this
one observation. -/
def mayChange (r : ManagerRecord) : Bool := holder r != .another

theorem another_existing_home_is_never_orphaned (r : ManagerRecord)
    (other : r.recorded = .other) (present : r.homePresent = true) :
    holder r = .another := by
  simp [holder, other, present]

theorem a_definition_under_another_home_is_never_orphaned (r : ManagerRecord)
    (held : r.recorded ≠ .none) (present : r.definitionPresent = true)
    (elsewhere : r.atExpectedPath = false) : holder r = .another := by
  simp [holder, held, present, elsewhere]

theorem orphaned_only_without_definition_or_home (r : ManagerRecord) (h : holder r = .orphan) :
    r.recorded = .other ∧ r.definitionPresent = false ∧ r.homePresent = false := by
  unfold holder at h
  cases hr : r.recorded <;> cases hd : r.definitionPresent <;> cases hh : r.homePresent <;>
    cases he : r.atExpectedPath <;> simp_all

theorem another_homes_job_is_never_changed (r : ManagerRecord) (h : holder r = .another) :
    mayChange r = false := by
  simp [mayChange, h]

structure ServiceObservation where
  definitionPresent : Bool
  sameHome : Bool
  beforeSetup : Bool
  homeComplete : Bool
  executablePresent : Bool
  logCurrent : Bool
  loaded : Bool
  running : Bool
  failed : Bool
  wasServing : Bool
  version : Version
  foreignProgram : Bool
  managedUpdate : Bool
  serving : ServedNode
  /-- The home the definition names, when it is not the chosen home, still exists. -/
  servedHomePresent : Bool
  operation : Operation
  /-- What the service manager records for the label; the fields above are read from the
  definition path under the asking process's `HOME`. -/
  record : ManagerRecord
  deriving Repr, DecidableEq, Lean.ToJson

/-- Only the operation the user asks for by name moves the service off another home's job. -/
def leavesService (s : ServiceObservation) : Bool :=
  holder s.record == .another && s.operation != .repoint

/-- `rewriteDefinition` writes back a deleted definition while its job still runs this home's
node, which would otherwise be gone at the next login. A job the service manager still holds
after its definition was deleted, and that is not this home's node, is stopped: the service manager
keeps restarting it, and each restart would take the store of a home that setup is creating
(#3737). Whether a job is loaded is asked of the service manager, never read from the file. -/
inductive ServiceAction where
  | move | stop | reinstall | switch | refreshLog | restart | rewriteDefinition
  deriving Repr, DecidableEq, Lean.ToJson

structure ServiceStep where
  action : ServiceAction
  startAfter : Bool := false
  replaceProgram : Bool := false
  answered : Bool := false
  deriving Repr, DecidableEq, Lean.ToJson

def servicePlan (s : ServiceObservation) : List ServiceStep := Id.run do
  if leavesService s then return []
  if !s.definitionPresent then
    return if !s.loaded then []
      else if s.serving == .same then [⟨.rewriteDefinition, false, false, false⟩]
      else [⟨.stop, false, false, false⟩]
  if !s.sameHome then
    if s.servedHomePresent && s.operation != .repoint then return []
    if !s.beforeSetup && !s.homeComplete then return []
    return [⟨.move, (s.loaded || s.wasServing) && s.homeComplete, s.foreignProgram, false⟩]
  if !s.executablePresent then return [⟨.reinstall, s.loaded && s.homeComplete, false, false⟩]
  let answered := s.version == .older && s.running && !s.managedUpdate
  let silent := s.version == .unknown && s.foreignProgram && !s.running
  if answered || silent then
    return [⟨.switch, (s.loaded || s.failed) && s.homeComplete, false, answered⟩]
  let stop := (s.loaded && !s.homeComplete) || (s.running && (s.serving == .different))
  return (if stop then [⟨.stop, false, false, false⟩] else []) ++
    (if !s.logCurrent then
      [⟨.refreshLog, s.loaded && s.homeComplete && !(s.serving == .same) && !stop, false, false⟩]
     else []) ++
    (if s.failed && !s.loaded && s.homeComplete && !(s.serving == .same) then
      [⟨.restart, false, false, false⟩] else [])

theorem a_deleted_definition_of_a_running_node_is_written_back (s : ServiceObservation)
    (ours : leavesService s = false)
    (absent : s.definitionPresent = false) (loaded : s.loaded = true) (same : s.serving = .same) :
    servicePlan s = [⟨.rewriteDefinition, false, false, false⟩] := by
  simp [servicePlan, Id.run, ours, absent, loaded, same]

theorem a_loaded_job_without_a_definition_is_stopped_before_setup (s : ServiceObservation)
    (ours : leavesService s = false)
    (absent : s.definitionPresent = false) (loaded : s.loaded = true)
    (other : s.serving ≠ .same) : servicePlan s = [⟨.stop, false, false, false⟩] := by
  simp [servicePlan, Id.run, ours, absent, loaded, other]

theorem service_plan_keeps_served_home (s : ServiceObservation)
    (present : s.definitionPresent = true) (other : s.sameHome = false)
    (served : s.servedHomePresent = true) (asked : s.operation = .run) :
    servicePlan s = [] := by
  by_cases h : leavesService s = true
  · simp [servicePlan, Id.run, h]
  · simp [servicePlan, Id.run, h, present, other, served, asked]

/-- Whatever the definition path under the asking `HOME` holds, no plan but `repoint` changes a job
the service manager holds for another home. -/
theorem service_plan_leaves_another_homes_job (s : ServiceObservation)
    (another : holder s.record = .another) (asked : s.operation = .run) :
    servicePlan s = [] := by
  simp [servicePlan, Id.run, leavesService, another, asked]

/-- The 2026-11-13 stops: a process with a temporary `HOME` (no definition there) on a machine whose
user's node is loaded from the user's own LaunchAgents and serves the user's home. -/
def temporaryHomeBesideUsersNode (beforeSetup : Bool) : ServiceObservation :=
  ⟨false, false, beforeSetup, false, true, true, true, true, false, false, .unknown, false, false,
   .none, false, .run, ⟨.other, true, false, true⟩⟩

theorem a_temporary_home_leaves_the_users_node (beforeSetup : Bool) :
    servicePlan (temporaryHomeBesideUsersNode beforeSetup) = [] := by
  cases beforeSetup <;> decide

/-- What the repair does to the service before setup takes the chosen home (`takesHome`): it stops
the job that could open that home's store, and nothing else. That is the job of a definition naming
this home, or a job the service manager holds with no definition (#3737). The job of a definition
naming another home never opens this one. Stopping it was asked of the service manager on the
chosen home's behalf, which the manager refuses for a home the definition does not name, so
`gents --home X` answered "Start over" or "Continue setup" ended in that refusal and the answer
never reached setup (#3670). Whether the service moves to the chosen home is `servicePlan`'s, once
setup has made the home. A job the service manager holds for another home never opens this one
either, whatever the asking `HOME` holds, and setup never moves a service. -/
def setupServicePlan (s : ServiceObservation) : List ServiceStep :=
  if holder s.record != .another && (s.loaded || s.running) &&
      (!s.definitionPresent || s.sameHome) then
    [⟨.stop, false, false, false⟩]
  else []

theorem setup_leaves_another_homes_service (s : ServiceObservation)
    (present : s.definitionPresent = true) (other : s.sameHome = false) :
    setupServicePlan s = [] := by
  simp [setupServicePlan, present, other]

theorem setup_leaves_another_homes_job (s : ServiceObservation)
    (another : holder s.record = .another) : setupServicePlan s = [] := by
  simp [setupServicePlan, another]

theorem a_temporary_home_setup_leaves_the_users_node (beforeSetup : Bool) :
    setupServicePlan (temporaryHomeBesideUsersNode beforeSetup) = [] := by
  cases beforeSetup <;> decide

theorem setup_only_stops (s : ServiceObservation) (x : ServiceStep)
    (h : x ∈ setupServicePlan s) : x = ⟨.stop, false, false, false⟩ := by
  unfold setupServicePlan at h
  split at h <;> simp_all

/-- One repair: the plan's observation and the service's, of the same machine. -/
structure SettleObservation where
  repair : Observation
  service : ServiceObservation
  deriving Repr, DecidableEq, Lean.ToJson

/-- The service steps a repair applies. They are a function of the plan: a blocked plan applies
none, a plan that takes the home applies `setupServicePlan`, and any other applies `servicePlan`.
The repair has no other rule that changes the service. -/
def settleServicePlan (o : SettleObservation) : List ServiceStep :=
  if (plan o.repair).blocker != .none then []
  else if takesHome o.repair then setupServicePlan o.service
  else servicePlan o.service

theorem a_blocked_repair_leaves_the_service (o : SettleObservation)
    (h : (plan o.repair).blocker ≠ .none) : settleServicePlan o = [] := by
  simp [settleServicePlan, h]

/-- `plan_keeps_served_home` for the steps the repair applies: whatever the user answers about the
chosen home, the service of another home that still exists is left as it is. -/
theorem settle_keeps_served_home (o : SettleObservation)
    (present : o.service.definitionPresent = o.repair.servicePresent)
    (same : o.service.sameHome = o.repair.serviceSameHome)
    (served : o.service.servedHomePresent = o.repair.servedHomePresent)
    (operation : o.service.operation = o.repair.operation)
    (kept : keepsServedHome o.repair = true) : settleServicePlan o = [] := by
  have p : o.repair.servicePresent = true := by
    cases h : o.repair.servicePresent <;> simp [keepsServedHome, h] at kept ⊢
  have n : o.repair.serviceSameHome = false := by
    cases h : o.repair.serviceSameHome <;> simp [keepsServedHome, h] at kept ⊢
  have e : o.repair.servedHomePresent = true := by
    cases h : o.repair.servedHomePresent <;> simp [keepsServedHome, h] at kept ⊢
  have r : o.repair.operation = .run := by
    cases h : o.repair.operation <;> simp [keepsServedHome, h] at kept ⊢
  unfold settleServicePlan
  split
  · rfl
  · split
    · exact setup_leaves_another_homes_service _ (present.trans p) (same.trans n)
    · exact service_plan_keeps_served_home _ (present.trans p) (same.trans n) (served.trans e)
        (operation.trans r)

/-- No step a repair applies, whatever the user answers and whatever the asking `HOME` holds,
changes a job the service manager holds for another home, for every operation but `repoint`. -/
theorem settle_leaves_another_homes_job (o : SettleObservation)
    (another : holder o.service.record = .another) (asked : o.service.operation = .run) :
    settleServicePlan o = [] := by
  unfold settleServicePlan
  split
  · rfl
  · split
    · exact setup_leaves_another_homes_job _ another
    · exact service_plan_leaves_another_homes_job _ another asked

/-- The service definition: the home it serves and the program it runs. -/
structure Definition where
  home : Nat
  program : Nat
  deriving Repr, DecidableEq

def applyAction (target : Definition) (d : Definition) : ServiceAction → Definition
  | .move => { d with home := target.home, program := target.program }
  | .reinstall | .switch => { d with program := target.program }
  | .stop | .refreshLog | .restart | .rewriteDefinition => d

/-- A repair in progress: the definition now, and the backup taken before each step. -/
structure Execution where
  current : Definition
  backups : List Definition
  deriving Repr, DecidableEq

def executeStep (target : Definition) (e : Execution) (s : ServiceStep) : Execution :=
  ⟨applyAction target e.current s.action, e.backups ++ [e.current]⟩

def execute (target found : Definition) (steps : List ServiceStep) : Execution :=
  steps.foldl (executeStep target) ⟨found, []⟩

/-- Rolling back restores the backups newest first, which leaves the first one. -/
def rollBack (e : Execution) : Definition :=
  match e.backups with
  | [] => e.current
  | first :: _ => first

theorem execute_keeps_first_backup (target first : Definition) (steps : List ServiceStep)
    (e : Execution) (h : e.backups.head? = some first) :
    (steps.foldl (executeStep target) e).backups.head? = some first := by
  induction steps generalizing e with
  | nil => simpa using h
  | cons s rest ih =>
    apply ih
    cases hb : e.backups with
    | nil => simp [hb] at h
    | cons b bs => simp_all [executeStep]

/-- A command that changed the service definition and then fails, after any number of its steps,
leaves the definition as it found it. -/
theorem failed_repair_restores_definition (target found : Definition)
    (steps : List ServiceStep) (k : Nat) :
    rollBack (execute target found (steps.take k)) = found := by
  unfold execute
  cases h : steps.take k with
  | nil => rfl
  | cons s rest =>
    have := execute_keeps_first_backup target found rest
      (executeStep target ⟨found, []⟩ s) (by simp [executeStep])
    unfold rollBack
    simp only [List.foldl_cons]
    split <;> simp_all

structure RefusalObservation where
  fresh : Bool
  missingKey : Bool
  olderStore : Bool
  newerStore : Bool
  deriving Repr, DecidableEq, Lean.ToJson

/-- What a start does with a node's fresh refusal of its store. There is no action that moves the
home: a missing key is a question for the user, and every other refusal stops with its report. -/
inductive RefusalAction where
  | ignore | ask | block
  deriving Repr, DecidableEq, Lean.ToJson

def refusalAction (o : RefusalObservation) : RefusalAction :=
  if !o.fresh then .ignore
  else if o.newerStore || o.olderStore then .block
  else if o.missingKey then .ask
  else .block

theorem an_older_refusal_is_reported (o : RefusalObservation) (fresh : o.fresh = true)
    (older : o.olderStore = true) : refusalAction o = .block := by
  simp [refusalAction, fresh, older]

end InstallRepair

namespace InstallRepair

inductive ClientBinding where
  | boundToHome | unbound | orphaned
  deriving Repr, DecidableEq, Lean.ToJson

structure ClientObservation where
  reviewed : Bool
  configuredMatches : Bool
  configuredSameDid : Bool
  reviewedHomeSameDid : Bool
  reviewedHomePresent : Bool
  reviewedInitPresent : Bool
  staleLocalPeer : Bool
  deriving Repr, DecidableEq, Lean.ToJson

def clientBinding (o : ClientObservation) : ClientBinding :=
  if !o.reviewed then
    if o.staleLocalPeer then .orphaned else .unbound
  else if o.configuredMatches then .boundToHome
  else if o.configuredSameDid || o.reviewedHomeSameDid then .unbound
  else if o.reviewedHomePresent then .orphaned
  else if o.reviewedInitPresent then .unbound
  else .orphaned

end InstallRepair

namespace InstallRepair

/-- Whether this machine may create its CLI client identity for a home. A home whose setup
finished has a Node owned by the identity that set it up: ACP lets only that owner, or an
administrator it granted, read its sessions or grant another identity. The onboarding test of #3670
deleted the client state; the next run minted a new key silently, and every session of the home was
hidden from it. So only a home not yet set up gets a new identity; a set-up home without one is
refused with the calls that restore or replace it. -/
structure ClientIdentityObservation where
  keyPresent : Bool
  settingsPresent : Bool
  pending : Bool
  deriving Repr, DecidableEq, Lean.ToJson

inductive ClientIdentityAction where
  | load | create | refuse
  deriving Repr, DecidableEq, Lean.ToJson

def clientIdentityAction (o : ClientIdentityObservation) : ClientIdentityAction :=
  if o.keyPresent then .load
  else if o.settingsPresent && !o.pending then .refuse
  else .create

theorem a_set_up_home_never_gets_a_new_identity (o : ClientIdentityObservation)
    (settings : o.settingsPresent = true) (finished : o.pending = false) :
    clientIdentityAction o ≠ .create := by
  unfold clientIdentityAction
  split <;> simp_all

/-- How a command chose its home: `--home`, the folder remembered at setup, or `~/.gents` when
nothing is remembered. -/
inductive HomeSelection where
  | flag | remembered | fallback
  deriving Repr, DecidableEq, Lean.ToJson

structure HomeSetup where
  settingsPresent : Bool
  pending : Bool
  deriving Repr, DecidableEq, Lean.ToJson

/-- One client command: the home it selected and the default home it did not. The CLI's client
key is one per machine, so a home decides only whether a missing key may be created. After
cc99b5314f a check before dispatch judged the default home for every client command but `status`:
`gents sessions --home X` minted a key for a set-up X whenever the default home was not set up,
refused X for the default home's sake, and failed on a remembered file it never needed. -/
structure ClientCommand where
  selection : HomeSelection
  keyPresent : Bool
  selected : HomeSetup
  other : HomeSetup
  deriving Repr, DecidableEq, Lean.ToJson

def commandIdentityAction (c : ClientCommand) : ClientIdentityAction :=
  clientIdentityAction ⟨c.keyPresent, c.selected.settingsPresent, c.selected.pending⟩

/-- Only a command whose home does not come from `--home` reads the remembered file. -/
def readsRememberedFile : HomeSelection → Bool
  | .flag => false
  | .remembered | .fallback => true

theorem a_command_never_consults_another_home (c : ClientCommand) (other : HomeSetup) :
    commandIdentityAction { c with other } = commandIdentityAction c := rfl

theorem a_selected_set_up_home_never_gets_a_new_identity (c : ClientCommand)
    (settings : c.selected.settingsPresent = true) (finished : c.selected.pending = false) :
    commandIdentityAction c ≠ .create :=
  a_set_up_home_never_gets_a_new_identity _ settings finished

theorem an_explicit_home_never_reads_the_remembered_file :
    readsRememberedFile .flag = false := rfl

end InstallRepair

namespace InstallRepair

inductive CrashSampleKind where
  | unloaded | ready | running | exited
  deriving Repr, DecidableEq, Lean.ToJson

structure CrashSample where
  kind : CrashSampleKind
  counter : Nat
  clean : Bool
  deriving Repr, DecidableEq, Lean.ToJson

structure CrashState where
  baseline : Option Nat := none
  looping : Option Nat := none
  deriving Repr, DecidableEq, Lean.ToJson

def crashStep (state : CrashState) (sample : CrashSample) : CrashState :=
  match sample.kind with
  | .unloaded | .ready => {}
  | .running => state
  | .exited =>
    if sample.clean then {}
    else
      let baseline := match state.baseline with
        | some old => if old ≤ sample.counter then old else sample.counter
        | none => sample.counter
      let restarts := sample.counter - baseline
      { baseline := some baseline, looping := if restarts ≥ 2 then some restarts else none }

def crashTrace (samples : List CrashSample) : List CrashState :=
  (samples.foldl (fun (state, states) sample =>
    let next := crashStep state sample
    (next, states ++ [next])) ({}, [])).2

inductive StoreKind where
  | legacyRocksDb | legacyLark | unsupportedOrCorrupt | unknownLineage | foreignVersion
  | insecureKey | unencryptedStore | missingStoreKey | otherVersionSchema
  deriving Repr, DecidableEq, Lean.ToJson

def storeExitCode : StoreKind → Nat
  | .insecureKey => 66
  | .foreignVersion => 67
  | .missingStoreKey => 72
  | _ => 65

end InstallRepair

namespace InstallRepair

structure RecoveryObservation where
  candidateExposed : Bool
  sameBuild : Bool
  deriving Repr, DecidableEq, Lean.ToJson

def canRestore (o : RecoveryObservation) : Bool :=
  RuntimeReconcile.UpdateHandoff.canRestore .installed o.candidateExposed o.sameBuild

theorem exposed_changed_build_is_not_restored : canRestore ⟨true, false⟩ = false := by decide

theorem unexposed_changed_build_may_be_restored : canRestore ⟨false, false⟩ = true := by decide

end InstallRepair

namespace InstallRepair

/-- What this home's recorded endpoint answers when `start` asks its `/status`: nothing, a node
that is not this home's, or this home's node, still starting or ready. -/
inductive RecordedNode where
  | silent | other | starting | ready
  deriving Repr, DecidableEq, Lean.ToJson

inductive StartAction where
  | useNode | awaitNode | reachService
  deriving Repr, DecidableEq, Lean.ToJson

/-- A node of this home that answers but has not marked itself ready is present, not absent: a
server writes `runtime.json` and only then marks `/status` ready, and a hand-started server owns
its port and store while it starts. `start` waits for it and leaves the service manager alone;
only an endpoint that does not answer as this home's node sends it to the service manager. -/
def startAction : RecordedNode → StartAction
  | .ready => .useNode
  | .starting => .awaitNode
  | .silent | .other => .reachService

theorem a_starting_node_never_reaches_the_service :
    startAction .starting ≠ .reachService := by decide

/-- Alignment between `InstallRepair` and `StoreMigration.startupAdmission`: a home whose
automatic-start decision opens directly, finishes a promoted migration, resumes staged migration,
or runs automatic staged migration proceeds to `gents-host` rather than being blocked as an
unmigratable `olderStore`. -/
def admitsAutomaticStart : StoreMigration.StartupDecision → Bool
  | .openDirectly
  | .openAndFinishMigration
  | .runAutomaticStagedMigration
  | .resumeStagedMigration => true
  | _ => false

/-- Adjusts an observed raw store verdict using `admitsAutomaticStart` so
migratable Local homes proceed to automatic staged migration while key,
corruption, and newer-version verdicts are never masked. -/
def storeVerdictForStartup
    (decision : StoreMigration.StartupDecision) (raw : StoreVerdict) : StoreVerdict :=
  if raw == .older && admitsAutomaticStart decision then .fine else raw

theorem local_migratable_home_proceeds_on_automatic_start :
    admitsAutomaticStart
      (StoreMigration.startupAdmission .migrate .absent .local .automaticOnStart true) = true := by
  decide

theorem solo_vera_migratable_home_is_blocked_on_automatic_start :
    admitsAutomaticStart
      (StoreMigration.startupAdmission .migrate .absent .soloVera .automaticOnStart true) = false := by
  decide

theorem shared_vera_migratable_home_is_blocked_on_automatic_start :
    admitsAutomaticStart
      (StoreMigration.startupAdmission .migrate .absent .sharedVera .automaticOnStart true) = false := by
  decide

theorem local_migratable_home_classifies_healthy_when_older :
    let decision := StoreMigration.startupAdmission .migrate .absent .local .automaticOnStart true
    classifyHome ⟨true, true, false, false, true, true, true, true, false, false,
      storeVerdictForStartup decision .older⟩ = .healthy := by
  decide

theorem solo_vera_migratable_home_classifies_older_store :
    let decision := StoreMigration.startupAdmission .migrate .absent .soloVera .automaticOnStart true
    classifyHome ⟨true, true, false, false, true, true, true, true, false, false,
      storeVerdictForStartup decision .older⟩ = .olderStore := by
  decide

theorem shared_vera_migratable_home_classifies_older_store :
    let decision := StoreMigration.startupAdmission .migrate .absent .sharedVera .automaticOnStart true
    classifyHome ⟨true, true, false, false, true, true, true, true, false, false,
      storeVerdictForStartup decision .older⟩ = .olderStore := by
  decide

theorem non_older_store_verdicts_are_never_masked
    (decision : StoreMigration.StartupDecision) (raw : StoreVerdict)
    (h : raw ≠ .older) :
    storeVerdictForStartup decision raw = raw := by
  cases raw <;> simp_all [storeVerdictForStartup]

end InstallRepair
