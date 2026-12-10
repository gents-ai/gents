import Proofs.Store.PostponedDeviceGroup
import Proofs.Conformance.Family

deriving instance Lean.ToJson for PostponedDeviceGroup.BeforeProbe
deriving instance Lean.ToJson for PostponedDeviceGroup.AfterRefusal

attribute [conformance_function]
  PostponedDeviceGroup.beforeProbe
  PostponedDeviceGroup.afterRefusal
