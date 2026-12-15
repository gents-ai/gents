import Proofs.Pack.EmbeddedScript
import Proofs.Conformance.Family

deriving instance Lean.ToJson for Pack.EmbeddedScript.FsGrant

attribute [conformance_function] Pack.EmbeddedScript.admit
