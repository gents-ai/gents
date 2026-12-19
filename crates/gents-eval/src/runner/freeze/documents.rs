use anyhow::{Context, Result};
#[cfg(test)]
use serde::{Deserialize, Serialize};

use super::refused;
use crate::runner::executor::InferenceBinding;
use crate::DefinitionRef;
use gents_documents::{desired_state_document_digest, read_desired_state_document_in_txn};
use gents_documents::{
    BackendAuth, EvalDefinition, InferenceBackend, InferenceExecution, InferenceProfile,
    InferenceRetryPolicy, InferenceSampling,
};
use gents_inference::auth::credential::{
    resolve_oauth_credential, resolve_oauth_pool, AccountPick,
};
use gents_inference::backends::provider::BackendProviderOauthExt;
use gents_store::collection::Collection;
use gents_store::config_client::ConfigAccess;

/// Lean `Eval.NodeOauthFreezeDecision`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(test, derive(Serialize, Deserialize))]
#[cfg_attr(test, serde(rename_all = "snake_case"))]
pub(crate) enum NodeOauthFreezeDecision {
    AllowWithoutOauth,
    AllowWithBrokeredOauth,
    RefuseNotAuthorized,
    RefuseUnsupportedProvider,
    RefuseHostBash,
    RefuseContainerized,
    RefuseMissingCredentials,
}

/// Lean `Eval.nodeOauthFreezeDecision`.
pub(crate) fn node_oauth_freeze_decision(
    uses_node_oauth: bool,
    allow_node_oauth: bool,
    has_oauth_provider: bool,
    allows_host_bash: bool,
    containerized: bool,
    has_matching_credentials: bool,
) -> NodeOauthFreezeDecision {
    if !uses_node_oauth {
        NodeOauthFreezeDecision::AllowWithoutOauth
    } else if !allow_node_oauth {
        NodeOauthFreezeDecision::RefuseNotAuthorized
    } else if !has_oauth_provider {
        NodeOauthFreezeDecision::RefuseUnsupportedProvider
    } else if allows_host_bash {
        NodeOauthFreezeDecision::RefuseHostBash
    } else if containerized {
        NodeOauthFreezeDecision::RefuseContainerized
    } else if has_matching_credentials {
        NodeOauthFreezeDecision::AllowWithBrokeredOauth
    } else {
        NodeOauthFreezeDecision::RefuseMissingCredentials
    }
}

#[derive(Clone, Debug)]
pub(crate) struct NodeOauthUsage {
    pub(crate) backend_id: String,
    pub(crate) provider_kind: gents_loop::backend_provider::BackendProviderKind,
    pub(crate) endpoint: String,
    pub(crate) auth: BackendAuth,
    pub(crate) account_count: usize,
}

impl NodeOauthUsage {
    pub(crate) fn broker_allowance(
        &self,
    ) -> Option<gents_inference::auth::credential::BrokerAllowance> {
        let provider = self.provider_kind.oauth_provider()?;
        match &self.auth {
            BackendAuth::NodeOAuth { account_ref } => {
                Some(gents_inference::auth::credential::BrokerAllowance::new(
                    provider,
                    &self.endpoint,
                    account_ref.clone(),
                    false,
                ))
            }
            BackendAuth::NodeOAuthPool { .. } => {
                Some(gents_inference::auth::credential::BrokerAllowance::new(
                    provider,
                    &self.endpoint,
                    None,
                    true,
                ))
            }
            _ => None,
        }
    }
}

pub(super) async fn read_document<T>(
    access: &ConfigAccess,
    collection: Collection,
    owner: &str,
    id: &str,
) -> Result<Option<T>>
where
    T: serde::de::DeserializeOwned,
{
    let found = access
        .transact_readonly("eval.freeze.read_configuration", |txn| {
            Box::pin(
                async move { read_desired_state_document_in_txn(txn, collection, owner, id).await },
            )
        })
        .await?;
    found
        .map(|value| {
            serde_json::from_value(value)
                .with_context(|| format!("decoding {} {id:?}", collection.graphql_type()))
        })
        .transpose()
}

pub async fn load_definition(
    access: &ConfigAccess,
    owner: &str,
    definition_id: &str,
) -> Result<EvalDefinition> {
    let definition: EvalDefinition =
        read_document(access, Collection::EvalDefinition, owner, definition_id)
            .await?
            .ok_or_else(|| refused(format!("no eval definition {definition_id:?} for {owner}")))?;
    definition.validate().map_err(|error| {
        refused(format!(
            "eval definition {:?}: {error:#}",
            definition.definition_id
        ))
    })?;
    Ok(definition)
}

pub fn definition_ref(definition: &EvalDefinition) -> Result<DefinitionRef> {
    Ok(DefinitionRef {
        definition_id: definition.definition_id.clone(),
        comparability_version: definition.comparability_version,
        digest: desired_state_document_digest(&serde_json::to_value(definition)?)?,
    })
}

pub async fn check_node_oauth_backend(
    access: &ConfigAccess,
    owner: &str,
    backend: &InferenceBackend,
    allow_node_oauth: bool,
    allows_host_bash: bool,
    containerized: bool,
) -> Result<std::result::Result<(), String>> {
    Ok(resolve_node_oauth_usage(
        access,
        owner,
        backend,
        allow_node_oauth,
        allows_host_bash,
        containerized,
    )
    .await?
    .map(|_| ()))
}

async fn resolve_node_oauth_usage(
    access: &ConfigAccess,
    owner: &str,
    backend: &InferenceBackend,
    allow_node_oauth: bool,
    allows_host_bash: bool,
    containerized: bool,
) -> Result<std::result::Result<Option<NodeOauthUsage>, String>> {
    let uses_node_oauth = backend.auth.uses_node_oauth();
    let oauth_provider = backend.provider_kind.oauth_provider();
    // Lean `node_oauth_decision_ignores_credentials_when_not_eligible` proves the decision
    // is invariant to `has_matching_credentials` whenever any earlier gate fails, so we only
    // read OAuth credentials on the launching home when all earlier gates admit.
    let account_count =
        if uses_node_oauth && allow_node_oauth && !allows_host_bash && !containerized {
            match (oauth_provider, &backend.auth) {
                (Some(provider), BackendAuth::NodeOAuth { account_ref }) => usize::from(
                    resolve_oauth_credential(
                        access,
                        owner,
                        provider,
                        AccountPick::Reference(account_ref.as_deref()),
                    )
                    .await
                    .with_context(|| {
                        format!(
                            "resolving OAuthCredential for backend {:?} ({provider})",
                            backend.backend_id
                        )
                    })?
                    .is_some(),
                ),
                (Some(provider), BackendAuth::NodeOAuthPool { .. }) => {
                    resolve_oauth_pool(access, owner, provider)
                        .await
                        .with_context(|| {
                            format!(
                                "resolving OAuthCredential pool for backend {:?} ({provider})",
                                backend.backend_id
                            )
                        })?
                        .len()
                }
                _ => 0,
            }
        } else {
            0
        };

    match node_oauth_freeze_decision(
        uses_node_oauth,
        allow_node_oauth,
        oauth_provider.is_some(),
        allows_host_bash,
        containerized,
        account_count > 0,
    ) {
        NodeOauthFreezeDecision::AllowWithoutOauth => Ok(Ok(None)),
        NodeOauthFreezeDecision::AllowWithBrokeredOauth => Ok(Ok(Some(NodeOauthUsage {
            backend_id: backend.backend_id.clone(),
            provider_kind: backend.provider_kind,
            endpoint: backend
                .provider_kind
                .canonical_oauth_endpoint(&backend.endpoint),
            auth: backend.auth.clone(),
            account_count,
        }))),
        NodeOauthFreezeDecision::RefuseNotAuthorized => Ok(Err(format!(
            "backend {:?} authenticates with node_oauth; an eval run must not \
             spend the launching principal's subscription credential unless \
             explicitly authorized with --allow-node-oauth (GENTS_EVAL_ALLOW_NODE_OAUTH=1)",
            backend.backend_id
        ))),
        NodeOauthFreezeDecision::RefuseUnsupportedProvider => Ok(Err(format!(
            "backend {:?} ({}) authenticates with node_oauth, which has no OAuth provider",
            backend.backend_id, backend.provider_kind
        ))),
        NodeOauthFreezeDecision::RefuseHostBash => Ok(Err(format!(
            "backend {:?} authenticates with node_oauth and cannot be combined with host bash \
             in any cell of the run or batch",
            backend.backend_id
        ))),
        NodeOauthFreezeDecision::RefuseContainerized => Ok(Err(format!(
            "backend {:?} authenticates with node_oauth and cannot run with containerized \
             child processes that cannot reach the host loopback OAuth broker",
            backend.backend_id
        ))),
        NodeOauthFreezeDecision::RefuseMissingCredentials => Ok(Err(format!(
            "backend {:?} ({}) requires an enabled OAuthCredential for {owner}, \
             but none was found; sign in on the launching home first",
            backend.backend_id, backend.provider_kind
        ))),
    }
}

pub(super) async fn inference_binding(
    access: &ConfigAccess,
    owner: &str,
    cell_id: &str,
    inference_profile_id: &str,
    allow_node_oauth: bool,
    allows_host_bash: bool,
    containerized: bool,
) -> Result<(InferenceBinding, Option<NodeOauthUsage>)> {
    let profile: InferenceProfile = read_document(
        access,
        Collection::InferenceProfile,
        owner,
        inference_profile_id,
    )
    .await?
    .ok_or_else(|| {
        refused(format!(
            "cell {cell_id:?} names no inference profile {inference_profile_id:?}"
        ))
    })?;
    let backend: InferenceBackend = read_document(
        access,
        Collection::InferenceBackend,
        owner,
        &profile.backend_id,
    )
    .await?
    .ok_or_else(|| {
        refused(format!(
            "inference profile {:?} names no backend {:?}",
            profile.profile_id, profile.backend_id
        ))
    })?;
    let sampling: Option<InferenceSampling> = match &profile.sampling_id {
        Some(sampling_id) => Some(
            read_document(access, Collection::InferenceSampling, owner, sampling_id)
                .await?
                .ok_or_else(|| {
                    refused(format!(
                        "inference profile {:?} names no sampling document {sampling_id:?}",
                        profile.profile_id
                    ))
                })?,
        ),
        None => None,
    };
    let execution: Option<InferenceExecution> = match &profile.execution_id {
        Some(execution_id) => Some(
            read_document(access, Collection::InferenceExecution, owner, execution_id)
                .await?
                .ok_or_else(|| {
                    refused(format!(
                        "inference profile {:?} names no execution {execution_id:?}",
                        profile.profile_id
                    ))
                })?,
        ),
        None => None,
    };
    let retry_policy: Option<InferenceRetryPolicy> =
        match execution.as_ref().and_then(|e| e.retry_policy_id.as_ref()) {
            Some(retry_policy_id) => Some(
                read_document(
                    access,
                    Collection::InferenceRetryPolicy,
                    owner,
                    retry_policy_id,
                )
                .await?
                .ok_or_else(|| {
                    refused(format!(
                        "inference profile {:?} names no retry policy {retry_policy_id:?}",
                        profile.profile_id
                    ))
                })?,
            ),
            None => None,
        };

    let node_oauth = resolve_node_oauth_usage(
        access,
        owner,
        &backend,
        allow_node_oauth,
        allows_host_bash,
        containerized,
    )
    .await?
    .map_err(refused)?;

    Ok((
        InferenceBinding {
            profile: serde_json::to_value(&profile)?,
            backend: serde_json::to_value(&backend)?,
            sampling: sampling.as_ref().map(serde_json::to_value).transpose()?,
            execution: execution.as_ref().map(serde_json::to_value).transpose()?,
            retry_policy: retry_policy
                .as_ref()
                .map(serde_json::to_value)
                .transpose()?,
            seed: 0,
        },
        node_oauth,
    ))
}
