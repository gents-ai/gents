/-! Custody of a store's at-rest key: what preparing, resuming and
loading a custody record do, given whether the store has data and whether its
key file exists. -/

namespace StoreKeyCustody

inductive Outcome where
  | prepared
  | created
  | loaded
  | unencryptedStore
  | unrecordedKeyFile
  | missingStoreKey
  | foreignVersion
  | fileCustodyUnsupported
  deriving DecidableEq, Repr

inductive KeyFile where
  | absent | unchanged | created
  deriving DecidableEq, Repr

structure Step where
  outcome : Outcome
  keyFile : KeyFile
  /-- For a refusal of the store itself: whether an older build wrote it, so
  that starting fresh is offered. A store another version wrote is never
  offered for deletion. -/
  older : Option Bool
  deriving DecidableEq, Repr

def Outcome.older : Outcome → Option Bool
  | .unencryptedStore | .missingStoreKey | .fileCustodyUnsupported => some true
  | .foreignVersion => some false
  | _ => none

def unchanged (keyPresent : Bool) (outcome : Outcome) : Step :=
  { outcome, keyFile := if keyPresent then .unchanged else .absent, older := outcome.older }

/-- Allocating custody for a store that has none. External premise: a
Regolith store with data has a `MANIFEST`, which is what `storeData` reads.
A store with data and no record was written unencrypted, and whatever
already sits at the key file's path is someone else's. iOS requires Keychain custody. -/
def prepare (fileAllowed keychain storeData keyPresent : Bool) : Step :=
  unchanged keyPresent <|
    if !fileAllowed && !keychain then .fileCustodyUnsupported
    else if storeData then .unencryptedStore
    else if keyPresent then .unrecordedKeyFile
    else .prepared

/-- A recorded file key is admissible only on a platform that supports it. -/
def load (fileAllowed currentVersion keyPresent : Bool) : Step :=
  unchanged keyPresent <|
    if !currentVersion then .foreignVersion
    else if !fileAllowed then .fileCustodyUnsupported
    else if keyPresent then .loaded
    else .missingStoreKey

/-- A recorded intent creates its key only while the store has no data: once
data exists, the key that encrypted it is gone and no new key can read it. -/
def resume (fileAllowed currentVersion keyPresent storeData : Bool) : Step :=
  if fileAllowed && currentVersion && !keyPresent && !storeData then
    { outcome := .created, keyFile := .created, older := none }
  else load fileAllowed currentVersion keyPresent

theorem an_existing_key_file_is_never_replaced (a b c : Bool) :
    (prepare true a b true).keyFile = .unchanged
      ∧ (load true a true).keyFile = .unchanged
      ∧ (resume true a true b).keyFile = .unchanged
      ∧ (prepare true a b c).keyFile ≠ .created ∧ (load true a c).keyFile ≠ .created := by
  cases a <;> cases b <;> cases c <;> decide

theorem a_key_is_created_only_for_a_store_without_data
    (fileAllowed currentVersion keyPresent storeData : Bool)
    (h : (resume fileAllowed currentVersion keyPresent storeData).keyFile = .created) :
    currentVersion = true ∧ keyPresent = false ∧ storeData = false := by
  cases fileAllowed <;> cases currentVersion <;> cases keyPresent <;> cases storeData <;> simp_all [resume, load, unchanged]

theorem a_lost_key_of_a_store_with_data_is_a_refusal :
    (resume true true false true).outcome = .missingStoreKey := rfl

theorem the_custody_choice_does_not_change_the_refusal (storeData keyPresent : Bool) :
    prepare true true storeData keyPresent = prepare true false storeData keyPresent := rfl

theorem a_foreign_version_is_never_offered_for_deletion (keyPresent : Bool) :
    (load true false keyPresent).older = some false := by
  cases keyPresent <;> rfl

theorem forbidden_file_custody_never_creates_a_key (keyPresent storeData : Bool) :
    (resume false true keyPresent storeData).outcome = .fileCustodyUnsupported := rfl

inductive PrincipalAction where
  | create | missing | invalid | lookup
  deriving DecidableEq, Repr

/-- A 16-byte UUID is the only accepted principal reference. A caller with
recorded metadata requires the existing identity, even if the file is absent. -/
def principal (create present valid : Bool) : PrincipalAction :=
  if !present then (if create then .create else .missing)
  else if valid then .lookup else .invalid

inductive Publication where
  | retain | adopt | rollback | retainOnError
  deriving DecidableEq, Repr

/-- External premise: persist_noclobber publishes at most one reference.
A directory sync error follows publication, so the reference may already
be visible. Only a losing or unpublished candidate can be deleted. -/
def publication (published failed : Bool) : Publication :=
  if published then (if failed then .retainOnError else .retain)
  else if failed then .rollback else .adopt

theorem a_published_key_is_retained (failed : Bool) :
    publication true failed ≠ .rollback ∧ publication true failed ≠ .adopt := by
  cases failed <;> decide

end StoreKeyCustody
