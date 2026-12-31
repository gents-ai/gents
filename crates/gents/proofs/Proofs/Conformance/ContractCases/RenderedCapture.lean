import Proofs.Conformance.Family
import Proofs.Conformance.ContractCases.Types
import Proofs.Shared.RenderedCapture

/-!
# RenderedCapture contract cases

Witness rows for persist-before-send at the provider boundary (#840).

**Every expected value in this file is computed by running the Lean model.**
`captureOutcome`, `durableAfter`, `sendPermitted`, and
`providerRequestsObserved` are literally `RenderedCapture.Scenario.outcome`,
`.durableAfter`, `.sendPermitted`, and `.providerRequests`. Nothing here is
transcribed by hand, so a change to `RenderedCapture.capture` changes the rows
and breaks the Rust fence rather than quietly disagreeing with it.
-/

namespace Conformance.ContractCases

open RenderedCapture

structure RenderedCaptureCase where
  name : String
  nodeDid : Nat
  sessionId : Nat
  requestId : Nat
  turnIndex : Nat
  attempt : Nat
  /-- Opaque canonical-request identity. Equal values mean equal canonical JSON. -/
  request : Nat
  priorBinding : Option Nat
  captureOutcome : String
  captureDurable : Bool
  postStage : String
  sendPermitted : Bool
  providerRequestsObserved : Nat
  durableAfter : Option Nat
  finalStage : String
  deriving Repr

structure RenderedCaptureKeyCase where
  name : String
  leftNodeDid : Nat
  leftSessionId : Nat
  leftRequestId : Nat
  leftTurnIndex : Nat
  leftAttempt : Nat
  rightNodeDid : Nat
  rightSessionId : Nat
  rightRequestId : Nat
  rightTurnIndex : Nat
  rightAttempt : Nat
  sameFact : Bool
  deriving Repr

inductive RenderedCaptureStoredKind where
  | full
  | manifest
  deriving Lean.ToJson

structure RenderedCaptureBlockRef where
  artifact : ArtifactRef
  witness : FieldCommitWitness
  deriving Lean.ToJson

structure RenderedCaptureStoreEntry where
  artifact : ArtifactRef
  commit : FieldCommitWitness
  kind : RenderedCaptureStoredKind
  bytes : List Nat
  blocks : List RenderedCaptureBlockRef
  deriving Lean.ToJson

/-- A capture's manifest tree as its block documents: `root` is the entry the
capture record pins, and `store` every block document the reader can find. -/
structure RenderedCaptureStorageInput where
  name : String
  request : Nat
  root : RenderedCaptureBlockRef
  store : List RenderedCaptureStoreEntry
  deriving Lean.ToJson

structure RenderedCaptureStorageOutput where
  decodedRequest : Option Nat
  sendPermitted : Bool
  deriving Lean.ToJson

private def fullEntry (artifact commit : Nat) (bytes : List Nat) :
    RenderedCaptureStoreEntry :=
  { artifact, commit, kind := .full, bytes, blocks := [] }

private def manifestEntry (artifact commit : Nat) (blocks : List (Nat × Nat)) :
    RenderedCaptureStoreEntry :=
  { artifact, commit, kind := .manifest, bytes := []
  , blocks := blocks.map fun (artifact, witness) => { artifact, witness } }

private def storedVersion (entry : RenderedCaptureStoreEntry) : StoredVersion :=
  { commit := entry.commit
  , encoded :=
      match entry.kind with
      | .full => .full entry.bytes
      | .manifest => .manifest (entry.blocks.map fun block => (block.artifact, block.witness))
  }

private def storeOf (entries : List RenderedCaptureStoreEntry) : ArtifactStore :=
  fun artifact =>
    (entries.find? fun entry => entry.artifact == artifact).map storedVersion

/-- Resolution fuel no tree below binds: the reader's own bound is a constant
far above these trees (`TREE_RESOLUTION_FUEL`); fuel exhaustion stays the
theorems `no_fuel_fails_closed` and `manifest_no_fuel_fails_closed`. -/
private def storageFuel : Nat := 16

private def storageInput (name : String) (entries : List RenderedCaptureStoreEntry)
    (request : Nat) : RenderedCaptureStorageInput :=
  { name, request, root := { artifact := 1, witness := 10 }, store := entries }

@[conformance_family]
def renderedCaptureStorageResolution :
    Conformance.Family RenderedCaptureStorageInput RenderedCaptureStorageOutput where
  inputs :=
    [ storageInput "single_block_tree_is_lossless"
        [fullEntry 1 10 [101]] 101
    , storageInput "changed_root_block_blocks_send"
        [fullEntry 1 999 [102]] 102
    , storageInput "tree_of_full_blocks_is_lossless"
        [manifestEntry 1 10 [(2, 41), (3, 42)], fullEntry 2 41 [105], fullEntry 3 42 []] 105
    , storageInput "tree_missing_block_blocks_send"
        [manifestEntry 1 10 [(2, 41), (3, 42)], fullEntry 2 41 [106]] 106
    , storageInput "tree_block_witness_mismatch_blocks_send"
        [manifestEntry 1 10 [(2, 41), (3, 42)], fullEntry 2 41 [107], fullEntry 3 999 []] 107
    , storageInput "empty_manifest_node_blocks_send"
        [manifestEntry 1 10 []] 108
    , storageInput "nested_tree_is_lossless"
        [ manifestEntry 1 10 [(4, 44)], manifestEntry 4 44 [(2, 41), (3, 42)]
        , fullEntry 2 41 [110], fullEntry 3 42 [] ] 110
    , storageInput "nested_tree_changed_node_blocks_send"
        [ manifestEntry 1 10 [(4, 44)], manifestEntry 4 999 [(2, 41), (3, 42)]
        , fullEntry 2 41 [111], fullEntry 3 42 [] ] 111
    , storageInput "nested_tree_missing_leaf_blocks_send"
        [ manifestEntry 1 10 [(4, 44)], manifestEntry 4 44 [(2, 41), (3, 42)]
        , fullEntry 2 41 [112] ] 112
    ]
  model := fun i =>
    let decoded := resolveRequest (storeOf i.store) storageFuel i.root.artifact i.root.witness
    { decodedRequest := decoded.map CanonicalRequest.value
    , sendPermitted := decoded == some { value := i.request }
    }

theorem renderedCaptureStorageResolution_pinned :
    renderedCaptureStorageResolution.inputs.map
      (fun i => (i.name, (renderedCaptureStorageResolution.model i).decodedRequest,
        (renderedCaptureStorageResolution.model i).sendPermitted)) =
      [ ("single_block_tree_is_lossless", some 101, true)
      , ("changed_root_block_blocks_send", none, false)
      , ("tree_of_full_blocks_is_lossless", some 105, true)
      , ("tree_missing_block_blocks_send", none, false)
      , ("tree_block_witness_mismatch_blocks_send", none, false)
      , ("empty_manifest_node_blocks_send", none, false)
      , ("nested_tree_is_lossless", some 110, true)
      , ("nested_tree_changed_node_blocks_send", none, false)
      , ("nested_tree_missing_leaf_blocks_send", none, false)
      ] := by
  rfl

theorem renderedCaptureStorageResolution_no_fail_open :
    renderedCaptureStorageResolution.inputs.all
      (fun i =>
        !(renderedCaptureStorageResolution.model i).sendPermitted
          || (renderedCaptureStorageResolution.model i).decodedRequest == some i.request)
      = true := by
  rfl

private def contractNodeDid : Nat := 7
private def contractSessionId : Nat := 11
private def contractRequestId : Nat := 23

private def contractKey (turnIndex attempt : Nat) : CaptureKey :=
  { nodeDid := contractNodeDid
  , sessionId := contractSessionId
  , requestId := contractRequestId
  , turnIndex := turnIndex
  , attempt := attempt
  }

private def renderedCaptureCase
    (name : String) (turnIndex attempt request : Nat)
    (priorBinding : Option Nat) : RenderedCaptureCase :=
  let scenario : Scenario :=
    { key := contractKey turnIndex attempt
    , request := { value := request }
    , priorBinding := priorBinding.map (fun value => { value := value })
    }
  { name := name
  , nodeDid := contractNodeDid
  , sessionId := contractSessionId
  , requestId := contractRequestId
  , turnIndex := turnIndex
  , attempt := attempt
  , request := request
  , priorBinding := priorBinding
  , captureOutcome := (Scenario.outcome scenario).toContract
  , captureDurable := (Scenario.outcome scenario).durable
  , postStage := (Scenario.postStage scenario).toContract
  , sendPermitted := Scenario.sendPermitted scenario
  , providerRequestsObserved := Scenario.providerRequests scenario
  , durableAfter := (Scenario.durableAfter scenario).map CanonicalRequest.value
  , finalStage := (Scenario.finalStage scenario).toContract
  }

def renderedCaptureCases : List RenderedCaptureCase :=
  [ renderedCaptureCase "fresh_capture_then_send" 0 0 100 none
  , renderedCaptureCase "idempotent_recapture_then_send" 0 0 100 (some 100)
  , renderedCaptureCase "rebound_key_is_an_integrity_violation" 0 0 100 (some 101)
  , renderedCaptureCase "transport_retry_same_request_new_attempt" 0 1 100 none
  , renderedCaptureCase "repair_retry_different_request_new_attempt" 0 1 102 none
  ]

theorem renderedCaptureCases_pinned :
    renderedCaptureCases.map
        (fun row =>
          (row.name, row.captureOutcome, row.captureDurable, row.postStage,
            row.sendPermitted, row.providerRequestsObserved, row.durableAfter,
            row.finalStage)) =
      [ ("fresh_capture_then_send", "fresh", true, "durablyCaptured", true, 1,
          some 100, "sent")
      , ("idempotent_recapture_then_send", "idempotent", true, "durablyCaptured",
          true, 1, some 100, "sent")
      , ("rebound_key_is_an_integrity_violation", "rejected", false, "assembled",
          false, 0, some 101, "assembled")
      , ("transport_retry_same_request_new_attempt", "fresh", true,
          "durablyCaptured", true, 1, some 100, "sent")
      , ("repair_retry_different_request_new_attempt", "fresh", true,
          "durablyCaptured", true, 1, some 102, "sent")
      ] := by
  rfl

theorem renderedCaptureCases_no_fail_open :
    renderedCaptureCases.all
      (fun row =>
        (!row.sendPermitted || (row.durableAfter == some row.request &&
            row.captureDurable && row.providerRequestsObserved == 1)) &&
        (row.sendPermitted || row.providerRequestsObserved == 0)) = true := by
  rfl

private def renderedCaptureKeyCase
    (name : String) (left right : CaptureKey) : RenderedCaptureKeyCase :=
  { name := name
  , leftNodeDid := left.nodeDid
  , leftSessionId := left.sessionId
  , leftRequestId := left.requestId
  , leftTurnIndex := left.turnIndex
  , leftAttempt := left.attempt
  , rightNodeDid := right.nodeDid
  , rightSessionId := right.sessionId
  , rightRequestId := right.requestId
  , rightTurnIndex := right.turnIndex
  , rightAttempt := right.attempt
  , sameFact := decide (left = right)
  }

/-- One pair per key component, plus the identical pair. -/
def renderedCaptureKeyCases : List RenderedCaptureKeyCase :=
  [ renderedCaptureKeyCase "identical_tuple_is_one_fact"
      (contractKey 0 0) (contractKey 0 0)
  , renderedCaptureKeyCase "attempt_separates_facts"
      (contractKey 0 0) (contractKey 0 1)
  , renderedCaptureKeyCase "turn_index_separates_facts"
      (contractKey 0 0) (contractKey 1 0)
  , renderedCaptureKeyCase "node_did_separates_facts"
      (contractKey 0 0) { contractKey 0 0 with nodeDid := contractNodeDid + 1 }
  , renderedCaptureKeyCase "session_id_separates_facts"
      (contractKey 0 0) { contractKey 0 0 with sessionId := contractSessionId + 1 }
  , renderedCaptureKeyCase "request_doc_id_separates_facts"
      (contractKey 0 0) { contractKey 0 0 with requestId := contractRequestId + 1 }
  ]

theorem renderedCaptureKeyCases_pinned :
    renderedCaptureKeyCases.map (fun row => (row.name, row.sameFact)) =
      [ ("identical_tuple_is_one_fact", true)
      , ("attempt_separates_facts", false)
      , ("turn_index_separates_facts", false)
      , ("node_did_separates_facts", false)
      , ("session_id_separates_facts", false)
      , ("request_doc_id_separates_facts", false)
      ] := by
  rfl

/-! ## Capture scope labels and the consumer ordering (#1066)

The producer writes the loop discriminator as `"{kind}.{seq}"`. These cases fix
the label vocabulary a consumer's parser must accept, the reject vectors it
must error on (never default), and the identity ordering
`(kind rank, seq, turn, attempt)`.
-/

inductive CaptureScopeKind
  | inference
  | compaction
  | compactionFallback
  | title
  | oneshot
  | accessReview
  | recap
  deriving Repr, DecidableEq

def CaptureScopeKind.label : CaptureScopeKind → String
  | .inference => "inference"
  | .compaction => "compaction"
  | .compactionFallback => "compaction_fallback"
  | .title => "title"
  | .oneshot => "oneshot"
  | .accessReview => "access_review"
  | .recap => "recap"

/-- Declaration-order rank across kinds; not a temporal order. -/
def CaptureScopeKind.rank : CaptureScopeKind → Nat
  | .inference => 0
  | .compaction => 1
  | .compactionFallback => 2
  | .title => 3
  | .oneshot => 4
  | .accessReview => 5
  | .recap => 6

def allCaptureScopeKinds : List CaptureScopeKind :=
  [.inference, .compaction, .compactionFallback, .title, .oneshot, .accessReview, .recap]

/-- A string names a scope exactly when it is that scope's `kind.seq` label;
every other string, a non-canonical number included, is malformed and must be
refused rather than defaulted into another loop's ordering. -/
def scopeOfLabel? (label : String) : Option (CaptureScopeKind × Nat) :=
  allCaptureScopeKinds.findSome? fun kind =>
    (label.dropPrefix? (kind.label ++ ".")).bind fun rest =>
      rest.toString.toNat?.bind fun seq =>
        if kind.label ++ "." ++ toString seq == label then some (kind, seq) else none

structure CaptureScopeCase where
  label : String
  kind : String
  seq : Nat
  valid : Bool
  deriving Repr

private def validScopeCase (kind : CaptureScopeKind) (seq : Nat) : CaptureScopeCase :=
  { label := kind.label ++ "." ++ toString seq
  , kind := kind.label
  , seq := seq
  , valid := true
  }

private def invalidScopeCase (label : String) : CaptureScopeCase :=
  { label := label, kind := "", seq := 0, valid := false }

def captureScopeCases : List CaptureScopeCase :=
  (allCaptureScopeKinds.map (validScopeCase · 1))
    ++ [ validScopeCase .inference 2
       , validScopeCase .inference 10
       , validScopeCase .compaction 2
       ]
    ++ [ invalidScopeCase ""
       , invalidScopeCase "inference"
       , invalidScopeCase "inference."
       , invalidScopeCase ".1"
       , invalidScopeCase "mystery.1"
       , invalidScopeCase "inference.0x2"
       , invalidScopeCase "inference.1.2"
       , invalidScopeCase "inference. 2"
       ]

theorem captureScopeCases_valid_labels_distinct :
    ((captureScopeCases.filter (·.valid)).map (·.label)).Nodup := by
  decide

structure CaptureOrderCase where
  name : String
  leftLabel : String
  leftTurn : Nat
  leftAttempt : Nat
  rightLabel : String
  rightTurn : Nat
  rightAttempt : Nat
  leftBeforeRight : Bool
  deriving Repr

def orderTuple
    (kind : CaptureScopeKind) (seq turn attempt : Nat) : Nat × Nat × Nat × Nat :=
  (kind.rank, seq, turn, attempt)

def tupleLt : Nat × Nat × Nat × Nat → Nat × Nat × Nat × Nat → Bool
  | (a1, a2, a3, a4), (b1, b2, b3, b4) =>
    if a1 ≠ b1 then a1 < b1
    else if a2 ≠ b2 then a2 < b2
    else if a3 ≠ b3 then a3 < b3
    else a4 < b4

private def orderCase (name : String)
    (leftKind : CaptureScopeKind) (leftSeq leftTurn leftAttempt : Nat)
    (rightKind : CaptureScopeKind) (rightSeq rightTurn rightAttempt : Nat) :
    CaptureOrderCase :=
  { name := name
  , leftLabel := (validScopeCase leftKind leftSeq).label
  , leftTurn := leftTurn
  , leftAttempt := leftAttempt
  , rightLabel := (validScopeCase rightKind rightSeq).label
  , rightTurn := rightTurn
  , rightAttempt := rightAttempt
  , leftBeforeRight :=
      tupleLt (orderTuple leftKind leftSeq leftTurn leftAttempt)
        (orderTuple rightKind rightSeq rightTurn rightAttempt)
  }

def captureOrderCases : List CaptureOrderCase :=
  [ orderCase "numeric_seq_dominates_lexical" .inference 2 3 1 .inference 10 0 0
  , orderCase "attempt_breaks_turn_tie" .inference 1 0 0 .inference 1 0 1
  , orderCase "turn_dominates_attempt" .inference 1 0 5 .inference 1 1 0
  , orderCase "kind_rank_dominates_seq" .inference 9 9 9 .compaction 1 0 0
  , orderCase "fallback_ranks_after_compaction" .compaction 5 0 0 .compactionFallback 1 0 0
  , orderCase "oneshot_follows_title" .title 1 0 0 .oneshot 1 0 0
  , orderCase "access_review_preserves_existing_kind_order" .oneshot 9 9 9 .accessReview 1 0 0
  , orderCase "equal_keys_do_not_order" .inference 1 2 3 .inference 1 2 3
  ]

theorem captureOrderCases_pinned :
    captureOrderCases.map (fun row => (row.name, row.leftBeforeRight)) =
      [ ("numeric_seq_dominates_lexical", true)
      , ("attempt_breaks_turn_tie", true)
      , ("turn_dominates_attempt", true)
      , ("kind_rank_dominates_seq", true)
      , ("fallback_ranks_after_compaction", true)
      , ("oneshot_follows_title", true)
      , ("access_review_preserves_existing_kind_order", true)
      , ("equal_keys_do_not_order", false)
      ] := by
  rfl

deriving instance Lean.ToJson for RenderedCapture.StoredRecord

structure CaptureRecordInput where
  captureVersion : Nat
  record : RenderedCapture.StoredRecord
  kind : String
  deriving Lean.ToJson

/-- Whether `decode_capture_record` admits each stored record shape under each
capture version, for either payload: only the current version's tree container. -/
@[conformance_family]
def renderedCaptureVersion : Family CaptureRecordInput Bool where
  inputs := [1, 2, 3, 4, 5].flatMap fun captureVersion =>
    [RenderedCapture.StoredRecord.treeContainer, .nonTreeContainer, .bareJson].flatMap
      fun record =>
        ["request_body", "provenance_payload"].map fun kind => { captureVersion, record, kind }
  model := fun i => RenderedCapture.admitsRecord i.captureVersion i.record

deriving instance Lean.ToJson for RenderedCapture.ScopeKind, RenderedCapture.Route,
  RenderedCapture.Body, RenderedCapture.Source, RenderedCapture.RecordedFamily,
  RenderedCapture.FailureStage, RenderedCapture.RecordedCapture,
  RenderedCapture.SendObservation

structure TransportSend where
  kind : RenderedCapture.ScopeKind
  route : RenderedCapture.Route
  body : RenderedCapture.Body
  deriving Lean.ToJson

/-- One request scope whose main client may record a provider family and whose
separately built compaction client may record its own; each send is armed for
its kind and posted in order. -/
structure TransportInput where
  mainFamily : Bool
  compactionFamily : Bool
  sends : List TransportSend
  deriving Lean.ToJson

private def jsonSend (kind : RenderedCapture.ScopeKind) : TransportSend :=
  { kind, route := .responses, body := .json }

/-- What the capturing transport records and issues for each armed send. -/
@[conformance_family]
def renderedCaptureTransport :
    Family TransportInput (List RenderedCapture.SendObservation) where
  inputs :=
    ([true, false].flatMap fun mainFamily => [true, false].flatMap fun compactionFamily =>
      ([RenderedCapture.ScopeKind.inference, .compaction, .compactionFallback, .title, .oneshot,
          .accessReview, .recap].map
          fun kind => { mainFamily, compactionFamily, sends := [jsonSend kind] })
        ++ [{ mainFamily, compactionFamily
            , sends := [jsonSend .compaction, jsonSend .compactionFallback] }])
    ++ ([.responses, .chatCompletions].flatMap fun route =>
      [RenderedCapture.ScopeKind.inference, .compaction].map fun kind =>
        { mainFamily := true, compactionFamily := true
        , sends := [{ kind, route, body := .unparseable }] })
    ++ [ { mainFamily := true, compactionFamily := false
         , sends := [{ kind := .inference, route := .chatCompletions, body := .json }] }
       , { mainFamily := true, compactionFamily := true
         , sends := [ { kind := .inference, route := .chatCompletions, body := .unparseable }
                    , jsonSend .inference ] } ]
  model := fun i => i.sends.map fun send =>
    RenderedCapture.transportSend send.kind send.route send.body i.mainFamily i.compactionFamily

deriving instance Lean.ToJson for RenderedCapture.SinkPrior, RenderedCapture.SinkRefusal,
  RenderedCapture.SinkDelivery, RenderedCapture.DecodeFailure

/-- A delivery to the durable sink; `blockDeleted` means an earlier capture of
the same body lost one of its blocks before this delivery reuses it. -/
structure SinkInput where
  prior : RenderedCapture.SinkPrior
  blockDeleted : Bool
  deriving Lean.ToJson

/-- What `DefraRenderedRequestSink::capture` does with each delivery. A deleted
block is only exercised on an unbound key: that is the write that references it. -/
@[conformance_family]
def renderedCaptureSinkDelivery : Family SinkInput RenderedCapture.SinkDelivery where
  inputs :=
    [RenderedCapture.SinkPrior.unbound, .sameRequest, .otherRoute, .otherBody].map (fun prior => { prior, blockDeleted := false })
      ++ [{ prior := .unbound, blockDeleted := true }]
  model := fun i => RenderedCapture.sinkDeliver RenderedCapture.sinkKey i.prior i.blockDeleted

/-- How the store answers the reads a stored capture needs. `short`: a block
read returns fewer bytes under its pinned commit. -/
inductive ReadFault where
  | intact
  | storeUnavailable
  | absent
  | rewritten
  | short
  deriving Lean.ToJson

structure StoredDecodeInput where
  fault : ReadFault
  deriving Lean.ToJson

structure StoredDecodeOutput where
  decodedRequest : Option Nat
  failure : Option RenderedCapture.DecodeFailure
  deriving Lean.ToJson

private def storedDecodeStore (fault : ReadFault) : List RenderedCaptureStoreEntry :=
  let first := match fault with
    | .absent => []
    | .rewritten => [fullEntry 2 999 [7]]
    | .short => [fullEntry 2 41 []]
    | _ => [fullEntry 2 41 [7]]
  manifestEntry 1 10 [(2, 41), (3, 42)] :: first ++ [fullEntry 3 42 []]

/-- What reading a stored capture back through the capture store yields. -/
@[conformance_family]
def renderedCaptureStoredDecode : Family StoredDecodeInput StoredDecodeOutput where
  inputs :=
    [ReadFault.intact, .storeUnavailable, .absent, .rewritten, .short].map fun fault => { fault }
  model := fun i =>
    let readable := match i.fault with
      | .storeUnavailable => false
      | _ => true
    match RenderedCapture.decodeStored readable (storeOf (storedDecodeStore i.fault)) 9 1 10 with
    | .ok request => { decodedRequest := some request.value, failure := none }
    | .error failure => { decodedRequest := none, failure := some failure }

end Conformance.ContractCases
