import Proofs.Tools.DatastoreWrite
import Proofs.Conformance.Family

namespace Conformance.DatastoreWrite

open Lean _root_.DatastoreWrite

deriving instance ToJson for Fill
deriving instance ToJson for Field
deriving instance ToJson for Captured
deriving instance ToJson for Outcome
deriving instance ToJson for Stored
deriving instance ToJson for Update.MatchCount
deriving instance ToJson for Update.Outcome
deriving instance ToJson for Delete.Outcome

structure Input where
  collection : String
  fields : List Field
  supplied : List String
  surface : Option String
  correlation : Bool
  captured : List Captured
  deriving ToJson

structure Output where
  wellFormed : Bool
  exposed : List String
  outcome : Outcome
  written : Option (List Stored)
  deriving ToJson

private def bounded : List Field :=
  [⟨"drift_sig", true, .caller⟩, ⟨"summary", true, .caller⟩, ⟨"status", false, .caller⟩]

private def stamped : List Field :=
  [⟨"summary", true, .caller⟩, ⟨"run_id", false, .correlation⟩,
   ⟨"expected_total", false, .sourceField⟩]

private def sourced : List Field :=
  [⟨"summary", true, .caller⟩, ⟨"expected_total", false, .sourceField⟩]

private def requiredSourced : List Field :=
  [⟨"summary", true, .caller⟩, ⟨"expected_total", true, .sourceField⟩]

private def fixedLiteral : List Field :=
  [⟨"summary", true, .caller⟩, ⟨"status", false, .literal⟩]

private def nonEmpty (name : String) : Captured := ⟨name, true⟩
private def blank (name : String) : Captured := ⟨name, false⟩

@[conformance_family]
def toolCall : Family Input Output where
  inputs :=
    (protectedCollections ++ ["ActionRequest"]).map (fun collection =>
      ⟨collection, bounded, ["drift_sig", "summary", "status"], none, false, []⟩) ++
    [ ⟨"ActionRequest", bounded, ["drift_sig", "summary"], none, false, []⟩
    , ⟨"ActionRequest", stamped, ["summary", "run_id"], none, true, [nonEmpty "expected_total"]⟩
    , ⟨"ActionRequest", stamped, ["summary", "run_id"], some "results", true, [nonEmpty "expected_total"]⟩
    , ⟨"ActionRequest", stamped, ["summary", "expected_total"], none, true, [nonEmpty "expected_total"]⟩
    , ⟨"ActionRequest", stamped, ["summary"], none, true, [nonEmpty "expected_total"]⟩
    , ⟨"ActionRequest", stamped, ["summary"], none, false, [nonEmpty "expected_total"]⟩
    , ⟨"ActionRequest", stamped, [], none, true, [nonEmpty "expected_total"]⟩
    , ⟨"ActionRequest", sourced, ["summary"], none, true, []⟩
    , ⟨"ActionRequest", sourced, ["summary"], none, true, [blank "expected_total"]⟩
    , ⟨"ActionRequest", sourced, ["summary"], none, true, [nonEmpty "expected_total"]⟩
    , ⟨"ActionRequest", requiredSourced, ["summary"], none, true, []⟩
    , ⟨"ActionRequest", requiredSourced, ["summary"], none, true, [blank "expected_total"]⟩
    , ⟨"ActionRequest", requiredSourced, ["summary"], none, true, [nonEmpty "expected_total"]⟩
    , ⟨"ActionRequest", fixedLiteral, ["summary"], none, false, []⟩
    , ⟨"ActionRequest", fixedLiteral, ["summary", "status"], none, false, []⟩
    , ⟨"ActionRequest", fixedLiteral, ["summary", "status"], some "results", false, []⟩ ]
  model := fun i =>
    let request : Request := ⟨i.correlation, i.captured⟩
    { wellFormed := wellFormed i.collection
      exposed := exposed i.fields
      outcome := _root_.DatastoreWrite.call i.collection i.fields i.supplied request
      written := written i.collection i.fields i.supplied request }

structure UpdateDeclarationInput where
  collection : String
  managed : Bool
  fields : List Field
  keys : List String
  deriving ToJson

@[conformance_family]
def updateDeclaration : Family UpdateDeclarationInput Bool where
  inputs :=
    [ ⟨"Ticket", false, [⟨"status", true, .caller⟩], []⟩
    , ⟨"Ticket", false, [⟨"status", false, .literal⟩], []⟩
    , ⟨"Ticket", false, [⟨"status", true, .literal⟩], []⟩
    , ⟨"Ticket", false, [⟨"run_id", true, .correlation⟩], []⟩
    , ⟨"Ticket", false, [⟨"requester_did", false, .caller⟩], []⟩
    , ⟨"Ticket", false, [⟨"requester_did", false, .literal⟩], []⟩
    , ⟨"Ticket", false, [⟨"requester_did", false, .correlation⟩], []⟩
    , ⟨"Ticket", false, [⟨"requester_did", false, .sourceField⟩], []⟩
    , ⟨"Ticket", false, [⟨"status", true, .caller⟩], ["ticket_id"]⟩
    , ⟨"Ticket", false, [⟨"ticket_id", false, .caller⟩, ⟨"status", true, .caller⟩], ["ticket_id"]⟩
    , ⟨"Ticket", false, [⟨"ticket_id", false, .correlation⟩, ⟨"status", false, .literal⟩], ["ticket_id"]⟩
    , ⟨"Ticket", false, [], []⟩
    , ⟨"Ticket", false, [⟨"ticket_id", true, .caller⟩], ["ticket_id"]⟩
    , ⟨"Ticket", false, [⟨"status", true, .caller⟩], ["ticket_id", "ticket_id"]⟩
    , ⟨"Ticket", false, [⟨"_docID", true, .caller⟩, ⟨"status", true, .caller⟩], []⟩
    , ⟨"Ticket", false, [⟨"_signer", true, .caller⟩, ⟨"status", true, .caller⟩], []⟩
    , ⟨"Ticket", false, [⟨"status", true, .caller⟩], ["_docID"]⟩
    , ⟨"Ticket", false, [⟨"status", true, .caller⟩], ["_signer"]⟩
    , ⟨"Ticket", false, [⟨"status", true, .caller⟩, ⟨"status", false, .caller⟩], []⟩
    , ⟨"EvalRun", false, [⟨"status", true, .caller⟩], []⟩
    , ⟨"Agent", true, [⟨"status", true, .caller⟩], []⟩ ]
  model := fun d => Update.wellFormedDeclaration d.collection d.managed d.fields d.keys

structure UpdateCallInput where
  collection : String
  fields : List Field
  keys : List String
  supplied : List String
  correlation : Bool
  captured : List Captured
  matchCount : Update.MatchCount
  acpAllowsUpdate : Bool
  deriving ToJson

structure UpdateCallOutput where
  exposed : List String
  outcome : Update.Outcome
  written : Option (List Stored)
  deriving ToJson

private def byDocIdFields : List Field :=
  [⟨"status", false, .caller⟩, ⟨"notes", false, .caller⟩]

private def litApproveFields : List Field :=
  [⟨"status", false, .literal⟩, ⟨"reviewer", true, .caller⟩]

private def updateStampedFields : List Field :=
  [⟨"status", false, .literal⟩, ⟨"run_id", false, .correlation⟩, ⟨"note", false, .sourceField⟩]

private def keyedWithFilledKey : List Field :=
  [⟨"ticket_id", false, .sourceField⟩, ⟨"status", false, .literal⟩]

private def keyedFilledKeyAndRequiredCaller : List Field :=
  [⟨"ticket_id", false, .sourceField⟩, ⟨"reviewer", true, .caller⟩]

@[conformance_family]
def updateToolCall : Family UpdateCallInput UpdateCallOutput where
  inputs :=
    [ ⟨"EvalRun", byDocIdFields, [], ["_docID", "status"], false, [], .one, true⟩
    , ⟨"Ticket", byDocIdFields, [], ["status"], false, [], .one, true⟩
    , ⟨"Ticket", byDocIdFields, [], ["status", "bogus"], false, [], .one, true⟩
    , ⟨"Ticket", byDocIdFields, [], ["_docID"], false, [], .one, true⟩
    , ⟨"Ticket", byDocIdFields, [], ["_docID", "status"], false, [], .none, true⟩
    , ⟨"Ticket", byDocIdFields, [], ["_docID", "status"], false, [], .one, true⟩
    , ⟨"Ticket", byDocIdFields, [], ["_docID", "status"], false, [], .one, false⟩
    , ⟨"Ticket", litApproveFields, [], ["_docID", "reviewer"], false, [], .one, true⟩
    , ⟨"Ticket", litApproveFields, [], ["_docID", "reviewer", "status"], false, [], .one, true⟩
    , ⟨"Ticket", litApproveFields, [], ["_docID"], false, [], .one, true⟩
    , ⟨"Ticket", litApproveFields, ["ticket_id"], ["reviewer"], false, [], .one, true⟩
    , ⟨"Ticket", litApproveFields, ["ticket_id"], ["ticket_id", "reviewer"], false, [], .none, true⟩
    , ⟨"Ticket", litApproveFields, ["ticket_id"], ["ticket_id", "reviewer"], false, [], .several, true⟩
    , ⟨"Ticket", litApproveFields, ["ticket_id"], ["ticket_id", "reviewer"], false, [], .one, true⟩
    , ⟨"Ticket", litApproveFields, ["ticket_id"], ["ticket_id", "reviewer"], false, [], .one, false⟩
    , ⟨"Ticket", updateStampedFields, ["ticket_id"], ["ticket_id"], true, [nonEmpty "note"], .one, true⟩
    , ⟨"Ticket", updateStampedFields, ["ticket_id"], ["ticket_id"], false, [nonEmpty "note"], .one, true⟩
    , ⟨"Ticket", keyedWithFilledKey, ["ticket_id"], [], false, [nonEmpty "ticket_id"], .one, true⟩
    , ⟨"Ticket", keyedWithFilledKey, ["ticket_id"], [], false, [], .one, true⟩
    , ⟨"Ticket", keyedWithFilledKey, ["ticket_id"], ["ticket_id"], false, [nonEmpty "ticket_id"], .one, true⟩
    , ⟨"Ticket", keyedFilledKeyAndRequiredCaller, ["ticket_id"], [], false, [], .one, true⟩ ]
  model := fun i =>
    let request : Request := ⟨i.correlation, i.captured⟩
    { exposed := Update.exposed i.fields i.keys
      outcome := Update.call i.collection i.fields i.keys i.supplied request i.matchCount i.acpAllowsUpdate
      written := Update.written i.collection i.fields i.keys i.supplied request i.matchCount i.acpAllowsUpdate }

structure DeleteDeclarationInput where
  collection : String
  managed : Bool
  fields : List Field
  keys : List String
  deriving ToJson

@[conformance_family]
def deleteDeclaration : Family DeleteDeclarationInput Bool where
  inputs :=
    [ ⟨"Ticket", false, [], []⟩
    , ⟨"Ticket", false, [], ["ticket_id"]⟩
    , ⟨"Ticket", false, [⟨"ticket_id", false, .caller⟩], ["ticket_id"]⟩
    , ⟨"Ticket", false, [⟨"ticket_id", false, .correlation⟩], ["ticket_id"]⟩
    , ⟨"Ticket", false, [⟨"ticket_id", false, .sourceField⟩], ["ticket_id"]⟩
    , ⟨"Ticket", false, [⟨"ticket_id", false, .literal⟩], ["ticket_id"]⟩
    , ⟨"Ticket", false, [⟨"ticket_id", true, .literal⟩], ["ticket_id"]⟩
    , ⟨"Ticket", false, [⟨"ticket_id", true, .correlation⟩], ["ticket_id"]⟩
    , ⟨"Ticket", false, [⟨"requester_did", false, .caller⟩], ["requester_did"]⟩
    , ⟨"Ticket", false, [⟨"requester_did", false, .literal⟩], ["requester_did"]⟩
    , ⟨"Ticket", false, [⟨"requester_did", false, .correlation⟩], ["requester_did"]⟩
    , ⟨"Ticket", false, [⟨"requester_did", false, .sourceField⟩], ["requester_did"]⟩
    , ⟨"Ticket", false, [⟨"status", false, .caller⟩], []⟩
    , ⟨"Ticket", false, [⟨"status", false, .literal⟩], ["ticket_id"]⟩
    , ⟨"Ticket", false, [], ["ticket_id", "ticket_id"]⟩
    , ⟨"Ticket", false, [⟨"ticket_id", false, .caller⟩, ⟨"ticket_id", false, .literal⟩], ["ticket_id"]⟩
    , ⟨"Ticket", false, [⟨"_docID", false, .caller⟩], ["_docID"]⟩
    , ⟨"Ticket", false, [], ["_docID"]⟩
    , ⟨"Ticket", false, [], ["_signer"]⟩
    , ⟨"EvalRun", false, [], []⟩
    , ⟨"Agent", true, [], []⟩ ]
  model := fun d => Delete.wellFormedDeclaration d.collection d.managed d.fields d.keys

structure DeleteCallInput where
  collection : String
  managed : Bool
  fields : List Field
  keys : List String
  supplied : List String
  correlation : Bool
  captured : List Captured
  matchCount : Update.MatchCount
  acpAllowsDelete : Bool
  deriving ToJson

structure DeleteCallOutput where
  exposed : List String
  outcome : Delete.Outcome
  deletedCount : Nat
  deriving ToJson

private def deleteKeyedSourceFill : List Field :=
  [⟨"ticket_id", false, .sourceField⟩]

private def deleteKeyedCorrFill : List Field :=
  [⟨"run_id", false, .correlation⟩]

private def deleteKeyedLitFill : List Field :=
  [⟨"status", false, .literal⟩]

@[conformance_family]
def deleteToolCall : Family DeleteCallInput DeleteCallOutput where
  inputs :=
    [ ⟨"EvalRun", false, [], [], ["_docID"], false, [], .one, true⟩
    , ⟨"Agent", true, [], [], ["_docID"], false, [], .one, true⟩
    , ⟨"Ticket", false, [], [], [], false, [], .one, true⟩
    , ⟨"Ticket", false, [], [], ["_docID", "bogus"], false, [], .one, true⟩
    , ⟨"Ticket", false, [], [], ["_docID"], false, [], .none, true⟩
    , ⟨"Ticket", false, [], [], ["_docID"], false, [], .one, true⟩
    , ⟨"Ticket", false, [], [], ["_docID"], false, [], .one, false⟩
    , ⟨"Ticket", false, [], ["ticket_id"], [], false, [], .one, true⟩
    , ⟨"Ticket", false, [], ["ticket_id"], ["ticket_id"], false, [], .none, true⟩
    , ⟨"Ticket", false, [], ["ticket_id"], ["ticket_id"], false, [], .several, true⟩
    , ⟨"Ticket", false, [], ["ticket_id"], ["ticket_id"], false, [], .one, true⟩
    , ⟨"Ticket", false, [], ["ticket_id"], ["ticket_id"], false, [], .one, false⟩
    , ⟨"Ticket", false, deleteKeyedSourceFill, ["ticket_id"], [], false, [nonEmpty "ticket_id"], .one, true⟩
    , ⟨"Ticket", false, deleteKeyedSourceFill, ["ticket_id"], [], false, [], .one, true⟩
    , ⟨"Ticket", false, deleteKeyedSourceFill, ["ticket_id"], ["ticket_id"], false, [nonEmpty "ticket_id"], .one, true⟩
    , ⟨"Ticket", false, deleteKeyedCorrFill, ["ticket_id", "run_id"], ["ticket_id"], true, [], .one, true⟩
    , ⟨"Ticket", false, deleteKeyedCorrFill, ["ticket_id", "run_id"], ["ticket_id"], false, [], .one, true⟩
    , ⟨"Ticket", false, deleteKeyedCorrFill, ["ticket_id", "run_id"], ["ticket_id", "run_id"], true, [], .one, true⟩
    , ⟨"Ticket", false, deleteKeyedLitFill, ["ticket_id", "status"], ["ticket_id"], false, [], .one, true⟩
    , ⟨"Ticket", false, deleteKeyedLitFill, ["ticket_id", "status"], ["ticket_id", "status"], false, [], .one, true⟩ ]
  model := fun i =>
    let request : Request := ⟨i.correlation, i.captured⟩
    let outcome := Delete.call i.collection i.managed i.fields i.keys i.supplied request i.matchCount i.acpAllowsDelete
    { exposed := Delete.exposed i.fields i.keys
      outcome := outcome
      deletedCount := if outcome == .deleted then 1 else 0 }

end Conformance.DatastoreWrite
