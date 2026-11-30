use super::{graphql, graphql_api_base, ConfigAccess, ConfigClientError};
use crate::node_scope::ContextCalls as _;

impl ConfigAccess {
    /// Registers `policy`, the text of a DefraDB document access policy, with
    /// this access's actor as its creator, and returns its ID.
    ///
    /// External premise (pinned DefraDB `add_dac_policy_as`): the actor needs
    /// the `add-dac-policy` node permission, and a local ACP names each
    /// registration by the next policy counter, so the same text registered
    /// twice is two policies.
    pub async fn add_document_policy(&self, policy: &str) -> Result<String, ConfigClientError> {
        match self {
            Self::Local(local) => {
                local.require_actor_signer()?;
                let context = local.request_context();
                let policy = policy.to_owned();
                local
                    .run_owned(move |node| async move {
                        Ok::<_, ConfigClientError>(node.add_dac_policy_as(&context, &policy).await?)
                    })
                    .await
            }
            Self::Graphql(endpoint) => {
                #[derive(serde::Deserialize)]
                struct Added {
                    #[serde(rename = "PolicyID")]
                    policy_id: String,
                }
                let url = format!("{}/acp/document/policy", graphql_api_base(endpoint.url())?);
                let client = graphql::http_client().await?;
                let response = endpoint
                    .send_resolving(|endpoint| {
                        endpoint.authorize(client.post(&url).body(policy.to_owned()))
                    })
                    .await??;
                let status = response.status();
                if !status.is_success() {
                    return Err(ConfigClientError::HttpOperationStatus {
                        operation: "add document policy",
                        status,
                    });
                }
                Ok(response.json::<Added>().await?.policy_id)
            }
        }
    }

    /// Whether `policy_id` is currently registered on this home's document ACP.
    pub async fn has_document_policy(&self, policy_id: &str) -> Result<bool, ConfigClientError> {
        match self {
            Self::Local(local) => {
                let context = local.request_context();
                let policy_id = policy_id.to_owned();
                local
                    .run_owned(move |node| async move {
                        Ok::<_, ConfigClientError>(
                            node.get_dac_policy_as(&context, &policy_id)
                                .await?
                                .is_some(),
                        )
                    })
                    .await
            }
            Self::Graphql(endpoint) => {
                let base = graphql_api_base(endpoint.url())?;
                let client = graphql::http_client().await?;
                let url = format!("{base}/acp/policy/{policy_id}");
                let response = endpoint
                    .send_resolving(|endpoint| endpoint.authorize(client.get(&url)))
                    .await??;
                let status = response.status();
                if status.is_success() {
                    return Ok(true);
                }
                if status == reqwest::StatusCode::NOT_FOUND {
                    return Ok(false);
                }
                Err(ConfigClientError::HttpOperationStatus {
                    operation: "check document policy",
                    status,
                })
            }
        }
    }

    /// The creator DID used for deterministic Vera policy ID prediction on this access.
    pub fn policy_creator_did(&self, owner: Option<&str>) -> Option<String> {
        if let Some(owner) = owner {
            return Some(owner.to_owned());
        }
        if let Self::Local(local) = self {
            if let Some(node_did) = local.node().node_identity_did() {
                return Some(node_did.to_owned());
            }
        }
        self.actor_did()
    }

    /// Predicts the deterministic policy ID that [`Self::ensure_document_policy`]
    /// will register for `policy` on this home's active `DocumentAcp` provider.
    pub async fn predict_document_policy_id(
        &self,
        policy: &crate::identity::ApplicationPolicy,
        owner: Option<&str>,
    ) -> Result<String, ConfigClientError> {
        let provider = self.home_provider().await?;
        let creator = self.policy_creator_did(owner);
        Ok(policy.deterministic_policy_id_for(provider, creator.as_deref())?)
    }

    /// Registers `policy` deterministically and idempotently on this home's active
    /// `DocumentAcp` provider:
    /// - Local ACP (`ConfigAccess::Local`): counter 0 (`add_dac_policy_with_counter_as(..., 0)`).
    /// - Vera ACP (`Local` or HTTP): deterministic `PolicyNonce` derived from canonical YAML
    ///   (`add_dac_policy_with_nonce_as` / `POST /acp/document/policy?nonce=...`), adopting an
    ///   identical existing policy cleanly.
    /// - Local ACP over HTTP (`ConfigAccess::Graphql`): reuses the policy if already registered
    ///   at counter 0 (`GET /acp/policy/{expected_id}`), and otherwise fails closed rather than
    ///   minting a non-deterministic counter-incremented policy ID.
    pub async fn ensure_document_policy(&self, policy: &str) -> Result<String, ConfigClientError> {
        match self {
            Self::Local(local) => {
                local.require_actor_signer()?;
                let context = local.request_context();
                let policy = policy.to_owned();
                local
                    .run_owned(move |node| async move {
                        match crate::local::document_acp::provider_of(&node) {
                            crate::local::document_acp::DocumentAcp::Local => {
                                Ok::<_, ConfigClientError>(
                                    node.add_dac_policy_with_counter_as(&context, &policy, 0)
                                        .await?,
                                )
                            }
                            crate::local::document_acp::DocumentAcp::Vera => {
                                let nonce =
                                    crate::identity::ApplicationPolicy::deterministic_policy_nonce(
                                        &policy,
                                    );
                                Ok::<_, ConfigClientError>(
                                    node.add_dac_policy_with_nonce_as(&context, &policy, nonce)
                                        .await?,
                                )
                            }
                        }
                    })
                    .await
            }
            Self::Graphql(endpoint) => {
                let base = graphql_api_base(endpoint.url())?;
                let client = graphql::http_client().await?;
                match endpoint.home_provider().await? {
                    crate::local::document_acp::DocumentAcp::Vera => {
                        #[derive(serde::Deserialize)]
                        struct Added {
                            #[serde(rename = "PolicyID")]
                            policy_id: String,
                        }
                        let nonce =
                            crate::identity::ApplicationPolicy::deterministic_policy_nonce(policy);
                        let url =
                            format!("{base}/acp/document/policy?nonce={}", hex::encode(nonce.0));
                        let response = endpoint
                            .send_resolving(|endpoint| {
                                endpoint.authorize(client.post(&url).body(policy.to_owned()))
                            })
                            .await??;
                        let status = response.status();
                        if !status.is_success() {
                            return Err(ConfigClientError::HttpOperationStatus {
                                operation: "ensure document policy",
                                status,
                            });
                        }
                        Ok(response.json::<Added>().await?.policy_id)
                    }
                    crate::local::document_acp::DocumentAcp::Local => {
                        let expected_id =
                            crate::identity::ApplicationPolicy::deterministic_local_policy_id_from_yaml(
                                policy,
                            )?;
                        if self.has_document_policy(&expected_id).await? {
                            return Ok(expected_id);
                        }
                        Err(ConfigClientError::DeterministicPolicyUnsupportedOverHttp {
                            policy_id: expected_id,
                        })
                    }
                }
            }
        }
    }
}
