use std::sync::Arc;

use defra_node::Node as EmbeddedNode;

use crate::auth::credential::OAuthRefreshKind;
use crate::backends::provider::BackendProviderOauthExt;
use gents_documents::InferenceBackend;

pub struct OAuthProbeContext<'a> {
    pub node: Arc<EmbeddedNode>,
    pub node_did: &'a str,
}

#[derive(Debug, thiserror::Error)]
#[error("{context}: {source:#}")]
pub(crate) struct OAuthProbeError {
    context: String,
    #[source]
    pub(super) source: crate::auth::credential::OAuthCredentialError,
}

pub(crate) async fn oauth_credential_for_probe(
    context: &OAuthProbeContext<'_>,
    backend: &InferenceBackend,
) -> std::result::Result<crate::auth::credential::OAuthCredential, OAuthProbeError> {
    let provider = backend
        .provider_kind
        .oauth_provider()
        .ok_or_else(|| OAuthProbeError {
            context: format!(
                "resolving OAuth credential for backend {}",
                backend.backend_id
            ),
            source: anyhow::anyhow!("backend kind has no OAuth provider").into(),
        })?;
    if let Some(broker) = crate::auth::credential::node_oauth_broker(&context.node) {
        let canonical_endpoint = backend
            .provider_kind
            .canonical_oauth_endpoint(&backend.endpoint);
        let map_broker_err = |error: crate::auth::credential::OAuthBrokerError| {
            use crate::auth::credential::{
                BrokerErrorKind, OAuthAuthProblem, OAuthBrokerError, OAuthCredentialAuthError,
            };
            let source = match &error {
                OAuthBrokerError::Rejected { kind, message, .. } => match kind {
                    BrokerErrorKind::Missing => OAuthCredentialAuthError {
                        problem: OAuthAuthProblem::Missing,
                        message: message.clone(),
                    }
                    .into(),
                    BrokerErrorKind::Expired => OAuthCredentialAuthError {
                        problem: OAuthAuthProblem::Expired,
                        message: message.clone(),
                    }
                    .into(),
                    BrokerErrorKind::NotEntitled => OAuthCredentialAuthError {
                        problem: OAuthAuthProblem::NotEntitled,
                        message: message.clone(),
                    }
                    .into(),
                    BrokerErrorKind::TransientRefreshFailed => OAuthCredentialAuthError {
                        problem: OAuthAuthProblem::Other(message.clone()),
                        message: message.clone(),
                    }
                    .into(),
                    BrokerErrorKind::Forbidden | BrokerErrorKind::Internal => {
                        anyhow::Error::from(error).into()
                    }
                },
                _ => anyhow::Error::from(error).into(),
            };
            OAuthProbeError {
                context: format!(
                    "resolving brokered OAuth credential for backend {} provider {provider}",
                    backend.backend_id
                ),
                source,
            }
        };
        let account = if matches!(
            backend.auth,
            gents_documents::BackendAuth::NodeOAuthPool { .. }
        ) {
            broker
                .resolve_pool(provider, &canonical_endpoint)
                .await
                .map_err(map_broker_err)?
                .into_iter()
                .next()
                .ok_or_else(|| OAuthProbeError {
                    context: format!(
                        "resolving brokered OAuth pool for backend {} provider {provider}",
                        backend.backend_id
                    ),
                    source: crate::auth::credential::OAuthCredentialAuthError {
                        problem: crate::auth::credential::OAuthAuthProblem::Missing,
                        message: format!(
                            "no enabled OAuth pool credentials for provider {provider}"
                        ),
                    }
                    .into(),
                })?
        } else {
            broker
                .resolve_account(
                    provider,
                    &canonical_endpoint,
                    backend.auth.oauth_account_ref(),
                )
                .await
                .map_err(map_broker_err)?
        };
        return Ok(crate::auth::credential::OAuthCredential {
            doc_id: None,
            credential_id: account.credential_id,
            node_did: account.node_did,
            provider: account.provider,
            access_token: account.access_token,
            refresh_token: String::new(),
            id_token: None,
            account_id: account.account_id,
            chatgpt_plan_type: None,
            is_fedramp: account.is_fedramp,
            access_token_expires_at: account.access_token_expires_at,
            last_refresh: None,
            enabled: true,
            account_ref: None,
            connected_at: None,
            provider_account_key: account.provider_account_key,
            label: None,
            dpop_key: None,
            dpop_nonce: None,
        });
    }
    let (bearer, mut credential) = crate::auth::http::bootstrap_oauth_client_typed(
        context.node.clone(),
        context.node_did,
        provider,
        oauth_refresh_kind(backend.provider_kind),
        oauth_product(backend.provider_kind),
        crate::auth::credential::account_pick(&backend.auth)
            .unwrap_or(crate::auth::credential::AccountPick::Reference(None)),
    )
    .await
    .map_err(|source| OAuthProbeError {
        context: format!(
            "resolving OAuth credential for backend {} provider {provider}",
            backend.backend_id
        ),
        source,
    })?;
    credential.access_token =
        bearer
            .current_bearer_typed()
            .await
            .map_err(|source| OAuthProbeError {
                context: format!(
                    "resolving current bearer for backend {} provider {provider}",
                    backend.backend_id
                ),
                source,
            })?;
    tracing::debug!(
        backend_id = %backend.backend_id,
        provider,
        "oauth credential probe ok: bearer current through the credential owner"
    );
    Ok(credential)
}

pub(crate) fn oauth_refresh_kind(
    kind: crate::backends::provider::BackendProviderKind,
) -> OAuthRefreshKind {
    match kind {
        crate::backends::provider::BackendProviderKind::ChatGptCodex => OAuthRefreshKind::ChatGpt,
        crate::backends::provider::BackendProviderKind::XaiGrokOAuth => OAuthRefreshKind::Xai,
        crate::backends::provider::BackendProviderKind::GoogleAiUltra => {
            OAuthRefreshKind::GoogleAiUltra
        }
        crate::backends::provider::BackendProviderKind::ClaudeCliSubscription => {
            OAuthRefreshKind::Claude
        }
        crate::backends::provider::BackendProviderKind::ClaudeGateway => OAuthRefreshKind::Gateway,
        _ => unreachable!("only agent-scoped OAuth kinds reach OAuth probing"),
    }
}

pub(crate) fn oauth_product(
    kind: crate::backends::provider::BackendProviderKind,
) -> crate::auth::credential::OAuthProduct {
    match kind {
        crate::backends::provider::BackendProviderKind::ChatGptCodex => {
            crate::auth::credential::CHATGPT_OAUTH_PRODUCT
        }
        crate::backends::provider::BackendProviderKind::XaiGrokOAuth => {
            crate::auth::credential::XAI_OAUTH_PRODUCT
        }
        crate::backends::provider::BackendProviderKind::GoogleAiUltra => {
            crate::auth::google_refresh::GOOGLE_AI_ULTRA_OAUTH_PRODUCT
        }
        crate::backends::provider::BackendProviderKind::ClaudeCliSubscription => {
            crate::auth::claude::CLAUDE_OAUTH_PRODUCT
        }
        crate::backends::provider::BackendProviderKind::ClaudeGateway => {
            crate::claude_gateway_login::CLAUDE_GATEWAY_PRODUCT
        }
        _ => unreachable!("only agent-scoped OAuth kinds reach OAuth probing"),
    }
}
