import Proofs.Store.Identity.Household
import Proofs.Conformance.Family

namespace Conformance.CommandTaskRunAccess

open Lean Identity.Household

structure Input where
  name : String
  actor : String
  operation : String
  deriving ToJson

/-- `Identity.Household` over `command_task_runs`: only Node administration
(`user`, `admin`) passes the `parent->update` create gate; the hosting runtime
(`runtime_writer`) reads and updates execution state without deleting; the
requester (`user`) retains native creator ownership; `readonly_client`
(`runtime_reader` on `Node`), ordinary Agents and strangers are denied create,
read and update. -/
@[conformance_family]
def access : Family Input Bool where
  inputs :=
    [ { name := "agent_creates", actor := "worker", operation := "create" }
    , { name := "readonly_client_creates", actor := "readonly_client", operation := "create" }
    , { name := "user_creates", actor := "user", operation := "create" }
    , { name := "agent_reads", actor := "worker", operation := "read" }
    , { name := "readonly_client_reads", actor := "readonly_client", operation := "read" }
    , { name := "agent_updates", actor := "worker", operation := "update" }
    , { name := "runtime_reads", actor := "runtime", operation := "read" }
    , { name := "runtime_updates", actor := "runtime", operation := "update" }
    , { name := "user_reads", actor := "user", operation := "read" }
    , { name := "user_updates", actor := "user", operation := "update" }
    , { name := "runtime_deletes", actor := "runtime", operation := "delete" }
    , { name := "user_deletes", actor := "user", operation := "delete" } ]
  model := fun i =>
    if i.operation = "create" then
      gatedCreateAllowed policy commandTaskRunFixture i.actor "command_task_runs" "nodes" "node"
    else
      allowed 5 commandTaskRunFixture i.actor "command_task_runs" "run" i.operation

end Conformance.CommandTaskRunAccess
