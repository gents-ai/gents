import Proofs.Runtime.CanonicalOutput.Execution.State
import Proofs.Session.CanonicalOutput.SourceData
import Proofs.Session.CanonicalOutput.ToolDelivery
import Proofs.Tools.ToolPolicy.PluginCalls
import Proofs.Session.RequestExecutionLease.Transition

namespace CanonicalOutput.Execution

open RequestExecutionLease

inductive RenewalEligibility where
  | due
  | notDue (dueAt : Time)
  | rereadDeadline (actual : Time)
  | lost
  deriving DecidableEq, Repr

def renewalEligibility (world : World) (generation : Generation)
    (expectedDeadline : Time) : RenewalEligibility :=
  match world.lease.lease with
  | .active owner duration deadline =>
      if owner != generation || world.lease.now ≥ deadline then .lost
      else if ¬ RequestExecutionLease.renewableLifecycle world.lease.request then .lost
      else if deadline != expectedDeadline then .rereadDeadline deadline
      else if RequestExecutionLease.renewalDue duration deadline > world.lease.now then
        .notDue (RequestExecutionLease.renewalDue duration deadline)
      else if deadline < world.lease.now + duration then .due
      else .notDue deadline
  | _ => .lost

def requestRecords (world : World) : List Segment :=
  world.segments.filter (fun record => record.coordinate.request == world.requestId)

def requestCoordinates (world : World) : List Coordinate :=
  (requestRecords world).map (fun record => record.coordinate) |>.dedup

def requestWriterGeneration? : Writer → Option Generation
  | .request generation => some generation
  | .tool _ => none

def writtenBy (generation : Generation) (record : Segment) : Bool :=
  requestWriterGeneration? record.writer == some generation

def sourceIdentitiesValid (records : List Segment) (coordinate : Coordinate) : Bool :=
  (sourceRecords records coordinate).all (exactIdentityAt records)

def reconstructOpenPrefix (records : List Segment) (coordinate : Coordinate)
    (writer : Writer) : Except IntegrityError Streams := do
  let data := sourceData records coordinate
  if sourceIdentitiesValid records coordinate = false then
    .error .identityConflict
  else if data.all (fun record => record.writer == writer) = false then
    .error (.invalidWriter coordinate)
  else if timestampsNondecreasing data = false then
    .error (.malformedSource coordinate)
  else
    let flushes ← (List.range data.length).mapM fun ordinal =>
      match flushAt data writer ordinal with
      | .ok flush => .ok flush
      | .error _ => .error (.malformedSource coordinate)
    match consumeFlushes flushes [] with
    | .ok streams => .ok streams
    | .error _ => .error (.malformedSource coordinate)

def validateOpenPrefix (records : List Segment) (coordinate : Coordinate)
    (writer : Writer) : Except IntegrityError Unit := do
  let _ ← reconstructOpenPrefix records coordinate writer
  pure ()

def closedComplete (record : Segment) : Bool :=
  match record.close with
  | some (.closed .complete _ _) => true
  | _ => false

def closedPartial (record : Segment) : Bool :=
  match record.close with
  | some (.closed .«partial» _ _) => true
  | _ => false

def validateClosingRecord (segments : List Segment) (closing : Segment) : Bool :=
  match uniqueRecord LookupError.unavailable .conflictingClosures
      (closures segments closing.coordinate) with
  | .ok only => only == closing &&
      (match validateOpenPrefix segments closing.coordinate closing.writer with
      | .ok _ => true
      | .error _ => false) &&
      match reconstructExtent segments closing with
      | .ok _ => true
      | .error _ => false
  | .error _ => false

def headerCoordinateConflict (world : World) (message : MessageEnvelope) : Bool :=
  world.messages.any fun other => other != message &&
    (other.header.id == message.header.id ||
      (other.header.session == message.header.session && other.key == message.key) ||
      (other.header.session == message.header.session && other.sequence == message.sequence))

def segmentIdentityCollision (world : World) (record : Segment) : Bool :=
  world.segments.any (fun old => old.id == record.id && old != record)

def messageIdentityCollision (world : World) (message : MessageEnvelope) : Bool :=
  headerCoordinateConflict world message

def sourceOpen (world : World) (coordinate : Coordinate) : Bool :=
  (closures world.segments coordinate).isEmpty

def refsValid (segments : List Segment) : List PayloadRef → Bool
  | [] => true
  | ref :: rest =>
      (match reconstructPayload segments noDeniedDocuments ref with
       | .ok _ => true
       | .error _ => false) && refsValid segments rest

def completeHeaderValid (world : World) (generation : Generation)
    (segments : List Segment) (header : Header) : Bool :=
  header.request == some world.requestId && header.session == world.sessionId &&
    header.role == .assistant && header.outcome == .complete &&
    header.publication == .requestExecution generation && refsValid segments header.refs

def messageTurn (message : MessageEnvelope) : Transcript.AssistantTurn :=
  { sessionId := message.header.session
  , sequence := message.sequence
  , callIds := (toolIntents message).map (fun intent => intent.call)
  , outcome := message.header.outcome }

def acceptedMessageValid (world : World) (generation : Generation)
    (segments : List Segment) (message : MessageEnvelope) : Bool :=
  completeHeaderValid world generation segments message.header &&
    match reconstructMessage segments noDeniedDocuments message with
    | .ok _ => true
    | .error _ => false

def acceptedSourceBound (world : World) (generation : Generation)
    (closing : Segment) (message : MessageEnvelope) : Bool :=
  closing.coordinate.request == world.requestId &&
    (match closing.coordinate.source with | .provider _ _ _ => true | _ => false) &&
    closing.writer == .request generation &&
    message.header.refs.all (fun ref => ref.closeId == closing.id)

def authoredMessageValid (world : World) (generation : Generation)
    (segments : List Segment) (closing : Segment) (message : MessageEnvelope) : Bool :=
  message.header.request == some world.requestId &&
    message.header.session == world.sessionId && message.header.outcome == .complete &&
    message.header.role != .assistant &&
    message.header.publication == .requestExecution generation &&
    (match closing.coordinate.source with | .authored _ => true | _ => false) &&
    closing.writer == .request generation &&
    message.header.refs.all (fun ref => ref.closeId == closing.id) &&
    match reconstructMessage segments noDeniedDocuments message with
    | .ok _ => true
    | .error _ => false

def headerOnlyMessageValid (world : World) (generation : Generation)
    (message : MessageEnvelope) : Bool :=
  message.header.request == some world.requestId &&
    message.header.session == world.sessionId && message.header.outcome == .complete &&
    message.header.publication == .requestExecution generation &&
    message.header.refs.isEmpty && message.blocks.isEmpty &&
    match reconstructMessage world.segments noDeniedDocuments message with
    | .ok _ => true
    | .error _ => false

def targetIntent (message : MessageEnvelope) (call : DocId) : Option ToolIntent :=
  match (toolIntents message).filter (fun intent => intent.call == call) with
  | [intent] => some intent
  | _ => none

def ownedToolByDocument? (world : World) (document : DocId) : Option OwnedTool :=
  match world.toolContexts.filter (fun tool => tool.document == document) with
  | [tool] => some tool
  | _ => none

def replaceOwnedTool (tools : List OwnedTool) (document : DocId)
    (replacement : OwnedTool) : List OwnedTool :=
  tools.map fun tool => if tool.document == document then replacement else tool

def physicalRunning (world : World) (document : DocId) : Bool :=
  match ownedToolByDocument? world document with
  | some tool => tool.context.state == .running
  | none => false

def executionAdmitted (world : World) (document : DocId) : Bool :=
  match ownedToolByDocument? world document with
  | some tool => tool.context.state == .pending && tool.stuckSince.isNone
  | none => false

def transcriptToolByDocument? (world : World) (document : DocId) :
    Option Transcript.ToolCallRow :=
  match world.transcript.toolCalls.filter (fun row => row.callId == document) with
  | [row] => some row
  | _ => none

def toolHandedOff (tool : OwnedTool) : Bool :=
  tool.stuckSince.isSome || tool.context.awaitMode == .background

def directAcceptedHeaderMetadataBindsTool (world : World) (tool : OwnedTool) : Bool :=
  match (world.messages.filter fun message =>
      message.header.request == some tool.requestDoc &&
        message.header.session == tool.session && message.sequence == tool.acceptedSequence &&
        message.header.role == .assistant && message.header.outcome == .complete &&
        (match message.header.publication with | .requestExecution _ => true | _ => false)).dedup with
  | [message] =>
      (toolIntents message).any (fun intent => intent.call == tool.document) &&
        world.transcript.messages.any (fun row =>
          row.messageId == message.header.id && row.sessionId == tool.session &&
            row.sequence == tool.acceptedSequence && row.role == .assistant &&
            decide (row.kind.referencesToolCall tool.document))
  | _ => false

def invocationParent? (tool : OwnedTool) : Option DocId :=
  match tool.provenance with
  | .acceptedIntent => none
  | .spawnedBackground parent | .pluginEffect parent _ => some parent

def invocationName? (world : World) (tool : OwnedTool) : Option String :=
  match tool.provenance with
  | .acceptedIntent => ((world.messages.flatMap toolIntents).find?
      (fun intent => intent.call == tool.document)).map (·.name)
  | .pluginEffect _ _ => do
      let arguments ← tool.effectArguments
      let record ← world.segments.find? (fun segment => segment.id == arguments)
      match reconstructExtent world.segments record with
      | .ok [(declaration, _)] => declaration.tool.map (·.name)
      | _ => none
  | .spawnedBackground _ => none

def invocationLinkValid (world : World) (tool parent : OwnedTool) : Bool :=
  tool.document != parent.document && parent.requestDoc == tool.requestDoc &&
    parent.session == tool.session && parent.acceptedSequence == tool.acceptedSequence &&
    match tool.provenance with
    | .acceptedIntent => false
    | .spawnedBackground _ => tool.context.awaitMode == .background &&
        invocationName? world parent == some "process"
    | .pluginEffect _ ordinal => ordinal > 0 && ordinal ≤ ToolPolicy.PluginCalls.maxEffects

/-- A derived invocation inherits its exact accepted root through recorded tool
edges. Fuel bounds malformed cyclic documents without introducing another identity. -/
def invocationAncestryWith : Nat → (DocId → Option OwnedTool) →
    (OwnedTool → OwnedTool → Bool) → (OwnedTool → Bool) → OwnedTool → Bool
  | 0, _, _, _, _ => false
  | fuel + 1, lookup, link, accepted, tool => match invocationParent? tool with
    | none => accepted tool
    | some parentDoc => match lookup parentDoc with
      | none => false
      | some parent => link tool parent &&
          invocationAncestryWith fuel lookup link accepted parent

def invocationAncestryValid (fuel : Nat) (world : World) (tool : OwnedTool) : Bool :=
  invocationAncestryWith fuel (ownedToolByDocument? world) (invocationLinkValid world)
    (directAcceptedHeaderMetadataBindsTool world) tool

def invocationRoot? : Nat → World → OwnedTool → Option DocId
  | 0, _, _ => none
  | fuel + 1, world, tool => match invocationParent? tool with
    | none => some tool.document
    | some parentDoc => do
        let parent ← ownedToolByDocument? world parentDoc
        invocationRoot? fuel world parent

def spawnParentIntentValid (world : World) (tool : OwnedTool) (parentDoc : DocId) : Bool :=
  match ownedToolByDocument? world parentDoc with
  | some parent => invocationLinkValid world tool parent &&
      invocationAncestryValid (world.toolContexts.length + 1) world parent
  | none => false

def pluginParentIntentValid (world : World) (tool : OwnedTool) (parentDoc : DocId) : Bool :=
  match ownedToolByDocument? world parentDoc with
  | some parent => invocationLinkValid world tool parent &&
      invocationAncestryValid (world.toolContexts.length + 1) world parent
  | none => false

def acceptedHeaderBindsTool (world : World) (tool : OwnedTool) : Bool :=
  invocationAncestryValid (world.toolContexts.length + 1) world tool

def acceptedHeaderBindsToolGeneration (world : World) (tool : OwnedTool)
    (generation : Generation) : Bool :=
  acceptedHeaderBindsTool world tool &&
    match invocationRoot? (world.toolContexts.length + 1) world tool with
    | none => false
    | some root => tool.requestDoc == world.requestId && world.messages.any fun message =>
        message.header.request == some tool.requestDoc &&
          message.header.session == tool.session && message.sequence == tool.acceptedSequence &&
          message.header.role == .assistant && message.header.outcome == .complete &&
          message.header.publication == .requestExecution generation &&
          (toolIntents message).any (fun intent => intent.call == root)

def metadataOwnedByGeneration (world : World) (generation : Generation)
    (tool : OwnedTool) : Bool := acceptedHeaderBindsToolGeneration world tool generation

def messageContainsToolResult (message : MessageEnvelope) (document : DocId) : Bool :=
  message.blocks.any fun block => match block with
  | .toolResult call _ _ _ => call == document
  | _ => false

def acceptedProviderId? (world : World) (tool : OwnedTool) : Option String :=
  match (world.messages.filter (fun message =>
      message.header.request == some tool.requestDoc &&
        message.header.session == tool.session &&
        message.sequence == tool.acceptedSequence &&
        message.header.role == .assistant && message.header.outcome == .complete &&
        (match message.header.publication with | .requestExecution _ => true | _ => false))).dedup with
  | [message] => (targetIntent message tool.document).map (fun intent => intent.providerId)
  | _ => none

def canonicalToolResultBound (world : World) (tool : OwnedTool)
    (key : Transcript.ToolResultKey) : Bool :=
  key.sessionId == tool.session && key.logicalResultId == tool.document &&
    (world.transcript.messages.filter (fun row =>
      row.kind == .toolResult tool.document key)).length == 1 &&
    match world.transcript.messages.filter (fun row =>
        row.kind == .toolResult tool.document key) with
    | [row] => match (world.messages.filter (fun message =>
        message.header.id == row.messageId && key.payloadHash == message.header.id &&
          message.header.session == row.sessionId &&
          message.header.request == some tool.requestDoc &&
          message.header.session == tool.session &&
          message.header.publication == .toolDelivery tool.document &&
          message.sequence == row.sequence && message.header.role == .user)).dedup with
      | [message] =>
          (match message.blocks with
          | [.toolResult call providerId _ _] =>
              call == tool.document && acceptedProviderId? world tool == some providerId
          | _ => false) &&
          match reconstructMessage world.segments noDeniedDocuments message with
          | .ok _ => true | .error _ => false
      | _ => false
    | _ => false

def runningReceiptSourceBound (world : World) (tool : OwnedTool) : Bool :=
  world.messages.any fun message =>
    message.header.publication == .toolDelivery tool.document &&
      message.header.request == some tool.requestDoc &&
      message.header.session == tool.session &&
      messageContainsToolResult message tool.document &&
      (envelopeRefs message).all (fun reference =>
        match resolveClose world.segments noDeniedDocuments reference with
        | .error _ => false
        | .ok closing =>
            closing.coordinate.request == tool.requestDoc &&
            (match closing.coordinate.source with | .authored _ => true | _ => false) &&
            closing.writer == .tool tool.document)

def toolLifecycleProjectionCoherent (world : World) : Bool :=
  (world.toolContexts.map (fun tool => tool.document)).Nodup &&
    world.toolContexts.all (fun tool =>
      tool.session == world.sessionId && acceptedHeaderBindsTool world tool &&
        match tool.provenance with
        | .acceptedIntent =>
            match transcriptToolByDocument? world tool.document with
            | none => false
            | some row =>
                row.sessionId == tool.session &&
                  row.messageSequence == tool.acceptedSequence &&
                  row.state == tool.context.state &&
                  (decide (tool.document ∈ world.transcript.inFlight) ==
                    (tool.context.state == .running && !toolHandedOff tool))
        | .spawnedBackground _ | .pluginEffect _ _ =>
            (transcriptToolByDocument? world tool.document).isNone &&
              decide (tool.document ∉ world.transcript.inFlight)) &&
    world.transcript.toolCalls.all (fun row =>
      match ownedToolByDocument? world row.callId with
      | some tool => tool.provenance == .acceptedIntent && tool.session == row.sessionId &&
          tool.acceptedSequence == row.messageSequence
      | none => false)

def toolProjectionCoherent (world : World) : Bool :=
  toolLifecycleProjectionCoherent world && world.toolContexts.all (fun tool =>
    match tool.provenance, transcriptToolByDocument? world tool.document with
    | .acceptedIntent, some row =>
        match row.resultKey with
        | none => true
        | some key => canonicalToolResultBound world tool key &&
            (isTerminal row.state ||
              (row.state == .running && runningReceiptSourceBound world tool))
    | .spawnedBackground _, none | .pluginEffect _ _, none => true
    | _, _ => false)

def canonicalToolDelivered (world : World) (tool : OwnedTool) : Bool :=
  match transcriptToolByDocument? world tool.document with
  | none => false
  | some call => match call.resultKey with
    | none => false
    | some key => canonicalToolResultBound world tool key

def pluginReceiptPresent (world : World) (tool : OwnedTool) : Bool :=
  world.segments.any fun record =>
    record.coordinate.request == tool.requestDoc && record.writer == .tool tool.document &&
      (match record.coordinate.source with | .authored _ => true | _ => false) &&
      closedComplete record && validateClosingRecord world.segments record

def admissionsValid (world : World) (message : MessageEnvelope)
    (admissions : List ToolAdmission) : Bool :=
  admissions.map (fun admission => admission.document) ==
      (toolIntents message).map (fun intent => intent.call) &&
    (admissions.map (fun admission => admission.document)).Nodup &&
    admissions.all (fun admission =>
      admission.context.state == .pending &&
        !(world.toolContexts.any (fun tool => tool.document == admission.document)))

def installAcceptedTools (world : World) (message : MessageEnvelope)
    (admissions : List ToolAdmission) : List OwnedTool :=
  world.toolContexts ++ admissions.map (fun admission =>
    { document := admission.document
    , requestDoc := world.requestId
    , session := message.header.session
    , acceptedSequence := message.sequence
    , provenance := .acceptedIntent
    , context := admission.context })

def spawnedAdmissionValid (world : World) (generation : Generation)
    (admission : SpawnedToolAdmission) : Bool :=
  !(world.toolContexts.any (fun tool => tool.document == admission.document)) &&
    !(world.toolContexts.any (fun tool =>
      tool.provenance == .spawnedBackground admission.parentToolDoc)) &&
    admission.document != admission.parentToolDoc &&
    admission.context.state == .pending &&
    admission.context.awaitMode == .background &&
    match ownedToolByDocument? world admission.parentToolDoc with
    | some parent => parent.context.state == .running &&
        acceptedHeaderBindsToolGeneration world parent generation &&
        invocationName? world parent == some "process"
    | none => false

def installSpawnedTool (world : World) (admission : SpawnedToolAdmission) :
    Option OwnedTool := do
  let parent ← ownedToolByDocument? world admission.parentToolDoc
  some
    { document := admission.document
    , requestDoc := parent.requestDoc
    , session := parent.session
    , acceptedSequence := parent.acceptedSequence
    , provenance := .spawnedBackground admission.parentToolDoc
    , context := admission.context }

def spawnedToolPresent (world : World) (admission : SpawnedToolAdmission) : Bool :=
  match ownedToolByDocument? world admission.document with
  | some tool => tool.provenance == .spawnedBackground admission.parentToolDoc &&
      ToolGenesis.fromContext tool.context == ToolGenesis.fromContext admission.context &&
      (transcriptToolByDocument? world admission.document).isNone
  | none => false

def spawnedAdmissionReplayValid (world : World)
    (admission : SpawnedToolAdmission) : Bool :=
  match world.toolContexts.filter (fun tool =>
      tool.provenance == .spawnedBackground admission.parentToolDoc) with
  | [tool] => tool.document == admission.document &&
      ToolGenesis.fromContext tool.context == ToolGenesis.fromContext admission.context &&
      acceptedHeaderBindsTool world tool
  | _ => false

def toolOutputReferenceOwned (world : World) (tool : OwnedTool)
    (reference : PayloadRef) : Bool :=
  match resolveClose world.segments noDeniedDocuments reference with
  | .error _ => false
  | .ok closing =>
      closing.coordinate == CanonicalOutput.ToolDelivery.coordinate tool.requestDoc tool.document &&
      closing.writer == .tool tool.document &&
      CanonicalOutput.ToolDelivery.closedRecordValid world.segments tool.requestDoc tool.document closing

def pluginTerminalPayloadValid (world : World) (tool : OwnedTool) : Bool :=
  tool.terminalOutput.any fun payload =>
    toolOutputReferenceOwned world tool payload.reference &&
      match resolveMessagePayload world.segments [] [.toolOutput] false payload with
      | .ok _ => true | .error _ => false

def pluginEffectInputValid (world : World) (generation : Generation)
    (admission : PluginEffectAdmission) : Bool :=
  let record := admission.arguments
  record.coordinate == ⟨world.requestId, .toolEffectArguments admission.document⟩ &&
    record.writer == .request generation && closedComplete record &&
    record.createdAt ≤ world.lease.now &&
    validateClosingRecord (world.segments ++ [record]) record &&
    match reconstructExtent (world.segments ++ [record]) record with
    | .ok [(declaration, bytes)] => declaration.kind == .arguments &&
        bytes.length ≤ ToolPolicy.PluginCalls.maxPayloadBytes && !admission.name.isEmpty &&
        declaration.tool.any (fun identity => identity.name == admission.name)
    | _ => false

def pluginEffectPresent (world : World) (admission : PluginEffectAdmission) : Bool :=
  match ownedToolByDocument? world admission.document with
  | some tool => tool.provenance == .pluginEffect admission.parentToolDoc admission.ordinal &&
      tool.effectArguments == some admission.arguments.id &&
      tool.context.deadline == admission.context.deadline &&
      ToolGenesis.fromContext tool.context == ToolGenesis.fromContext admission.context &&
      admission.arguments ∈ world.segments &&
      (transcriptToolByDocument? world admission.document).isNone
  | none => false

def backgroundInvocationLive : Nat → World → OwnedTool → Bool
  | 0, _, _ => false
  | fuel + 1, world, tool =>
    (tool.context.state == .running && tool.context.awaitMode == .background) ||
      match invocationParent? tool with
      | none => false
      | some parent => (ownedToolByDocument? world parent).any
          (backgroundInvocationLive fuel world)

/-- A derived invocation under a running background ancestor belongs to that
ancestor, which outlives its request's terminal accounting and settles its own
children when it stops. The tool's own mode is deliberately not consulted: a
running background tool with no such ancestor is still accounted by its request. -/
def backgroundAncestorLive (world : World) (tool : OwnedTool) : Bool :=
  ((invocationParent? tool).bind (ownedToolByDocument? world)).any
    (backgroundInvocationLive (world.toolContexts.length + 1) world)

/-- Dispatching, controlling or composing under a live background invocation
needs no request lease: the background owner already holds an admitted
lifetime that survives the request. Admitting a new background process is not
such a decision (`admitSpawnedBackgroundCore`). -/
def invocationLease? (world : World) (generation : Generation) (tool : OwnedTool) :
    Option (RequestExecutionLease.World Generation) :=
  if backgroundInvocationLive (world.toolContexts.length + 1) world tool then some world.lease
  else RequestExecutionLease.step? world.lease
      (.authorizeProducerDecision .mutationWriteGate generation .dispatch)

/-- Depth of `.pluginEffect` hops from the nearest non-effect ancestor, or
`none` if the ancestry is broken, cyclic, or passes through a background
invocation spawned by a plugin child (which loses composition authority,
`ToolPolicy.PluginCalls.dispatcherFor`). -/
def pluginEffectDepth : Nat → World → OwnedTool → Option Nat
  | 0, _, _ => none
  | fuel + 1, world, tool =>
      match tool.provenance with
      | .acceptedIntent => some 0
      | .spawnedBackground parentDoc => do
          let parent ← ownedToolByDocument? world parentDoc
          let depth ← pluginEffectDepth fuel world parent
          if depth == 0 then some 0 else none
      | .pluginEffect parentDoc _ => do
          let parent ← ownedToolByDocument? world parentDoc
          let depth ← pluginEffectDepth fuel world parent
          some (depth + 1)

def pluginEffectParentAdmissible (world : World) (parent : OwnedTool) : Bool :=
  match pluginEffectDepth (world.toolContexts.length + 1) world parent with
  | some depth => depth < ToolPolicy.PluginCalls.maxCompositionDepth
  | none => false

/-- Whether a persisted parent tool-call state and dispatch timestamp provide
historical evidence that the parent entered `running` and could therefore have
admitted a plugin effect child. A `pending` call, a `cancelled`-before-dispatch
call lacking `startedAt`, or an unrecognized persisted state never dispatched. -/
def pluginEffectParentDispatched (state : Option ToolExecution.ToolCallState)
    (hasStartedAt : Bool) : Bool :=
  match state with
  | some .running | some .completed | some .failed | some .timedOut | some .cancelled =>
      hasStartedAt
  | some .pending | none => false

/-- Whether a parent with composition depth `parentDepth` (`none` when broken
or spawned by a plugin child), persisted lifecycle `state`, and dispatch
timestamp `hasStartedAt` may historically own a plugin effect child on result
reads. -/
def pluginEffectReadParentEligible (parentDepth : Option Nat)
    (state : Option ToolExecution.ToolCallState) (hasStartedAt : Bool) : Bool :=
  match parentDepth with
  | some depth =>
      depth < ToolPolicy.PluginCalls.maxCompositionDepth &&
        pluginEffectParentDispatched state hasStartedAt
  | none => false

def pluginEffectReadParentAdmissible (world : World) (parent : OwnedTool) : Bool :=
  pluginEffectReadParentEligible
    (pluginEffectDepth (world.toolContexts.length + 1) world parent)
    (some parent.context.state)
    parent.context.startedAt.isSome

theorem pluginEffectReadParentEligible_rejects_pending (parentDepth : Option Nat)
    (hasStartedAt : Bool) :
    pluginEffectReadParentEligible parentDepth (some .pending) hasStartedAt = false := by
  cases parentDepth <;> simp [pluginEffectReadParentEligible, pluginEffectParentDispatched]

theorem pluginEffectReadParentEligible_rejects_unknown_state (parentDepth : Option Nat)
    (hasStartedAt : Bool) :
    pluginEffectReadParentEligible parentDepth none hasStartedAt = false := by
  cases parentDepth <;> simp [pluginEffectReadParentEligible, pluginEffectParentDispatched]

theorem pluginEffectReadParentEligible_rejects_unstarted (parentDepth : Option Nat)
    (state : Option ToolExecution.ToolCallState) :
    pluginEffectReadParentEligible parentDepth state false = false := by
  cases parentDepth with
  | none => rfl
  | some depth =>
      cases state with
      | none => simp [pluginEffectReadParentEligible, pluginEffectParentDispatched]
      | some s => cases s <;> simp [pluginEffectReadParentEligible, pluginEffectParentDispatched]

theorem pluginEffectReadParentEligible_rejects_at_or_above_cap (depth : Nat)
    (h : ToolPolicy.PluginCalls.maxCompositionDepth ≤ depth)
    (state : Option ToolExecution.ToolCallState) (hasStartedAt : Bool) :
    pluginEffectReadParentEligible (some depth) state hasStartedAt = false := by
  have hlt : ¬ (depth < ToolPolicy.PluginCalls.maxCompositionDepth) := Nat.not_lt.mpr h
  simp [pluginEffectReadParentEligible, hlt]

theorem pluginEffectReadParentEligible_rejects_spawned_by_plugin_child
    (state : Option ToolExecution.ToolCallState) (hasStartedAt : Bool) :
    pluginEffectReadParentEligible none state hasStartedAt = false := rfl

theorem pluginEffectReadParentAdmissible_of_admitted_parent (world : World) (parent : OwnedTool)
    (hadm : pluginEffectParentAdmissible world parent = true)
    (hstate : parent.context.state ≠ .pending)
    (hstarted : parent.context.startedAt.isSome = true) :
    pluginEffectReadParentAdmissible world parent = true := by
  unfold pluginEffectReadParentAdmissible pluginEffectReadParentEligible
  unfold pluginEffectParentAdmissible at hadm
  cases hdepth : pluginEffectDepth (world.toolContexts.length + 1) world parent with
  | none => simp [hdepth] at hadm
  | some depth =>
      simp [hdepth] at hadm
      cases hs : parent.context.state with
      | pending => exact absurd hs hstate
      | running | completed | failed | timedOut | cancelled =>
          simp [hadm, pluginEffectParentDispatched, hstarted]

def pluginEffectInvocationValid (world : World) (generation : Generation)
    (admission : PluginEffectAdmission) : Bool :=
  match ownedToolByDocument? world admission.parentToolDoc with
  | some parent => pluginEffectParentAdmissible world parent &&
      parent.context.state == .running &&
      acceptedHeaderBindsToolGeneration world parent generation &&
      (invocationLease? world generation parent).isSome
  | none => false

def pluginEffectAdmissionValid (world : World) (generation : Generation)
    (admission : PluginEffectAdmission) : Bool :=
  admission.ordinal > 0 && admission.ordinal ≤ ToolPolicy.PluginCalls.maxEffects &&
    admission.document != admission.parentToolDoc &&
    admission.context.state == .pending &&
    !(world.toolContexts.any (fun tool => tool.document == admission.document ||
      tool.provenance == .pluginEffect admission.parentToolDoc admission.ordinal)) &&
    pluginEffectInputValid world generation admission &&
    pluginEffectInvocationValid world generation admission &&
    match ownedToolByDocument? world admission.parentToolDoc with
    | some parent => admission.context.deadline ≤ parent.context.deadline
    | none => false

def indexedDeclarations : Streams → Nat → List (Nat × Declaration)
  | [], _ => []
  | stream :: rest, index => (index, stream.1) :: indexedDeclarations rest (index + 1)

def recoveryRefs (closingId : DocId) (streams : Streams) :
    Except ExtentError (List PayloadRef) := do
  let payloads ← recoveryPayloads streams
  .ok (payloads.map fun entry => ⟨closingId, entry.1⟩)

def recoveryMessageValid (world : World) (generation : Generation)
    (segments : List Segment) (closing : Segment) (streams : Streams)
    (message : Option MessageEnvelope) : Bool :=
  if closing.coordinate.source.isAuxiliary then message.isNone
  else
  match recoveryRefs closing.id streams with
  | .error _ => false
  | .ok expected =>
      match expected, message with
      | [], none => true
      | _ :: _, some value =>
          value.header.request == some world.requestId &&
            value.header.session == world.sessionId && value.header.role == .assistant &&
            value.header.outcome == .«partial» && value.nativeId.isNone && value.nativeRequestId.isNone &&
            value.header.publication == .requestRecovery generation &&
            value.header.refs == expected && envelopeRefs value == expected &&
            recoveryBlocksValid value.blocks &&
            match reconstructMessage segments noDeniedDocuments value with
            | .ok _ => true
            | .error _ => false
      | _, _ => false

def eligibleOwnedAssistantExists (world : World) : Bool :=
  world.messages.any fun message =>
    message.header.request == some world.requestId &&
      message.header.session == world.sessionId && message.header.role == .assistant &&
      terminalPublicationEligible message.header.publication &&
      match reconstructMessage world.segments noDeniedDocuments message with
      | .ok _ => true
      | .error _ => false

def terminalSelectionValid (world : World) (selection : TerminalSelection) : Bool :=
  match selection with
  | .noMessage => !eligibleOwnedAssistantExists world
  | .message _ => match resolveTerminal (world.messages.map (fun message => message.header))
      noDeniedDocuments world.requestId world.sessionId
      (some selection) with
    | .error _ => false
    | .ok none => false
    | .ok (some header) =>
        match (world.messages.filter (fun message => message.header == header)).dedup with
        | [message] => match reconstructMessage world.segments noDeniedDocuments message with
          | .ok _ => true
          | .error _ => false
        | _ => false

def eligibleOwnedAssistantMetadataExists (world : World) : Bool :=
  world.messages.any fun message =>
    message.header.request == some world.requestId &&
      message.header.session == world.sessionId && message.header.role == .assistant &&
      terminalPublicationEligible message.header.publication

def terminalSelectionMetadataValid (world : World)
    (selection : TerminalSelection) : Bool :=
  match selection with
  | .noMessage => !eligibleOwnedAssistantMetadataExists world
  | .message _ => match resolveTerminal (world.messages.map (fun message => message.header))
      noDeniedDocuments world.requestId world.sessionId (some selection) with
    | .error _ => false
    | .ok none => false
    | .ok (some header) =>
        (world.messages.filter (fun message => message.header == header)).dedup.length == 1

end CanonicalOutput.Execution
