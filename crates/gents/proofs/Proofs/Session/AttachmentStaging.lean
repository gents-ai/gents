/-! A session stores each attached file once, as one `Attachment` document named
by the digest of its bytes. Signed requests and messages name the file. -/

namespace AttachmentStaging

inductive Decision where
  | create | reuse | refuse
  deriving DecidableEq, Repr

/-- What the transaction that publishes a reference does about its file, once
per distinct digest. `held`: the session stores this digest with the size the
reference names; a document with another size is not the file. `bytesGiven`: the
writer brought the file. A reference whose file is neither held nor given is
refused with the whole transaction, so no committed reference lacks its file.

External premise: the unique index on the session and the digest lets one of
two concurrent creates commit and aborts the other as a conflict; its rebuild
reads the file as held (`TransactionFence.a_unique_index_fences_twin_arrivals`). -/
def decide (held bytesGiven : Bool) : Decision :=
  if held then .reuse else if bytesGiven then .create else .refuse

theorem accepted_reference_has_its_file (held given : Bool)
    (accepted : decide held given ≠ .refuse) : held ∨ given := by
  cases held <;> cases given <;> simp_all [decide]

theorem held_file_is_never_created_again (given : Bool) : decide true given = .reuse := rfl

inductive ReadOutcome where
  | bytes | missing | changed
  deriving DecidableEq, Repr

/-- What a reader of one reference returns: the stored bytes only when they
have the referenced size and digest. Without a stored file nothing else was
observed, so the answer is `missing` whatever the other two say. -/
def readOutcome (found sizeMatches digestMatches : Bool) : ReadOutcome :=
  if !found then .missing
  else if sizeMatches && digestMatches then .bytes
  else .changed

theorem only_matching_bytes_are_returned (found sizeMatches digestMatches : Bool)
    (returned : readOutcome found sizeMatches digestMatches = .bytes) :
    found ∧ sizeMatches ∧ digestMatches := by
  cases found <;> cases sizeMatches <;> cases digestMatches <;> simp_all [readOutcome]

end AttachmentStaging
