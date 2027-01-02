import Proofs.Tools.P2pReplication
import Proofs.Documents.CollectionAdmission
import Proofs.Conformance.Family

namespace P2pReplication
deriving instance Lean.ToJson for Verb, Facts, Refusal
end P2pReplication

namespace CollectionAdmission
deriving instance Lean.ToJson for AppCollectionFacts, AppCollectionRefusal
end CollectionAdmission

namespace Conformance.P2pReplication

open Lean _root_.P2pReplication

structure VerbInput where
  verb : Verb
  facts : Facts
  deriving ToJson

/-- Every verb under every combination of the facts it is judged on, replayed
through the Rust `replication::decide` the P2P tool calls. -/
@[conformance_family]
def verbCases : Family VerbInput (Option Refusal) where
  inputs :=
    let bools := [false, true]
    [Verb.schemaSync, .collectionsAdd, .collectionsRemove, .collectionsPull, .collectionsList].flatMap
      fun verb => bools.flatMap fun mutate => bools.flatMap fun administrator =>
        bools.flatMap fun enrolled => bools.map fun routeApplied =>
          { verb, facts := { mutate, administrator, enrolled, routeApplied } }
  model := fun i => decide i.verb i.facts

/-- Every combination of the facts that admit one application collection,
replayed through the Rust `decide_app_collection`. -/
@[conformance_family]
def collectionAdmissionCases :
    Family CollectionAdmission.AppCollectionFacts (Option CollectionAdmission.AppCollectionRefusal) where
  inputs :=
    let bools := [false, true]
    bools.flatMap fun managed => bools.map fun isView => { managed, isView }
  model := CollectionAdmission.decideAppCollection

end Conformance.P2pReplication
