import Proofs.Conformance.Family
import Proofs.Session.Compaction.KeptUserMessages
import Proofs.Session.Compaction.KeptCheckpoint

namespace Conformance.CompactionKeptMessages

open Lean

structure MessageInput where
  id : Nat
  tokens : Nat
  deriving ToJson

structure KeptInput where
  name : String
  cap : Nat
  messages : List MessageInput
  deriving ToJson

structure KeptOutput where
  id : Nat
  tokens : Nat
  cut : Bool
  deriving ToJson

private def msg (id tokens : Nat) : MessageInput :=
  { id, tokens }

private def keptInput (name : String) (cap : Nat) (messages : List MessageInput) : KeptInput :=
  { name, cap, messages }

/-- The model reads only id and size, so the wire input carries messages in that shape. -/
@[conformance_family]
def keptUserMessages : Family KeptInput (List KeptOutput) where
  inputs :=
    [ keptInput "empty" 100 []
    , keptInput "one-fits" 100 [msg 1 48]
    , keptInput "all-fit-exactly" 100 [msg 1 40, msg 2 60]
    , keptInput "one-over" 100 [msg 1 40, msg 2 61]
    , keptInput "newest-over-cap" 100 [msg 1 40, msg 2 101]
    , keptInput "zero-token-start" 100 [msg 1 0, msg 2 40]
    , keptInput "zero-token-middle" 100 [msg 1 40, msg 2 0, msg 3 60]
    , keptInput "zero-token-no-room" 100 [msg 1 0, msg 2 40, msg 3 60, msg 4 100]
    , keptInput "zero-cap-empty" 0 [msg 1 10]
    , keptInput "zero-cap-zero-token" 0 [msg 1 0, msg 2 10]
    , keptInput "oldest-dropped" 100 [msg 1 30, msg 2 50, msg 3 50]
    , keptInput "oldest-cut" 100 [msg 1 120, msg 2 40]
    , keptInput "equal-sizes" 100 [msg 1 50, msg 2 50]
    ]
  model := fun i =>
    (Compaction.KeptUserMessages.keptUserMessages i.cap
      (i.messages.map fun m => ({ id := m.id, tokens := m.tokens } :
        Compaction.KeptUserMessages.Message))).map fun k =>
      { id := k.id, tokens := k.tokens, cut := k.cut }

structure RowInput where
  id : Nat
  user : Option Nat
  tokens : Nat
  cut : Bool
  deriving ToJson

structure CheckpointInput where
  name : String
  cap : Nat
  summary : Option RowInput
  compacted : List RowInput
  retained : List RowInput
  deriving ToJson

structure RowOutput where
  id : Nat
  user : Option Nat
  tokens : Nat
  cut : Bool
  deriving ToJson

private def row? (id : Nat) (user : Option Nat) (tokens : Nat) (cut := false) : RowInput :=
  { id, user, tokens, cut }

private def checkpointInput (name : String) (cap : Nat) (summary : Option RowInput)
    (compacted retained : List RowInput) : CheckpointInput :=
  { name, cap, summary, compacted, retained }

/-- The checkpoint reads identities, not text, so the wire input carries rows in that shape. -/
@[conformance_family]
def keptCheckpoint : Family CheckpointInput (List RowOutput) where
  inputs :=
    [ checkpointInput "no-summary" 100 none
        [row? 1 (some 1) 40, row? 2 none 10]
        [row? 3 (some 3) 60]
    , checkpointInput "no-user-rows" 100 (some (row? 0 none 5))
        [row? 1 none 10, row? 2 none 20]
        [row? 3 none 30]
    , checkpointInput "one-kept" 100 (some (row? 0 none 5))
        [row? 1 none 10, row? 2 (some 2) 40]
        [row? 3 (some 3) 60]
    , checkpointInput "retained-user-only" 100 (some (row? 0 none 5))
        [row? 1 none 10]
        [row? 2 (some 2) 40, row? 3 none 5]
    , checkpointInput "users-in-both" 100 (some (row? 0 none 5))
        [row? 1 (some 1) 40, row? 2 none 10]
        [row? 3 (some 3) 60, row? 4 (some 4) 20]
    , checkpointInput "one-cut" 100 (some (row? 0 none 5))
        [row? 1 (some 1) 120, row? 2 (some 2) 40]
        [row? 3 none 5]
    , checkpointInput "second-reduction" 100
        (some (row? 0 none 5))
        [row? 0 none 5, row? 1 (some 1) 40, row? 2 none 10]
        [row? 3 (some 3) 60]
    ]
  model := fun i =>
    (Compaction.KeptCheckpoint.checkpoint i.cap
      (i.summary.map fun r => ({ id := r.id, user := r.user, tokens := r.tokens, cut := r.cut } :
        Compaction.KeptCheckpoint.Row))
      (i.compacted.map fun r => ({ id := r.id, user := r.user, tokens := r.tokens, cut := r.cut } :
        Compaction.KeptCheckpoint.Row))
      (i.retained.map fun r => ({ id := r.id, user := r.user, tokens := r.tokens, cut := r.cut } :
        Compaction.KeptCheckpoint.Row))).map fun r =>
      { id := r.id, user := r.user, tokens := r.tokens, cut := r.cut }

structure CapInput where
  closesLoop : Bool
  digest : Bool
  room : Nat
  deriving ToJson

/-- Every way a checkpoint comes about, with and without room. -/
@[conformance_family]
def checkpointCap : Family CapInput Nat where
  inputs := [false, true].flatMap fun closesLoop => [false, true].flatMap fun digest =>
    [0, 100].map fun room => { closesLoop, digest, room }
  model := fun i => Compaction.KeptCheckpoint.checkpointCap i.closesLoop i.digest i.room

end Conformance.CompactionKeptMessages
