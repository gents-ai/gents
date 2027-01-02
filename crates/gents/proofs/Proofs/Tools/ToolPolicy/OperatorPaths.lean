namespace ToolPolicy.OperatorPaths

/-- Canonical names and live filesystem objects both protect operator state.
Native adapters must obtain object identity from simultaneously open handles;
filesystem identity is an external premise. Failure to inspect an object is
not evidence that it is unrelated. A missing target has no shared object.
Permission writers reserve their staging namespace before creating temporary
files; the protected boundary includes the complete atomic publication path,
not only its final filename. -/
def isProtected (named : Bool) (sameObject : Option Bool) : Bool :=
  named || sameObject.getD true

theorem named_state_is_protected (object : Option Bool) :
    isProtected true object = true := by simp [isProtected]

theorem aliases_are_protected (named : Bool) :
    isProtected named (some true) = true := by simp [isProtected]

theorem unknown_objects_are_protected (named : Bool) :
    isProtected named none = true := by simp [isProtected]

/-- A selected workspace permission policy requires command isolation. Kernel
pathname exclusions alone do not protect pre-existing hard-link aliases: the
native owner must inspect open regular files and establish a single link, deny
future access/link creation under reserved namespaces, and protect their directory
ancestors against moves. Cooperating writers publish only through the reserved
staging namespace. Host namespace changes after the final inspection are external
to this dispatch contract. An unconfigured host retains its configured ceiling. -/
def commandGuardAllows (required supported inspected singleLinked : Bool) : Bool :=
  !required || (supported && inspected && singleLinked)

theorem required_guard_cannot_fall_back (inspected linked : Bool) :
    commandGuardAllows true false inspected linked = false := by
  simp [commandGuardAllows]

theorem unknown_objects_cannot_dispatch (supported linked : Bool) :
    commandGuardAllows true supported false linked = false := by
  simp [commandGuardAllows]

theorem aliases_cannot_dispatch (supported inspected : Bool) :
    commandGuardAllows true supported inspected false = false := by
  simp [commandGuardAllows]

theorem an_unconfigured_host_preserves_its_ceiling (supported inspected linked : Bool) :
    commandGuardAllows false supported inspected linked = true := by
  simp [commandGuardAllows]

/-- What a mount holds relative to operator state: nothing guarded, a guarded
object outside it, a reserved name inside it (existing or not), or a guarded
object that cannot be inspected. -/
inductive Guard where
  | unguarded
  | outside
  | namedWithin
  | uninspectable
  deriving DecidableEq

/-- A file inside a mount: an ordinary file, or one sharing an object with
operator state. -/
inductive MountEntry where
  | ordinary
  | sharesOperatorObject
  deriving DecidableEq

inductive MountVerdict where
  | clear
  | reserved
  | unreadable
  deriving DecidableEq

/-- A mount that cannot be read fails closed: a missing mount, or an operator
object that cannot be inspected, is refused rather than taken as unrelated. A
reserved name inside the mount protects it without reading its entries. -/
def mountVerdict (rootExists : Bool) (guard : Guard) (entries : List MountEntry) : MountVerdict :=
  if !rootExists then .unreadable
  else match guard with
    | .unguarded => .clear
    | .namedWithin => .reserved
    | .uninspectable => .unreadable
    | .outside => if entries.any (· == .sharesOperatorObject) then .reserved else .clear

theorem a_missing_mount_fails_closed (guard : Guard) (entries : List MountEntry) :
    mountVerdict false guard entries = .unreadable := by
  cases guard <;> simp [mountVerdict]

theorem an_uninspectable_guard_fails_closed (entries : List MountEntry) :
    mountVerdict true .uninspectable entries = .unreadable := by
  simp [mountVerdict]

theorem a_mount_rejects_nested_operator_aliases_and_reserved_names :
    mountVerdict true .outside [.ordinary] = .clear
      ∧ mountVerdict true .outside [.ordinary, .sharesOperatorObject] = .reserved
      ∧ mountVerdict true .namedWithin [] = .reserved := by
  decide

theorem a_mount_fails_when_operator_objects_cannot_be_inspected :
    mountVerdict true .uninspectable [] = .unreadable
      ∧ mountVerdict false .unguarded [] = .unreadable := by
  decide

inductive ProtectionStep where
  | capture
  | revalidate
  | addAlias
  | removeAlias
  deriving DecidableEq

inductive ProtectionOutcome where
  | applied
  | allowed
  | refused
  deriving DecidableEq

/-- A capture or a revalidation of the command guard, with the state's
hard-link alias present or not. -/
def checked (aliased : Bool) : ProtectionOutcome :=
  if commandGuardAllows true true true (!aliased) then .allowed else .refused

/-- Steps run in order on one operator state: a capture or revalidation sees
the alias the steps before it created or removed. -/
def runProtection (aliased : Bool) : List ProtectionStep → List ProtectionOutcome
  | [] => []
  | .capture :: rest => checked aliased :: runProtection aliased rest
  | .revalidate :: rest => checked aliased :: runProtection aliased rest
  | .addAlias :: rest => .applied :: runProtection true rest
  | .removeAlias :: rest => .applied :: runProtection false rest

theorem command_protection_rejects_existing_and_late_aliases :
    runProtection false [.addAlias, .capture] = [.applied, .refused]
      ∧ runProtection false [.capture, .addAlias, .revalidate] = [.allowed, .applied, .refused] := by
  decide

inductive StagedObject where
  | staged
  | stagedAlias
  | ordinary
  deriving DecidableEq, Repr

def StagedObject.isNamed : StagedObject → Bool
  | .staged => true
  | .stagedAlias => false
  | .ordinary => false

def StagedObject.sharesObject : StagedObject → Option Bool
  | .staged => some true
  | .stagedAlias => some true
  | .ordinary => some false

/-- A native path refuses an existing object exactly when the operator guard
protects it; `ToolContext::resolve_path` and `resolve_path_allow_create` both
apply that rule. -/
def nativePathRefused (object : StagedObject) : Bool :=
  isProtected object.isNamed object.sharesObject

/-- Each mount in the cases holds exactly its own object, so the mount is refused
exactly when that object is protected. Production inspects every regular file
under the mount; a mount holding no other protected object is the premise. -/
def mountRefused (object : StagedObject) : Bool :=
  nativePathRefused object

theorem staged_permission_objects_are_rejected_by_native_paths_and_plugin_mounts :
    nativePathRefused .staged = true ∧ nativePathRefused .stagedAlias = true ∧
      mountRefused .staged = true ∧ mountRefused .stagedAlias = true ∧
      nativePathRefused .ordinary = false ∧ mountRefused .ordinary = false := by
  decide

/-- One name of a path: which name the host takes it for, and which of its
spellings this is. A volume that ignores case takes each case of a name for it,
and Windows also the name with trailing dots or spaces or a stream suffix. -/
structure Spelled where
  name : Nat
  spelling : Nat
  deriving DecidableEq, Repr

/-- Whether a path that does not exist is a guarded path or lies below one.
`stored` is its nearest existing ancestor as the volume stored it, so it is
compared as spelled. Nothing stores how the `missing` names below it are
spelled, and on a volume that ignores case any spelling creates a guarded one;
a volume that tells case apart is refused names it would have kept apart. -/
def missingNamed (guarded stored missing : List Spelled) : Bool :=
  guarded.isPrefixOf (stored ++ missing) ||
    (stored.isPrefixOf guarded &&
      ((guarded.drop stored.length).map Spelled.name).isPrefixOf (missing.map Spelled.name))

theorem any_spelling_of_missing_guarded_names_is_named (stored rest asked below : List Spelled)
    (h : asked.map Spelled.name = rest.map Spelled.name) :
    missingNamed (stored ++ rest) stored (asked ++ below) = true := by
  simp [missingNamed, List.isPrefixOf_iff_prefix, h]

theorem stored_names_are_compared_as_spelled (guarded stored missing : List Spelled)
    (h : missingNamed guarded stored missing = true) :
    guarded <+: stored ++ missing ∨ stored <+: guarded := by
  simp only [missingNamed, Bool.or_eq_true, Bool.and_eq_true, List.isPrefixOf_iff_prefix] at h
  exact h.imp id And.left

/-- What a guarded path that is a link leads to. -/
inductive LinkTarget where
  | file
  | directory
  | missing
  deriving DecidableEq

/-- The object a file shares with operator state through a guarded link: the
file the link leads to (`isTarget`) or another one. The shell runs nothing from
a linked `shell.json`, so what that one leads to is not operator state. Any
other guarded link makes the file it leads to operator state, and one leading to
no file leaves every object unknown. -/
def sharedThroughLink (shellSettings : Bool) (leadsTo : LinkTarget) (isTarget : Bool) :
    Option Bool :=
  if shellSettings then some false
  else match leadsTo with
    | .file => some isTarget
    | .directory | .missing => none

/-- What the guard of one linked path refuses: the link's own name, what it
leads to, another file, and a mount of the folder holding what it leads to. -/
structure LinkRefusals where
  link : Bool
  leadsTo : Bool
  other : Bool
  folder : MountVerdict
  deriving DecidableEq

/-- Only a file is refused as what a link leads to: a directory or a missing
path has no object to share. -/
def linkedRefusals (shellSettings : Bool) (leadsTo : LinkTarget) : LinkRefusals :=
  let shared := sharedThroughLink shellSettings leadsTo
  let aliased := !shellSettings && leadsTo == .file
  { link := isProtected true (shared false)
    leadsTo := leadsTo == .file && isProtected false (shared true)
    other := isProtected false (shared false)
    folder := mountVerdict true
      (if shellSettings || leadsTo == .file then .outside else .uninspectable)
      [if aliased then .sharesOperatorObject else .ordinary] }

theorem a_linked_settings_file_guards_only_its_name (leadsTo : LinkTarget) :
    linkedRefusals true leadsTo = ⟨true, false, false, .clear⟩ := by
  cases leadsTo <;> decide

theorem another_link_guards_its_name_and_the_file_it_leads_to :
    linkedRefusals false .file = ⟨true, true, false, .reserved⟩ := by
  decide

/-- What a bounded command may do with a path the runtime keeps from it:
use what a link there leads to, and remove or replace the path itself. -/
structure CommandAccess where
  usesTarget : Bool
  replacesName : Bool
  deriving DecidableEq

/-- `linked` is whether the path is a link. A linked `shell.json` leaves what it
leads to alone, whatever that is, since the shell runs nothing from a link; the
link stays, since a file in its place could name a command. Denying the removal
and replacement is the OS sandbox's premise. -/
def commandAccess (shellSettings linked : Bool) : CommandAccess :=
  { usesTarget := shellSettings && linked, replacesName := false }

theorem no_command_replaces_a_kept_name (shellSettings linked : Bool) :
    (commandAccess shellSettings linked).replacesName = false := rfl

theorem a_command_uses_only_what_linked_settings_lead_to (shellSettings linked : Bool)
    (h : (commandAccess shellSettings linked).usesTarget = true) :
    shellSettings = true ∧ linked = true := by
  simpa [commandAccess] using h

end ToolPolicy.OperatorPaths
