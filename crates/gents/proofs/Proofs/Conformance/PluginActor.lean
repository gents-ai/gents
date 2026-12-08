import Proofs.Pack.PluginActor
import Proofs.Conformance.Family

deriving instance Lean.ToJson for Pack.PluginActor.StreamRouteAction

attribute [conformance_function]
  Pack.PluginActor.admitDeclaration
  Pack.PluginActor.routeInboundStream
