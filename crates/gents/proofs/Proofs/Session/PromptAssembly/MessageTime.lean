import Init

namespace PromptAssembly.MessageTime

inductive Mode where
  | none
  | user
  | userAndTools
  | all
  deriving DecidableEq, Repr

inductive Kind where
  | operator
  | completion
  | assistant
  | unknown
  deriving DecidableEq, Repr

structure OperatorEvidence where
  personOrigin : Bool
  clientSigner : Bool
  validReceipt : Bool
  exactHeaderBinding : Bool
  parentOrRuntimeSource : Bool
  deriving DecidableEq, Repr

/-- An authored operator timestamp relies on a verified User receipt and its
canonical prompt or folded publication. Incomplete lineage leaves the origin
unknown. A steering queue label alone carries no operator authority. -/
def isOperator (evidence : OperatorEvidence) : Bool :=
  evidence.personOrigin && evidence.clientSigner && evidence.validReceipt &&
    evidence.exactHeaderBinding && !evidence.parentOrRuntimeSource

@[simp] theorem parentSourceIsNotOperator (evidence : OperatorEvidence)
    (parent : evidence.parentOrRuntimeSource = true) : isOperator evidence = false := by
  simp [isOperator, parent]

/-- The runtime observes the native publication's stored time. The predecessor
is the earlier operator turn or the exact ToolCall start, resolved from its
durable identity before narrowing the provider history. A fork, replay or
history rewrite does not supply a different clock or predecessor. -/
structure PersistedTime where
  created : Option Int
  predecessor : Option Int
  deriving DecidableEq, Repr

structure Stamp where
  created : Int
  elapsed : Option Nat
  deriving DecidableEq, Repr

def enabled : Mode → Kind → Bool
  | .none, _ => false
  | .user, .operator => true
  | .user, _ => false
  | .userAndTools, .operator => true
  | .userAndTools, .completion => true
  | .userAndTools, _ => false
  | .all, .unknown => false
  | .all, _ => true

def elapsed (created : Int) (predecessor : Option Int) : Option Nat :=
  match predecessor with
  | none => none
  | some previous => if previous ≤ created then some (created - previous).toNat else none

/-- Opt-in provider input metadata. Unsupported or unauthenticated provenance
is `unknown`; the provider stamp never comes from authored message text. -/
def stamp (mode : Mode) (kind : Kind) (time : PersistedTime) : Option Stamp :=
  if enabled mode kind then
    time.created.map fun created => ⟨created, elapsed created time.predecessor⟩
  else none

@[simp] theorem disabled (kind : Kind) (time : PersistedTime) :
    stamp .none kind time = none := by
  simp [stamp, enabled]

@[simp] theorem unknown_origin (mode : Mode) (time : PersistedTime) :
    stamp mode .unknown time = none := by
  cases mode <;> simp [stamp, enabled]

@[simp] theorem missing_time (mode : Mode) (kind : Kind) (previous : Option Int) :
    stamp mode kind ⟨none, previous⟩ = none := by
  cases h : enabled mode kind <;> simp [stamp, h]

theorem replay_stable (mode : Mode) (kind : Kind) (first second : PersistedTime)
    (same : first = second) : stamp mode kind first = stamp mode kind second := by
  cases same
  rfl

theorem no_negative_elapsed (created previous : Int) (h : created < previous) :
    elapsed created (some previous) = none := by
  simp [elapsed, Int.not_le_of_gt h]

example : stamp .none .operator ⟨some 120, some 60⟩ = none := by decide
example : stamp .user .operator ⟨some 120, some 60⟩ = some ⟨120, some 60⟩ := by decide
example : stamp .user .completion ⟨some 120, some 60⟩ = none := by decide
example : stamp .userAndTools .completion ⟨some 120, some 60⟩ = some ⟨120, some 60⟩ := by decide
example : stamp .userAndTools .assistant ⟨some 120, some 60⟩ = none := by decide
example : stamp .all .assistant ⟨some 120, none⟩ = some ⟨120, none⟩ := by decide
example : stamp .all .operator ⟨some 60, some 120⟩ = some ⟨60, none⟩ := by decide
example : stamp .all .unknown ⟨some 120, some 60⟩ = none := by decide
example : stamp .user .operator ⟨some (-120), some (-180)⟩ = some ⟨-120, some 60⟩ := by decide

end PromptAssembly.MessageTime
