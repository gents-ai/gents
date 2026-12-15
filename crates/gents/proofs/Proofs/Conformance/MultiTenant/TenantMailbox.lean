import Proofs.Store.Identity.TenantMailbox
import Proofs.Conformance.Family

namespace Conformance.MultiTenantMailbox

open Lean Identity.TenantMailbox Identity.Tenant Identity.MailboxAccess

structure RecipientInput where
  name : String
  tenantActive : Bool
  designatedRecipients : List String
  tenantOwners : List String
  humanSigner : Option String
  deriving ToJson

/-- Multi-tenant mailbox recipient resolution from `Identity.TenantMailbox`:
replays `resolveMailboxRecipientFromAcp` and `filingRecipient` across unique
designated `tenants#mailbox_recipient`, sole `tenant_owner` fallback, ambiguous
multi-owner/multi-designated fail-closed `none`, suspended tenant `none`, and
human-signed session signer. -/
@[conformance_family]
def recipientResolution : Family RecipientInput (Option String) where
  inputs :=
    [ { name := "unique_designated_recipient", tenantActive := true,
        designatedRecipients := ["ops-a"], tenantOwners := ["user-a", "co-owner-a"], humanSigner := none }
    , { name := "sole_owner_fallback", tenantActive := true,
        designatedRecipients := [], tenantOwners := ["user-a"], humanSigner := none }
    , { name := "ambiguous_multi_owner_fails_closed", tenantActive := true,
        designatedRecipients := [], tenantOwners := ["user-a", "co-owner-a"], humanSigner := none }
    , { name := "ambiguous_multi_designated_fails_closed", tenantActive := true,
        designatedRecipients := ["ops-a", "ops-b"], tenantOwners := ["user-a"], humanSigner := none }
    , { name := "empty_tenant_fails_closed", tenantActive := true,
        designatedRecipients := [], tenantOwners := [], humanSigner := none }
    , { name := "suspended_tenant_fails_closed", tenantActive := false,
        designatedRecipients := ["ops-a"], tenantOwners := ["user-a"], humanSigner := none }
    , { name := "human_signed_session_routes_to_signer", tenantActive := true,
        designatedRecipients := ["ops-a"], tenantOwners := ["user-a"], humanSigner := some "member-a" } ]
  model := fun i =>
    let ownerRels := i.tenantOwners.map fun d =>
      ⟨"tenants", "tenant-a", "tenant_owner", .actor d⟩
    let desigRels := i.designatedRecipients.map fun d =>
      ⟨"tenants", "tenant-a", "mailbox_recipient", .actor d⟩
    let memberRels := (i.designatedRecipients ++ i.humanSigner.toList).map fun d =>
      ⟨"tenants", "tenant-a", "member", .actor d⟩
    let regObjs :=
      if i.tenantActive then [⟨"tenant_registrations", "tenant-a", "op"⟩] else []
    let regRels :=
      if i.tenantActive then [⟨"tenant_registrations", "tenant-a", "parent", .object "nodes" "node-1"⟩] else []
    let sessCreator := i.humanSigner.getD "eng-a"
    let s : Identity.Household.State :=
      { objects :=
          [ ⟨"nodes", "node-1", "op"⟩
          , ⟨"tenants", "tenant-a", "custodian:tenant-a"⟩
          , ⟨"tenant_agents", "eng-a", "custodian:tenant-a"⟩
          , ⟨"sessions", "sess-a", "custodian:tenant-a"⟩ ] ++ regObjs
        relations :=
          [ ⟨"tenants", "tenant-a", "parent", .object "nodes" "node-1"⟩
          , ⟨"tenants", "tenant-a", "administrator", .actor "eng-a"⟩
          , ⟨"tenant_agents", "eng-a", "parent", .object "tenants" "tenant-a"⟩
          , ⟨"tenant_agents", "eng-a", "executor", .actor "eng-a"⟩
          , ⟨"sessions", "sess-a", "parent", .object "tenant_agents" "eng-a"⟩
          , ⟨"sessions", "sess-a", "creator", .actor sessCreator⟩ ] ++
          ownerRels ++ desigRels ++ memberRels ++ regRels
        enrolled := [] }
    let auth : AuthenticatedLineage :=
      match i.humanSigner with
      | some signer =>
          { lineage := [⟨.client, signer⟩]
          , boundAgentDocId := "eng-a"
          , boundSessionDocId := "sess-a"
          , boundSessionIncarnation := 1
          , boundSessionCreator := signer
          , boundFilingActor := "eng-a"
          , boundSourceDoc := none
          , claimCommitted := true }
      | none =>
          { lineage := [⟨.automatedTrigger, "eng-a"⟩]
          , boundAgentDocId := "eng-a"
          , boundSessionDocId := "sess-a"
          , boundSessionIncarnation := 1
          , boundSessionCreator := "eng-a"
          , boundFilingActor := "eng-a"
          , boundSourceDoc := some ("tenant_configuration", "doc-a")
          , claimCommitted := true }
    filingRecipient s (fun id => if id == "sess-a" then some 1 else none) "node-1" "sess-a" auth

end Conformance.MultiTenantMailbox
