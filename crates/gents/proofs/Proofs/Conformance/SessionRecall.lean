import Proofs.Tools.Memory.SessionRecall
import Proofs.Conformance.Family

namespace Conformance.SessionRecall

open Lean Tools.Memory.SessionRecall

deriving instance ToJson for Source, Scope, Reader, Session

structure RecallInput where
  scenario : String
  reader : Reader
  session : Option Session
  deriving ToJson

def aliceScope : Scope := ⟨"did:key:node", "did:key:agent", some "did:key:alice", false⟩

def reader : Reader :=
  { scope := aliceScope, sessionId := "current", recallNative := true, recallImported := true }

def earlier : Session :=
  { scope := aliceScope, sessionId := "earlier", source := .native, archived := false }

def inScope (scope : Scope) : Reader × Option Session :=
  ({ reader with scope }, some { earlier with scope })

/-- Every combination of the switches, the source and archiving, then each
scope field differing alone, then the scopes that name no direct requester,
shared by the request and the session. -/
def cases : List RecallInput :=
  ([false, true].flatMap fun recallNative => [false, true].flatMap fun recallImported =>
    [Source.native, .imported].flatMap fun source => [false, true].map fun archived =>
      { scenario := s!"switches_{recallNative}_{recallImported}_{reprStr source}_{archived}"
        reader := { reader with recallNative, recallImported }
        session := some { earlier with source, archived } }) ++
  [ { scenario := "unreadable", reader, session := none },
    { scenario := "current_session", reader,
      session := some { earlier with sessionId := "current" } },
    { scenario := "another_requester", reader,
      session := some { earlier with scope := { aliceScope with requesterDid := some "did:key:bob" } } },
    { scenario := "unattributed_session", reader,
      session := some { earlier with scope := { aliceScope with requesterDid := none } } },
    { scenario := "another_agent", reader,
      session := some { earlier with scope := { aliceScope with agentDid := "did:key:peer" } } },
    { scenario := "another_node", reader,
      session := some { earlier with scope := { aliceScope with nodeDid := "did:key:other" } } },
    { scenario := "delegated_session", reader,
      session := some { earlier with scope := { aliceScope with startedBySession := true } } } ] ++
  ([ ("both_unattributed", { aliceScope with requesterDid := none }),
     ("both_self_requested", { aliceScope with requesterDid := some "did:key:agent" }),
     ("both_delegated",
       { aliceScope with requesterDid := some "did:key:caller", startedBySession := true }) ].map
    fun (scenario, scope) =>
      { scenario, reader := (inScope scope).1, session := (inScope scope).2 })

@[conformance_family]
def recall : Family RecallInput Bool where
  inputs := cases
  model := fun input => recallable input.reader input.session

end Conformance.SessionRecall
