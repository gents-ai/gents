namespace Identity.ReplicatedDocument

/-- What a node's own schema says of the collection an incoming document names.
`protocol` is a discovery or enrollment collection of Gents' own routes,
`managed` any other collection Gents owns, `application` a collection it does
not. -/
inductive Collection where
  | protocol
  | managed
  | application
  deriving DecidableEq, Repr

/-- Whether a node keeps a document another peer sends.

External premise: DefraDB merges a replicated document without deciding its
`create` gate, and its relationships do not replicate, so a merged document may
name any parent and, under the embedded access store, is registered to nobody
and readable by everyone. A managed document therefore enters a home only
through a local create, which the gate decides. The filter is asked before a
pushed document is stored and again when it merges. -/
def keeps : Collection → Bool
  | .protocol => true
  | .managed => false
  | .application => true

theorem a_managed_document_is_created_only_locally : keeps .managed = false := rfl

end Identity.ReplicatedDocument
