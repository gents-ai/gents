import Proofs.Conformance.Family
import Proofs.ToolCalls.Triggers.Identity

namespace Conformance.VersionedReceipts

open Lean Triggers.Durable

structure ReceiptInput where
  owner : String
  trigger : String
  collection : String
  document : String
  updateCid : Option String
  receiptCid : Option String
  receiptCidPresent : Bool
  deriving ToJson

structure ReceiptOutput where
  fireKey : String
  requestId : String
  sessionId : String
  outcomeId : String
  validReceipt : Bool
  deriving ToJson

def version : Option String → SourceVersion
  | none => .created
  | some cid => .updated cid

@[conformance_family]
def keys : Family ReceiptInput ReceiptOutput where
  inputs := [
    (none, none, true), (none, some "version-1", true), (none, none, false),
    (some "version-1", some "version-1", true), (some "version-1", none, true),
    (some "version-1", none, false), (some "version-2", some "version-2", true),
    (some "version-2", some "version-1", true)
  ].map fun (updateCid, receiptCid, receiptCidPresent) =>
    { owner := "did:key:node", trigger := "trigger:編集", collection := "Work",
      document := "abc", updateCid, receiptCid, receiptCidPresent }
  model := fun i =>
    let id : VersionedIdentity :=
      ⟨⟨i.owner, i.trigger, i.collection, i.document⟩, version i.updateCid⟩
    let receipt := { id with version := version i.receiptCid }
    ⟨id.key, id.requestId, id.sessionId, id.outcomeId, i.receiptCidPresent && id.key == receipt.key⟩

end Conformance.VersionedReceipts
