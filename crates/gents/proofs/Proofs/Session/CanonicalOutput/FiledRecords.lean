import Proofs.Session.CanonicalOutput.Reconstruction

/-!
# Output records of one session

A record's request and source are its author's text, and several sessions may
hold records that carry the same ones. A closure is therefore resolved among the
records filed in its own session: `recordsBeside` selects them, and every
resolution of `Reconstruction` runs on that selection.
-/
namespace CanonicalOutput

structure Filed where
  session : SessionId
  record : Segment
  deriving DecidableEq, Repr

/-- The records filed in the session of the record `close` names. -/
def recordsBeside (records : List Filed) (close : DocId) : List Segment :=
  match records.find? (·.record.id == close) with
  | none => []
  | some closing => (records.filter (·.session == closing.session)).map (·.record)

/-- `reconstructPayload` among the records of the closure's own session. -/
def reconstructFiled (records : List Filed) (ref : PayloadRef) :
    Except ReconstructionError (Declaration × List UInt8) :=
  reconstructPayload (recordsBeside records ref.closeId) [] ref

/-- A record of another session changes no payload, whatever it carries. -/
theorem another_sessions_record_changes_nothing (records : List Filed) (ref : PayloadRef)
    (closing other : Filed)
    (found : records.find? (·.record.id == ref.closeId) = some closing)
    (elsewhere : other.session ≠ closing.session) :
    reconstructFiled (records ++ [other]) ref = reconstructFiled records ref := by
  simp [reconstructFiled, recordsBeside, List.find?_append, found, List.filter_append, elsewhere]

end CanonicalOutput
