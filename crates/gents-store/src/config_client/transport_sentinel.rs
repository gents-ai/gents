use std::sync::Arc;

use anyhow::{bail, Context as _};
use gents_protocol::schemas::{
    identity_policy_resource, is_replicated_protocol_collection, BuiltInPolicy, HomePolicyIds,
};
use serde::{Deserialize, Serialize};

use super::{
    delegation, ClientSigningCapability, RequestBoundAudience, VERA_REQUEST_BOUND_LIFETIME,
};
use crate::acp_telemetry::AcpOpTimer;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Approval {
    account: String,
    collection: String,
    parent: String,
    token: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublisherApproval {
    account: String,
    parent: String,
    publisher: String,
    token: String,
}

fn publisher_command<'a>(
    parent: &'a str,
    subject: &'a vera_delegation::SubjectRef,
) -> vera_delegation::PolicyCommand<'a> {
    vera_delegation::PolicyCommand {
        policy_id: HomePolicyIds::embedded_vera_transport_v2().id(BuiltInPolicy::Household),
        resource: "nodes",
        object_id: parent,
        action: vera_delegation::PolicyAction::SetRelationship {
            relation: "transport_publisher",
            subject: vera_delegation::PolicySubject::Actor(subject),
        },
    }
}

pub fn prepare_publisher(
    account: &ClientSigningCapability,
    audience: &RequestBoundAudience,
    parent: &str,
    publisher: &identity::Did,
) -> anyhow::Result<PublisherApproval> {
    if parent.is_empty() || publisher.is_wildcard() {
        bail!("an individual publisher and parent are required");
    }
    let subject = vera_delegation::SubjectRef::Actor(publisher.to_string());
    let token = delegation::mint_request_bound(
        account,
        audience,
        &publisher_command(parent, &subject),
        VERA_REQUEST_BOUND_LIFETIME,
    )?;
    Ok(PublisherApproval {
        account: account.did().to_owned(),
        parent: parent.to_owned(),
        publisher: publisher.to_string(),
        token,
    })
}

pub async fn submit_publisher(
    node: &Arc<defra_node::Node>,
    expected_account: &str,
    approval: PublisherApproval,
) -> anyhow::Result<()> {
    if approval.account != expected_account || approval.parent.is_empty() {
        bail!("publisher signer differs from the anchored account");
    }
    let account = identity::Did::new(&approval.account)?;
    let publisher = identity::Did::new(&approval.publisher)?;
    if publisher.is_wildcard() {
        bail!("publisher must be an individual");
    }
    let policy = HomePolicyIds::embedded_vera_transport_v2().id(BuiltInPolicy::Household);
    let provider = node.document_acp();
    let parent = approval.parent;
    let owner = {
        let (provider, parent) = (Arc::clone(&provider), parent.clone());
        crate::node_scope::on_pool(node, move || async move {
            provider.get_doc_owner(policy, "nodes", &parent).await
        })
        .await??
    };
    if owner.as_ref() != Some(&account) {
        bail!("publisher Node is not owned by the anchored account");
    }
    let timer = AcpOpTimer::start("submit_transport_publisher");
    let context = defra_core::RequestContext::default()
        .with_request_delegation(approval.account, approval.token);
    let bound = acp::bound_to_request(&provider, &context);
    let result = crate::node_scope::on_pool(node, move || async move {
        bound
            .add_relationship(
                &account,
                acp::Subject::entity(publisher),
                policy,
                "nodes",
                &parent,
                "transport_publisher",
                &[],
            )
            .await
    })
    .await?;
    timer.finish_result_for_node(node, "Node", "transport_publisher", &result);
    result?;
    Ok(())
}

#[cfg(feature = "vera")]
pub async fn revoke_device_grants(
    node: &defra_node::Node,
    scope: &crate::schema::catalog::SharedTransportHome,
    node_document: &str,
    device: &identity::Did,
    signer: &ClientSigningCapability,
) -> Result<(), super::ConfigClientError> {
    use super::{ConfigClientError, DelegationError};
    use crate::local::document_acp::{node_delegation_audience, node_provider_time};

    if signer.did() != scope.account.as_str() || device.is_wildcard() {
        return Err(ConfigClientError::SharedDeviceAdmission);
    }
    let provider = node.document_acp();
    let policy_id = HomePolicyIds::embedded_vera_transport_v2().id(BuiltInPolicy::Household);
    let provider_error = |error| ConfigClientError::Node(Box::new(defra_node::Error::Acp(error)));
    let owned = {
        let provider = Arc::clone(&provider);
        let account = scope.account.clone();
        let documents = [
            ("device_groups", scope.group.clone()),
            ("nodes", node_document.to_owned()),
        ];
        crate::node_scope::on_pool(node, move || async move {
            for (resource, document) in documents {
                let owner = provider
                    .get_doc_owner(policy_id, resource, &document)
                    .await?;
                if owner.as_ref() != Some(&account) {
                    return Ok(false);
                }
            }
            Ok(true)
        })
        .await?
        .map_err(provider_error)?
    };
    if !owned {
        return Err(ConfigClientError::SharedDeviceAdmission);
    }
    let bound = RequestBoundAudience {
        audience: node_delegation_audience(node).ok_or(DelegationError::AudienceUnavailable)?,
        issued_at: node_provider_time(node).ok_or(DelegationError::AudienceUnavailable)?,
    };
    let subject = vera_delegation::SubjectRef::Actor(device.to_string());
    let mut revocations = Vec::new();
    let on_node = super::device_group::DEVICE_NODE_RELATIONS
        .into_iter()
        .map(|relation| ("nodes", node_document, relation));
    for (resource, object_id, relation) in
        std::iter::once(("device_groups", scope.group.as_str(), "member")).chain(on_node)
    {
        let token = delegation::mint_request_bound(
            signer,
            &bound,
            &vera_delegation::PolicyCommand {
                policy_id,
                resource,
                object_id,
                action: vera_delegation::PolicyAction::DeleteRelationship {
                    relation,
                    subject: vera_delegation::PolicySubject::Actor(&subject),
                },
            },
            VERA_REQUEST_BOUND_LIFETIME,
        )?;
        let context = defra_core::RequestContext::default()
            .with_request_delegation(scope.account.to_string(), token);
        revocations.push((
            acp::bound_to_request(&provider, &context),
            resource,
            object_id.to_owned(),
            relation,
        ));
    }
    let (account, device) = (scope.account.clone(), device.clone());
    crate::node_scope::on_pool(node, move || async move {
        for (bound, resource, object_id, relation) in revocations {
            bound
                .delete_actor_relationship(
                    &account,
                    &device,
                    policy_id,
                    resource,
                    &object_id,
                    relation,
                    &[],
                )
                .await?;
        }
        Ok(())
    })
    .await?
    .map_err(provider_error)
}

/// The relationship a sentinel registers its collection with: the Node it
/// is published under, the `parent` the resource's `collection.create`
/// follows.
fn parent_relationship(parent: &str) -> [acp::DerivedRelationship; 1] {
    [acp::DerivedRelationship {
        relation: "parent".to_owned(),
        target_resource: "nodes".to_owned(),
        target_doc_id: parent.to_owned(),
    }]
}

fn command<'a>(
    collection: &str,
    relationships: &'a [acp::DerivedRelationship; 1],
) -> anyhow::Result<vera_delegation::PolicyCommand<'a>> {
    if !is_replicated_protocol_collection(collection) || relationships[0].target_doc_id.is_empty() {
        bail!("invalid transport sentinel selection");
    }
    let ids = HomePolicyIds::embedded_vera_transport_v2();
    let resource = identity_policy_resource(collection).context("unknown transport resource")?;
    let child = crate::schema::catalog::runtime_catalog(ids)
        .baseline
        .iter()
        .find(|entry| entry.name == collection)
        .and_then(|entry| entry.expected_collection_id)
        .context("missing canonical transport collection identity")?;
    Ok(vera_delegation::PolicyCommand {
        policy_id: ids.id(BuiltInPolicy::Household),
        resource,
        object_id: child,
        action: vera_delegation::PolicyAction::register(relationships),
    })
}

pub fn prepare(
    account: &ClientSigningCapability,
    audience: &RequestBoundAudience,
    collection: &str,
    parent: &str,
) -> anyhow::Result<Approval> {
    let relationships = parent_relationship(parent);
    let operation = command(collection, &relationships)?;
    let token =
        delegation::mint_request_bound(account, audience, &operation, VERA_REQUEST_BOUND_LIFETIME)?;
    Ok(Approval {
        account: account.did().to_owned(),
        collection: collection.to_owned(),
        parent: parent.to_owned(),
        token,
    })
}

pub async fn submit(
    node: &Arc<defra_node::Node>,
    expected_account: &str,
    approval: Approval,
) -> anyhow::Result<()> {
    if approval.account != expected_account {
        bail!("sentinel signer differs from the anchored account");
    }
    let relationships = parent_relationship(&approval.parent);
    let operation = command(&approval.collection, &relationships)?;
    let account = identity::Did::new(&approval.account)?;
    let provider = node.document_acp();
    let (policy, resource, object) = (
        operation.policy_id.to_owned(),
        operation.resource.to_owned(),
        operation.object_id.to_owned(),
    );
    let parent_owned = {
        let provider = Arc::clone(&provider);
        let (policy, resource, object) = (policy.clone(), resource.clone(), object.clone());
        let (parent, account) = (approval.parent.clone(), account.clone());
        crate::node_scope::on_pool(node, move || async move {
            if provider
                .get_doc_owner(&policy, "nodes", &parent)
                .await?
                .as_ref()
                != Some(&account)
            {
                return Ok(None);
            }
            provider
                .get_doc_owner(&policy, &resource, &object)
                .await
                .map(Some)
        })
        .await?
        .map_err(anyhow::Error::from)?
    };
    let Some(existing) = parent_owned else {
        bail!("sentinel parent is not owned by the anchored account");
    };
    if let Some(existing_owner) = existing {
        if existing_owner != account {
            bail!(
                "transport collection {} ({}/{}) is already bootstrapped on this Vera chain by \
                 account {}; a Vera chain currently maps 1:1 to one fleet host account (join \
                 additional hosts as followers with --vera-anchor and --vera-device-admission \
                 instead of --vera-cluster-trust)",
                approval.collection,
                operation.resource,
                operation.object_id,
                existing_owner
            );
        }
        bail!(
            "transport collection {} ({}/{}) is already registered on this Vera chain by this \
             account {} (for example from an existing host or an interrupted bootstrap); reuse \
             the existing host home or reset the Vera chain before re-bootstrapping",
            approval.collection,
            operation.resource,
            operation.object_id,
            existing_owner
        );
    }
    let timer = AcpOpTimer::start("submit_transport_sentinel");
    let context = defra_core::RequestContext::default()
        .with_request_delegation(approval.account, approval.token);
    let bound = acp::bound_to_request(&provider, &context);
    let result = crate::node_scope::on_pool(node, move || async move {
        bound
            .register_doc_object(&account, &policy, &resource, &object, &relationships)
            .await
    })
    .await?;
    timer.finish_result_for_node(node, &approval.collection, "parent", &result);
    result?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_signature_binds_the_exact_sentinel_and_deployment() {
        let account = crate::test_support::config_signer();
        let audience = RequestBoundAudience {
            audience: gents_protocol::delegation_audience::DelegationAudience {
                worker: account.did().to_owned(),
                deployment: 42,
                genesis_id: Some(format!("0x{}", "ab".repeat(32))),
            },
            issued_at: 1000,
        };
        let approval = prepare(&account, &audience, "Network", "node-a").unwrap();
        let claims = vera_crypto::jwt::verify_bearer_token(&approval.token).unwrap();
        assert_eq!(claims.iss, account.did());
        assert_eq!(claims.sub, audience.audience.worker);
        assert_eq!(claims.aud, "vera:42");
        let request = claims.request.unwrap();
        assert_eq!(request.genesis_id, [0xab; 32]);
        assert_eq!(
            request.digest,
            vera_delegation::request_digest(
                &command("Network", &parent_relationship("node-a")).unwrap()
            )
            .unwrap()
        );
        assert_ne!(
            request.digest,
            vera_delegation::request_digest(
                &command("Network", &parent_relationship("node-b")).unwrap()
            )
            .unwrap()
        );
        assert_ne!(
            request.digest,
            vera_delegation::request_digest(
                &command("NetworkEnrollmentRequest", &parent_relationship("node-a")).unwrap()
            )
            .unwrap()
        );
        assert!(prepare(&account, &audience, "Node", "node-a").is_err());
        let publisher = identity::Did::new(account.did()).unwrap();
        let grant = prepare_publisher(&account, &audience, "node-a", &publisher).unwrap();
        let grant_claims = vera_crypto::jwt::verify_bearer_token(&grant.token).unwrap();
        let subject = vera_delegation::SubjectRef::Actor(publisher.to_string());
        let digest =
            vera_delegation::request_digest(&publisher_command("node-a", &subject)).unwrap();
        assert_eq!(grant_claims.request.unwrap().digest, digest);
        assert!(
            prepare_publisher(&account, &audience, "node-a", &identity::Did::wildcard()).is_err()
        );
    }
}
