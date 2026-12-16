import Proofs.Observe.FileInventory.Source

namespace FileInventory.FileImages

/-- The origin session scope of a physical tool's capture. Retained images stay
bound to it; native document ACP alone decides who may read them. -/
structure Scope where
  requester : String
  node : String
  session : String
  deriving DecidableEq, Repr

/-- An inventory copy selects the destination session; the physical tool and retained
versions keep their original session. Native ACP must permit each source read. This
mapping changes no document relationship and confers no read authority. -/
def readScope (selected source : Scope) (bindingMatches : Bool) : Option Scope :=
  if bindingMatches && selected.requester != "" && selected.node != "" &&
      selected.session != "" && source.session != "" &&
      selected.requester == source.requester && selected.node == source.node
  then some source else none

theorem copied_inventory_reads_original_scope (selected source : Scope)
    (allowed : readScope selected source true = some source) :
    (readScope selected source true).map (·.session) = some source.session := by
  simp [allowed]

/-- Who else may read what an Agent's file tool captured: the requester of its session
and, when a session on this node started that request, that session's requester. The
Agent owns the capture, so it needs no grant. Being shared a session grants nothing here.

Decision: a session an Agent starts has that Agent as its requester, so without the
second reader the person whose chat started it could not review its edits. A request
started from another node names a requester this node did not admit, so it adds none.

Decision: `startedBy` counts only when `verified`: it is the starter the session records
under a creation receipt the runtime signed once it had checked the signed parent request
and tool call that started the session (`AgentSession.observedStarter`). A request's input
claims a source its submitter chose, so a claim alone grants nobody. -/
def captureReaders (node owner : String) (requester : Option String)
    (startedBy : Option Scope) (verified : Bool) : List String :=
  let starter := match startedBy with
    | some source =>
      if verified ∧ source.node = node ∧ some source.requester ≠ requester
      then [source.requester] else []
    | none => []
  (requester.toList ++ starter).filter (fun reader => reader != "" && reader != owner)

theorem capture_reader_is_a_requester (node owner reader : String) (requester : Option String)
    (startedBy : Option Scope) (verified : Bool)
    (read : reader ∈ captureReaders node owner requester startedBy verified) :
    requester = some reader ∨
      verified = true ∧
        ∃ source, startedBy = some source ∧ source.node = node ∧ source.requester = reader := by
  have named := (List.mem_filter.mp read).1
  rcases List.mem_append.mp named with own | started
  · left
    cases requester <;> simp_all
  · right
    cases startedBy with
    | none => simp at started
    | some source =>
      dsimp only at started
      split at started
      · next granted =>
        exact ⟨of_decide_eq_true (by simpa using granted.1), source, rfl, granted.2.1,
          (List.mem_singleton.mp started).symm⟩
      · simp at started

theorem an_unverified_claim_grants_nobody (node owner reader : String)
    (requester : Option String) (startedBy : Option Scope)
    (read : reader ∈ captureReaders node owner requester startedBy false) :
    requester = some reader := by
  rcases capture_reader_is_a_requester node owner reader requester startedBy false read with
    own | ⟨never, _⟩
  · exact own
  · cases never

theorem capture_owner_needs_no_grant (node owner : String) (requester : Option String)
    (startedBy : Option Scope) (verified : Bool) :
    owner ∉ captureReaders node owner requester startedBy verified := by
  intro read
  simpa using (List.mem_filter.mp read).2

end FileInventory.FileImages
