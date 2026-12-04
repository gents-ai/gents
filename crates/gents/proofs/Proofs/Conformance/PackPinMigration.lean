import Proofs.Pack.PinMigration
import Proofs.Conformance.Family

deriving instance Lean.ToJson for PackPinMigration.Pin

attribute [conformance_function] PackPinMigration.stage PackPinMigration.publish
