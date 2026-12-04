namespace DocumentUpdateProjection

/-- DefraDB's CID selection reads the specified document's historical version,
and the composite commit's immediate field links identify changes made in
that version. Both reads use the same actor and transaction. A document with
no matching commit cannot provide changed fields. -/
def ready (documentVisible exactCommit : Bool) : Bool :=
  documentVisible && exactCommit

theorem requires_version_and_commit (documentVisible exactCommit : Bool) :
    ready documentVisible exactCommit = true ↔
      documentVisible = true ∧ exactCommit = true := by
  simp [ready]

end DocumentUpdateProjection
