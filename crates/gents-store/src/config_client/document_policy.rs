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
    /// On HTTP (`Self::Graphql`), never falls back to `self.actor_did()` because a
    /// User DID cannot match the home node's Vera policy creator.
    pub fn policy_creator_did(&self, owner: Option<&str>) -> Option<String> {
        if let Some(owner) = owner {
            return Some(owner.to_owned());
        }
        match self {
            Self::Local(local) => local.node().node_identity_did().map(str::to_owned),
            Self::Graphql(_) => None,
        }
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
    /// `DocumentAcp` provider. Delegates to [`Self::ensure_document_policy_for_owner`]
    /// with `owner = None`.
    pub async fn ensure_document_policy(&self, policy: &str) -> Result<String, ConfigClientError> {
        self.ensure_document_policy_for_owner(policy, None).await
    }

    /// Registers `policy` deterministically and idempotently on this home's active
    /// `DocumentAcp` provider:
    /// - Local ACP (`ConfigAccess::Local`): counter 0 (`add_dac_policy_with_counter_as(..., 0)`).
    /// - Vera ACP (`Local` or HTTP): predicts the node-created policy ID from the
    ///   deterministic `PolicyNonce` derived from canonical YAML, returns immediately if
    ///   already registered (`has_document_policy`), otherwise requires the caller to be the
    ///   home node's actor (matching DefraDB's Vera `dac.rs` nonce-creator boundary) and
    ///   registers with `Some(nonce)`.
    /// - Local ACP over HTTP (`ConfigAccess::Graphql`): reuses the policy if already registered
    ///   at counter 0 (`GET /acp/policy/{expected_id}`), and otherwise fails closed rather than
    ///   minting a non-deterministic counter-incremented policy ID.
    pub async fn ensure_document_policy_for_owner(
        &self,
        policy: &str,
        owner: Option<&str>,
    ) -> Result<String, ConfigClientError> {
        match self {
            Self::Local(local) => match crate::local::document_acp::provider_of(local.node()) {
                crate::local::document_acp::DocumentAcp::Local => {
                    local.require_actor_signer()?;
                    let context = local.request_context();
                    let policy = policy.to_owned();
                    local
                        .run_owned(move |node| async move {
                            Ok::<_, ConfigClientError>(
                                node.add_dac_policy_with_counter_as(&context, &policy, 0)
                                    .await?,
                            )
                        })
                        .await
                }
                crate::local::document_acp::DocumentAcp::Vera => {
                    let node_did = local
                        .node()
                        .node_identity_did()
                        .map(str::to_owned)
                        .ok_or(crate::identity::PolicyIdError::VeraCreatorRequired)?;
                    let nonce =
                        crate::identity::ApplicationPolicy::deterministic_policy_nonce(policy);
                    let expected_id = vera::vera_rs::predict_policy_id(policy, nonce, &node_did)
                        .map_err(|err| {
                            crate::identity::PolicyIdError::PredictVeraId(err.to_string())
                        })?;
                    if self.has_document_policy(&expected_id).await? {
                        return Ok(expected_id);
                    }
                    if self.actor_did().as_deref() != Some(node_did.as_str()) {
                        return Err(
                            ConfigClientError::DeterministicVeraPolicyRequiresNodeActor {
                                policy_id: expected_id,
                                node_did,
                            },
                        );
                    }
                    local.require_actor_signer()?;
                    let context = local.request_context();
                    let policy = policy.to_owned();
                    local
                        .run_owned(move |node| async move {
                            Ok::<_, ConfigClientError>(
                                node.add_dac_policy_with_nonce_as(&context, &policy, nonce)
                                    .await?,
                            )
                        })
                        .await
                }
            },
            Self::Graphql(endpoint) => {
                let base = graphql_api_base(endpoint.url())?;
                let client = graphql::http_client().await?;
                match endpoint.home_provider().await? {
                    crate::local::document_acp::DocumentAcp::Vera => {
                        let node_did = owner
                            .map(str::to_owned)
                            .or(self.transport_publisher_node().await?)
                            .ok_or(crate::identity::PolicyIdError::VeraCreatorRequired)?;
                        let nonce =
                            crate::identity::ApplicationPolicy::deterministic_policy_nonce(policy);
                        let expected_id = vera::vera_rs::predict_policy_id(
                            policy, nonce, &node_did,
                        )
                        .map_err(|err| {
                            crate::identity::PolicyIdError::PredictVeraId(err.to_string())
                        })?;
                        if self.has_document_policy(&expected_id).await? {
                            return Ok(expected_id);
                        }
                        if self.actor_did().as_deref() != Some(node_did.as_str()) {
                            return Err(
                                ConfigClientError::DeterministicVeraPolicyRequiresNodeActor {
                                    policy_id: expected_id,
                                    node_did,
                                },
                            );
                        }
                        #[derive(serde::Deserialize)]
                        struct Added {
                            #[serde(rename = "PolicyID")]
                            policy_id: String,
                        }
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

#[cfg(all(test, feature = "vera"))]
mod vera_policy_tests {
    use std::sync::Arc;

    use crate::config_client::{ConfigAccess, ConfigClientError};
    use crate::identity::{ApplicationPolicy, KeyIdentity, NodeIdentity, PolicyIdError};
    use crate::local::document_acp::{configure_fresh, DocumentAcp, VeraConnection};
    use crate::local::store_key::StoreKey;

    fn sample_policy(name: &str) -> ApplicationPolicy {
        serde_json::from_value(serde_json::json!({
            "name": name,
            "resources": [{
                "name": "note",
                "relations": [{ "name": "reader", "types": ["actor"] }],
                "permissions": [
                    { "name": "read", "relations": ["reader"] },
                    { "name": "update", "relations": [] },
                    { "name": "delete", "relations": [] }
                ]
            }]
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn embedded_vera_deterministic_policy_registration_and_actor_boundary(
    ) -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let node_key: Arc<dyn NodeIdentity> = Arc::new(KeyIdentity::load_or_create(
            dir.path().join("node.key"),
            None,
        )?);
        let user_key = KeyIdentity::load_or_create(dir.path().join("user.key"), None)?;

        let node = Arc::new(
            configure_fresh(
                defra_node::Node::builder().with_node_identity_did(node_key.did().to_owned()),
                dir.path(),
                &StoreKey::from_host(&[19; 32])?,
                DocumentAcp::Vera,
                &node_key,
                &VeraConnection::default(),
            )
            .await?
            .0
            .build()
            .await?,
        );

        let node_did = identity::Did::new(node_key.did())?;
        let user_did = identity::Did::new(user_key.did())?;
        let node_access = ConfigAccess::local_as(Arc::clone(&node), node_did.clone());
        let user_access = ConfigAccess::local_as(Arc::clone(&node), user_did.clone());

        // HTTP access without an explicit owner must never fall back to the User's actor DID.
        let http_user_access =
            ConfigAccess::graphql_as("http://127.0.0.1:1/api/v0/graphql", user_key.did());
        assert_eq!(http_user_access.policy_creator_did(None), None);
        assert_eq!(
            http_user_access.policy_creator_did(Some(node_key.did())),
            Some(node_key.did().to_owned())
        );

        let policy_a = sample_policy("VeraPackNotes");
        let yaml_a = policy_a.yaml();
        let predicted_a = node_access
            .predict_document_policy_id(&policy_a, None)
            .await?;
        assert_eq!(
            user_access
                .predict_document_policy_id(&policy_a, None)
                .await?,
            predicted_a,
            "local User access must still predict the home node's Vera policy ID"
        );

        // (d) User-actor fails closed cleanly when the policy is not yet registered.
        let err = user_access
            .ensure_document_policy(&yaml_a)
            .await
            .unwrap_err();
        assert!(
            matches!(
                err,
                ConfigClientError::DeterministicVeraPolicyRequiresNodeActor {
                    ref policy_id,
                    ref node_did,
                } if policy_id == &predicted_a && node_did == node_key.did()
            ),
            "expected DeterministicVeraPolicyRequiresNodeActor, got: {err:?}"
        );
        assert!(!node_access.has_document_policy(&predicted_a).await?);

        // (a) Node-actor first install registers the exact predicted Vera policy ID.
        let registered_a = node_access.ensure_document_policy(&yaml_a).await?;
        assert_eq!(registered_a, predicted_a);
        assert!(node_access.has_document_policy(&predicted_a).await?);

        // (b) Idempotent reinstall by node-actor returns the same predicted ID.
        let reinstalled_a = node_access.ensure_document_policy(&yaml_a).await?;
        assert_eq!(reinstalled_a, predicted_a);

        // (c) User-actor reuse succeeds idempotently once already registered.
        let reused_a = user_access.ensure_document_policy(&yaml_a).await?;
        assert_eq!(reused_a, predicted_a);

        // Unregistered second policy still fails closed for the User actor.
        let policy_b = sample_policy("VeraPackOther");
        let predicted_b = node_access
            .predict_document_policy_id(&policy_b, Some(node_key.did()))
            .await?;
        assert_ne!(predicted_a, predicted_b);
        assert!(matches!(
            user_access.ensure_document_policy(&policy_b.yaml()).await,
            Err(ConfigClientError::DeterministicVeraPolicyRequiresNodeActor { .. })
        ));
        assert!(matches!(
            policy_b.deterministic_policy_id_for(DocumentAcp::Vera, None),
            Err(PolicyIdError::VeraCreatorRequired)
        ));

        node.shutdown().await?;
        Ok(())
    }
}
