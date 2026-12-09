import Proofs.Pack.PluginActor
import Proofs.Conformance.Family

deriving instance Lean.ToJson for Pack.PluginActor.StreamRouteAction
deriving instance Lean.ToJson for Pack.PluginActor.ActorCallRouteAction

attribute [conformance_function]
  Pack.PluginActor.admitDeclaration
  Pack.PluginActor.routeInboundStream
  Pack.PluginActor.routeSiblingActorCall
