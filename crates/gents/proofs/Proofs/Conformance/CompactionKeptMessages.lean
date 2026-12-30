import Proofs.Conformance.Family
import Proofs.Session.Compaction.KeptUserMessages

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

end Conformance.CompactionKeptMessages
