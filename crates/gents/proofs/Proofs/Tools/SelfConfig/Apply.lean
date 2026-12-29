import Proofs.Tools.SelfConfig.Types

namespace SelfConfig

abbrev FieldValue := String

def Doc := FieldKey → Option FieldValue

def Doc.ofList (entries : List (FieldKey × FieldValue)) : Doc :=
  fun k => (entries.find? (fun e => e.1 == k)).map (·.2)

inductive PatchOp where
  | set (value : FieldValue)
  | clear
  deriving DecidableEq, Repr

def PatchOp.value : PatchOp → Option FieldValue
  | .set v => some v
  | .clear => none

structure PatchEntry where
  key : FieldKey
  op : PatchOp
  deriving DecidableEq, Repr

abbrev Patch := List PatchEntry

def applyEntry (t : Target) (doc : Doc) (e : PatchEntry) : Doc :=
  if e.key ∈ writableFields t then
    fun k => if k = e.key then e.op.value else doc k
  else
    doc

def applyPatch (t : Target) (doc : Doc) (p : Patch) : Doc :=
  p.foldl (applyEntry t) doc

def admissible (t : Target) (p : Patch) : Bool :=
  p.all (fun e => decide (e.key ∈ writableFields t))

def step (validate guard : Doc → Bool) (t : Target) (stored : Doc)
    (p : Patch) : Option Doc :=
  if admissible t p = true then
    if (validate (applyPatch t stored p) && guard (applyPatch t stored p))
        = true then
      some (applyPatch t stored p)
    else
      none
  else
    none

def Store := Target → Doc

def runStep (validate guard : Doc → Bool) (t : Target) (s : Store)
    (p : Patch) : Store × Bool :=
  match step validate guard t (s t) p with
  | some merged => (fun t' => if t' = t then merged else s t', true)
  | none => (s, false)

/-- The invoker's control over itself, projected from its Tools by the
canonical typed decoder (absent flags are false; absent categories select the
default set, which includes `tools`). Decode errors must fail the shared
validator; this model does not parse or duplicate the nested schema. -/
structure Control where
  /-- `self_config.enable_self_config`: the `config` tool exists. -/
  selfConfig : Bool
  /-- `agents`: the agents tool group on Tools. -/
  agents : Bool
  /-- `self_config.self_config_no_lockout`: this guard applies to later writes. -/
  noLockout : Bool
  /-- The effective self-config categories grant `tools`, the one category that
  can restore every Tools group and the categories. -/
  toolsAuthority : Bool
  deriving DecidableEq, Repr

def retained (old new : Bool) : Bool := !old || new

/-- No lockout (#1796) is the only lockout protection; operator grants are
bounded separately by `keepsGrants`. The Engineer is refused only a candidate
that turns off its self-config tool, or drops the agents group, the no-lockout
guard, or the `tools` authority it needs to restore any of them; dropping the
guard or that authority first would make the lockout a two-step edit. -/
def keepsControl (decode : Doc → Option Control) (stored candidate : Doc) : Bool :=
  match decode stored, decode candidate with
  | some old, some new =>
      new.selfConfig && retained old.agents new.agents
        && retained old.noLockout new.noLockout
        && retained old.toolsAuthority new.toolsAuthority
  | _, _ => false

/-- Operator-managed grants projected from a Tools document by the canonical
typed decoder; absent flags are false. A grant is an operator grant when the
Tools document carries it, and a write may carry it forward only when the
stored Tools or the invoker already holds it (`Grants.boundedBy`). -/
structure Grants where
  /-- `self_config.enable_pack_install`. -/
  packInstall : Bool
  /-- The `policy` self-config category: the policy resource and its
  grant and revoke commands. Held-bounded like pack installation, so an Agent
  cannot select it for itself or a sibling without holding it. -/
  policy : Bool
  /-- `self_config.enable_pack_authority`: a pack install grants what its
  plugins ask for, and plugin source compiles in the command sandbox. The
  Engineer preset carries it (maintainer decision, 2026-11-09); any other agent
  has it only through its own Tools, and a node owner narrows it by clearing
  the flag. Held-bounded like `packInstall`. -/
  packAuthority : Bool := false
  /-- `datastore.write_collections`: exact application collections writable via
  raw `db mutate`. Held-bounded like `packInstall`/`policy`, so an Agent with
  the `tools` category cannot widen its own `write_collections` beyond what is
  already stored or held. -/
  writeCollections : List String := []
  deriving DecidableEq, Repr

def Grants.bot : Grants := { packInstall := false, policy := false }

def Grants.le (a b : Grants) : Bool :=
  (!a.packInstall || b.packInstall) && (!a.policy || b.policy) &&
    (!a.packAuthority || b.packAuthority) &&
    a.writeCollections.all (fun col => b.writeCollections.contains col)

/-- Whether each grant the candidate `c` carries stays within its own bound
against the stored Tools `s` and the invoker's `held` grants; each grant is
judged on its own, never as a whole vector. -/
def Grants.boundedBy (c s held : Grants) : Bool :=
  (!c.packInstall || s.packInstall || held.packInstall) &&
    (!c.policy || s.policy || held.policy) &&
    (!c.packAuthority || s.packAuthority || held.packAuthority) &&
    c.writeCollections.all (fun col =>
      s.writeCollections.contains col || held.writeCollections.contains col)

/-- Raw observed inputs used to derive pack-authority ownership for one
collection relative to one pack in an install/preview graph:
- `declaredByThisPack`: declared in this pack's own schema SDL;
- `publishedByThisPackInThisInstall`: this pack is the publisher in this
  install (`Publish` on preview, or `receipt.requires_publication = true` on
  install);
- `alreadyLiveBeforeInstall`: collection already existed live on the node
  before this install (or was concurrently created before publish);
- `recordedIntroducedByThisPack`: live `PackInstallation` for this pack
  records `introduced_by_pack = true` for this collection;
- `recordedDeclaredByOtherPack`: any other installed pack's live
  `PackInstallation` records this collection;
- `publishedByOtherPackInSameGraph`: another pack in the same install graph
  already planned or published this collection;
- `protectedOrManaged`: protected datastore collection or runtime/replicated
  managed collection. -/
structure PackCollectionInputs where
  declaredByThisPack : Bool
  publishedByThisPackInThisInstall : Bool
  alreadyLiveBeforeInstall : Bool
  recordedIntroducedByThisPack : Bool
  recordedDeclaredByOtherPack : Bool
  publishedByOtherPackInSameGraph : Bool
  protectedOrManaged : Bool
  deriving DecidableEq, Repr

/-- Ownership facts for one collection declared by a pack's own schemas during
pack preview or install. -/
structure PackCollectionFact where
  name : String
  preExisting : Bool
  ownedByThisPack : Bool
  ownedByOtherPack : Bool
  protectedOrManaged : Bool
  deriving DecidableEq, Repr

/-- Derives `PackCollectionFact` from raw live and install-graph observations.
- `preExisting = false` only when this pack publishes the collection in this
  install, it was not already live before publish, and no other pack in the
  same graph already planned/published it.
- `ownedByThisPack` tracks strict introduction provenance
  (`recordedIntroducedByThisPack`), never co-owner `pack_owned` bookkeeping.
- `ownedByOtherPack` holds whenever another live `PackInstallation` records the
  collection or another pack in the same graph published it. -/
def derivePackCollectionFact (name : String) (i : PackCollectionInputs) :
    Option PackCollectionFact :=
  if i.declaredByThisPack then
    let preExisting :=
      i.alreadyLiveBeforeInstall || !i.publishedByThisPackInThisInstall ||
        i.publishedByOtherPackInSameGraph
    some
      { name
        preExisting
        ownedByThisPack := i.recordedIntroducedByThisPack
        ownedByOtherPack :=
          i.recordedDeclaredByOtherPack || i.publishedByOtherPackInSameGraph
        protectedOrManaged := i.protectedOrManaged }
  else
    none

/-- Whether a pack install may grant `datastore.write_collections` on a
declared collection under `self_config.enable_pack_authority`:
- the installer holds `packAuthority`,
- the collection is neither protected nor runtime/managed,
- no other pack owns or declares the collection (`ownedByOtherPack = false`),
- the collection is either newly introduced by this pack
  (`preExisting = false`) or previously introduced by this same pack
  (`ownedByThisPack = true`). -/
def packAuthorityWriteCollectionAdmitted
    (packAuthority preExisting ownedByThisPack ownedByOtherPack
      protectedOrManaged : Bool) : Bool :=
  packAuthority && !protectedOrManaged && !ownedByOtherPack &&
    (!preExisting || ownedByThisPack)

/-- Effective held grants for a single pack inside a pack preview/install:
`held`, extended with collections from `declared` admitted by
`packAuthorityWriteCollectionAdmitted`. Self-config writes outside pack
installation pass no declared pack collections and use `held` directly. -/
def Grants.forPackInstall (held : Grants) (declared : List PackCollectionFact) : Grants :=
  if held.packAuthority then
    let admitted := declared.filterMap fun f =>
      if packAuthorityWriteCollectionAdmitted held.packAuthority f.preExisting
          f.ownedByThisPack f.ownedByOtherPack f.protectedOrManaged then
        some f.name
      else
        none
    { held with writeCollections := held.writeCollections ++ admitted }
  else
    held

/-- A self-config write is accepted when every operator-managed grant of the
candidate stays within its own bound against the Tools document it replaces;
pack installation is held-bounded, so a holder may grant it to a sibling and
nobody else can. Unlike `keepsControl` this guard always runs: the native owner
calls it from the shared validate slot, not the opt-in no-lockout slot.
Job settings are configuration data: their validity and execution bounds are
checked by their owners, and native document authorization governs publication. -/
def keepsGrants (decode : Doc → Option Grants) (held : Grants) (stored candidate : Doc) :
    Bool :=
  match decode stored, decode candidate with
  | some s, some c => c.boundedBy s held
  | _, _ => false

/-- The grant bound across a reselection: bounded like `keepsGrants` from the
previously selected Tools; with no previous selection, bounded against
`Grants.bot`, so pack installation needs the invoker to hold it. A direct clone is checked against the
invoking agent's held grants in the same transaction that reads the source and
publishes the candidate. -/
def reselectionKeepsGrants (decode : Doc → Option Grants) (held : Grants)
    (before after : Option Doc) : Bool :=
  match before, after with
  | _, none => true
  | some storedTools, some candidateTools =>
      keepsGrants decode held storedTools candidateTools
  | none, some candidateTools => (decode candidateTools).any
      (fun c => c.boundedBy Grants.bot held)

/-- `reselectionKeepsGrants` on the Tools documents a Context or Agent
selects; `none` includes a reference to a missing document, which the reference
validator refuses on its own. -/
def chainKeepsGrants (decode : Doc → Option Grants) (held : Grants)
    (resolve : Doc → Option Doc) (stored candidate : Doc) : Bool :=
  reselectionKeepsGrants decode held (resolve stored) (resolve candidate)

/-- The invoker's reachability, projected from its own agent document:
`enabled` (absent is true). -/
structure Reach where
  enabled : Bool
  deriving DecidableEq, Repr

/-- The agent half of no lockout: the invoker stays enabled. Tags and every
other field stay editable.

Decision (maintainer, 2026-11-11, #3656): protect only against lockout. The
Engineer tag no longer has to be retained: it guarded the protected-agent rule,
which is gone, and it confers no grant (`SelfConfig.admission_ignores_catalog_tags`),
so dropping it removes nobody's access. -/
def keepsReach (decode : Doc → Option Reach) (stored candidate : Doc) : Bool :=
  match decode stored, decode candidate with
  | some _, some new => new.enabled
  | _, _ => false

end SelfConfig
