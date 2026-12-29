#[cfg(feature = "embedded-node")]
use gents_protocol::schemas::BuiltInPolicy;
use gents_protocol::schemas::{ACCOUNT_DEVICE_GROUP, ACCOUNT_DEVICE_GROUP_NAME};
use identity::Did;

#[cfg(feature = "embedded-node")]
use super::assignments::AssignmentReadError;
use super::{ConfigAccess, ConfigClientError};
use crate::acp_telemetry::AcpOpTimer;

/// What an account grants a shared home's device on the Node it runs, and
/// withdraws with the device: publishing the Node's transport, filing its
/// Tenants and reading its documents.
pub const DEVICE_NODE_RELATIONS: [&str; 3] =
    ["transport_publisher", "tenant_creator", "runtime_reader"];

#[derive(Debug, thiserror::Error)]
pub enum AccountSigningError {
    #[error("the account signer is unavailable")]
    MissingSigner,
    #[error("the signer does not own this home")]
    WrongSigner,
    #[error(fmt = gents_protocol::error_chain::held)]
    Client(#[from] ConfigClientError),
}

#[cfg(feature = "embedded-node")]
#[derive(Debug, thiserror::Error)]
pub enum DeviceGroupReadError {
    #[error(transparent)]
    Assignments(#[from] AssignmentReadError),
    #[error("device group discovery requires an authenticated device")]
    MissingIdentity,
    #[error("the account has assigned this device to multiple groups")]
    Ambiguous,
}

#[derive(Clone, Copy)]
enum MembershipChange {
    Admit,
    Remove,
    RecoverPairing,
}

fn publisher_input(device: &Did) -> serde_json::Value {
    serde_json::json!({"node_did": device.as_str(), "enabled": true})
}

fn publisher_schema() -> Result<schema::CollectionVersion, ConfigClientError> {
    use gents_protocol::schemas::{HomePolicyIds, NODE, NODE_NAME};
    super::client_signed_agent::signing_schema(
        NODE,
        NODE_NAME,
        HomePolicyIds::embedded_vera_transport_v2(),
    )
}

/// Verify the original Node registration independently of the live publisher
/// permission, which an account can delegate to several devices.
pub fn verified_publisher_node(
    evidence: serde_json::Value,
    device: &Did,
    account: &Did,
) -> Result<String, ConfigClientError> {
    let graph = db::block::builder::VerifiedClientCreate::verify(
        &storage::Crdts::default(),
        &publisher_schema()?,
        &publisher_input(device),
        serde_json::from_value(evidence)?,
    )
    .map_err(|source| ConfigClientError::ClientAgentGraph(Box::new(source)))?;
    if graph.signer_did() != account.as_str() {
        return Err(ConfigClientError::SharedDeviceAdmission);
    }
    Ok(graph.doc_id().to_owned())
}

impl ConfigAccess {
    /// Discover the device's group from a certified membership grant by the
    /// configured account. An empty assignment set means the device is unadmitted.
    #[cfg(feature = "embedded-node")]
    pub async fn assigned_device_group(
        &self,
        account: &Did,
    ) -> Result<Option<String>, DeviceGroupReadError> {
        let node = self.local_node().ok_or(AssignmentReadError::Unsupported)?;
        let timer = AcpOpTimer::start("verify_device_group");
        let subject = match self.actor_did() {
            Some(subject) => subject,
            None => {
                timer.finish_for_node(node, ACCOUNT_DEVICE_GROUP_NAME, "member", false);
                return Err(DeviceGroupReadError::MissingIdentity);
            }
        };
        let assignments = self
            .certified_assignments(defra_node::AssignmentQuery {
                policy: crate::local::document_acp::node_policy_ids(node)
                    .id(BuiltInPolicy::Household)
                    .to_owned(),
                resource: "device_groups".into(),
                relation: "member".into(),
                subject,
                issuer: account.to_string(),
                not_before: None,
            })
            .await;
        let assignments = match assignments {
            Ok(assignments) => assignments,
            Err(error) => {
                timer.finish_for_node(node, ACCOUNT_DEVICE_GROUP_NAME, "member", false);
                return Err(error.into());
            }
        };
        let mut groups = assignments.object_ids.into_iter();
        let group = groups.next();
        if groups.next().is_some() {
            timer.finish_for_node(node, ACCOUNT_DEVICE_GROUP_NAME, "member", false);
            return Err(DeviceGroupReadError::Ambiguous);
        }
        timer.finish_for_node(node, ACCOUNT_DEVICE_GROUP_NAME, "member", true);
        Ok(group)
    }

    /// Whether this access signs as `account` with the account's own key,
    /// which registering and admitting another device needs.
    pub fn signs_as_account(&self, account: &Did) -> bool {
        self.require_account_signer(account).is_ok()
    }

    pub(crate) fn require_account_signer(&self, account: &Did) -> Result<(), AccountSigningError> {
        let Self::Graphql(endpoint) = self else {
            return Err(AccountSigningError::MissingSigner);
        };
        match endpoint.held_client_signing_capability() {
            Ok(key) if key.did() == account.as_str() => Ok(()),
            Ok(_) | Err(ConfigClientError::ClientSignerMismatch) => {
                Err(AccountSigningError::WrongSigner)
            }
            Err(ConfigClientError::ClientAgentSignerRequired) => {
                Err(AccountSigningError::MissingSigner)
            }
            Err(error) => Err(error.into()),
        }
    }

    /// The account key's signature of `message`, made by the account's own
    /// client: an approval the account gives as its deployment's operator.
    pub async fn sign_as_account(
        &self,
        account: &Did,
        message: &[u8],
    ) -> Result<Vec<u8>, ConfigClientError> {
        let Self::Graphql(endpoint) = self else {
            return Err(ConfigClientError::ClientAgentTransportRequired);
        };
        let signer = endpoint.held_client_signing_capability()?;
        if signer.did() != account.as_str() {
            return Err(ConfigClientError::ClientSignerMismatch);
        }
        signer.sign(message.to_vec()).await
    }

    pub async fn device_registration_evidence(
        &self,
        device: &Did,
        node: &str,
    ) -> Result<serde_json::Value, ConfigClientError> {
        let Self::Graphql(endpoint) = self else {
            return Err(ConfigClientError::ClientAgentTransportRequired);
        };
        let signer = endpoint.held_client_signing_capability()?.clone();
        registration_evidence(signer, device, node).await
    }

    /// Whether `device` holds every relation
    /// [`set_shared_device_membership`](Self::set_shared_device_membership)
    /// writes, or none of them; `None` when it holds only some.
    pub async fn holds_shared_device_membership(
        &self,
        group: &str,
        device: &Did,
    ) -> Result<Option<bool>, ConfigClientError> {
        use gents_protocol::schemas::NODE_NAME;

        let response = self
            .execute_with_variables(
                "query($did: String!) { Node(filter: {node_did: {_eq: $did}}, limit: 2) { _docID } }",
                &serde_json::json!({"did": device.as_str()}),
            )
            .await?;
        let rows = response["data"][NODE_NAME]
            .as_array()
            .ok_or(ConfigClientError::SharedDeviceAdmission)?;
        let mut held = vec![
            self.observe_actor_relationship(ACCOUNT_DEVICE_GROUP_NAME, group, "member", device)
                .await?,
        ];
        match rows.as_slice() {
            [] => held.push(false),
            [row] => {
                let node = row["_docID"]
                    .as_str()
                    .ok_or(ConfigClientError::SharedDeviceAdmission)?;
                for relation in DEVICE_NODE_RELATIONS {
                    held.push(
                        self.observe_actor_relationship(NODE_NAME, node, relation, device)
                            .await?,
                    );
                }
            }
            _ => return Err(ConfigClientError::SharedDeviceAdmission),
        }
        Ok(held
            .iter()
            .all(|other| *other == held[0])
            .then_some(held[0]))
    }

    /// Update the publisher grant on this device's Node together with its group
    /// membership. Only the account holding both objects may enroll the device.
    pub async fn set_shared_device_membership(
        &self,
        group: &str,
        device: &Did,
        admit: bool,
    ) -> Result<String, ConfigClientError> {
        let change = if admit {
            MembershipChange::Admit
        } else {
            MembershipChange::Remove
        };
        self.change_shared_device_membership(group, device, change)
            .await?
            .ok_or(ConfigClientError::SharedDeviceAdmission)
    }

    /// An interrupted admission may have journaled its intent before creating a Node.
    pub async fn revoke_pairing_membership(
        &self,
        group: &str,
        device: &Did,
    ) -> Result<Option<String>, ConfigClientError> {
        self.change_shared_device_membership(group, device, MembershipChange::RecoverPairing)
            .await
    }

    async fn change_shared_device_membership(
        &self,
        group: &str,
        device: &Did,
        change: MembershipChange,
    ) -> Result<Option<String>, ConfigClientError> {
        use gents_protocol::schemas::{HomePolicyIds, NODE, NODE_NAME};

        let admit = matches!(change, MembershipChange::Admit);
        let timer = AcpOpTimer::start(if admit {
            "admit_device"
        } else {
            "remove_device"
        });
        if !matches!(self, ConfigAccess::Graphql(_)) || device.is_wildcard() {
            timer.finish_for_access(self, ACCOUNT_DEVICE_GROUP_NAME, "member", false);
            return Err(ConfigClientError::SharedDeviceAdmission);
        }
        let policy_ok = match self.home_policy_ids().await {
            Ok(ids) => ids == HomePolicyIds::embedded_vera_transport_v2(),
            Err(error) => {
                timer.finish_for_access(self, ACCOUNT_DEVICE_GROUP_NAME, "member", false);
                return Err(error);
            }
        };
        if !policy_ok {
            timer.finish_for_access(self, ACCOUNT_DEVICE_GROUP_NAME, "member", false);
            return Err(ConfigClientError::SharedDeviceAdmission);
        }
        let result = self.transact_write("config.shared_device_membership", |txn| {
            Box::pin(async move {
                let account = txn.actor_did().ok_or(ConfigClientError::SharedDeviceAdmission)?;
                let owned_by_account = |owners: &[query::owners::DocumentOwnerObservation], id: &str| {
                    matches!(owners, [entry] if entry.doc_id == id && entry.visible && entry.owner.as_ref().map(Did::as_str) == Some(account))
                };
                if !owned_by_account(&txn.document_owners(ACCOUNT_DEVICE_GROUP_NAME, &[group.to_owned()]).await?, group) {
                    return Err(ConfigClientError::SharedDeviceAdmission);
                }
                let response = txn.execute_with_variables(
                    "query($did: String!) { Node(filter: {node_did: {_eq: $did}}, limit: 2) { _docID } }",
                    &serde_json::json!({"did": device.as_str()}),
                ).await?;
                let rows = response["data"][NODE_NAME].as_array().ok_or(ConfigClientError::SharedDeviceAdmission)?;
                let node = match rows.as_slice() {
                    [row] => {
                        let id = row["_docID"].as_str().ok_or(ConfigClientError::SharedDeviceAdmission)?.to_owned();
                        if !owned_by_account(&txn.document_owners(NODE_NAME, std::slice::from_ref(&id)).await?, &id) {
                            return Err(ConfigClientError::SharedDeviceAdmission);
                        }
                        id
                    }
                    [] if admit => {
                        let created = txn.execute_client_signed_create(
                            "mutation($input: NodeMutationInputArg!) { create_Node(input: $input) { _docID } }",
                            &serde_json::json!({"input":publisher_input(device)}), NODE,
                        ).await?;
                        crate::graphql::created_doc_id(&created, NODE_NAME)?
                    }
                    [] if matches!(change, MembershipChange::RecoverPairing) => {
                        txn.delete_actor_relationship(ACCOUNT_DEVICE_GROUP_NAME, group, "member", device).await?;
                        return Ok(None);
                    }
                    _ => return Err(ConfigClientError::SharedDeviceAdmission),
                };
                if admit {
                    for relation in DEVICE_NODE_RELATIONS {
                        txn.add_actor_relationship(NODE_NAME, &node, relation, device).await?;
                    }
                    txn.add_actor_relationship(ACCOUNT_DEVICE_GROUP_NAME, group, "member", device).await?;
                } else {
                    txn.delete_actor_relationship(ACCOUNT_DEVICE_GROUP_NAME, group, "member", device).await?;
                    for relation in DEVICE_NODE_RELATIONS {
                        txn.delete_actor_relationship(NODE_NAME, &node, relation, device).await?;
                    }
                }
                Ok(Some(node))
            })
        }).await;
        timer.finish_for_access(self, ACCOUNT_DEVICE_GROUP_NAME, "member", result.is_ok());
        result
    }

    /// Create the account's group as its authenticated owner and admit the
    /// first device. Keep the returned document ID when joining other devices.
    /// An account DID in a document field identifies no authority on its own.
    /// Subsequent admissions and revocations use the account's signed
    /// `add_actor_relationship` and `delete_actor_relationship` on `member`.
    pub async fn create_device_group(
        &self,
        account: &Did,
        first_device: &Did,
    ) -> Result<String, ConfigClientError> {
        let timer = AcpOpTimer::start("create_device_group");
        if self.actor_did().as_deref() != Some(account.as_str()) {
            timer.finish_for_access(self, ACCOUNT_DEVICE_GROUP_NAME, "member", false);
            return Err(ConfigClientError::TransactionActorMismatch);
        }
        let result = self.transact_write("config.create_device_group", |txn| {
            Box::pin(async move {
                let response = txn.execute_client_signed_create(
                    "mutation($input: AccountDeviceGroupMutationInputArg!) { create_AccountDeviceGroup(input: $input) { _docID } }",
                    &serde_json::json!({ "input": { "account_did": account.as_str() } }),
                    ACCOUNT_DEVICE_GROUP,
                ).await?;
                let id = crate::graphql::created_doc_id(&response, ACCOUNT_DEVICE_GROUP_NAME)?;
                txn.add_actor_relationship(ACCOUNT_DEVICE_GROUP_NAME, &id, "member", first_device).await?;
                Ok(id)
            })
        }).await;
        timer.finish_for_access(self, ACCOUNT_DEVICE_GROUP_NAME, "member", result.is_ok());
        result
    }
}

/// The account-signed registration of `device`'s Node, by the account's
/// key `signer`, which must create the Node document `node`.
pub(crate) async fn registration_evidence(
    signer: super::ClientSigningCapability,
    device: &Did,
    node: &str,
) -> Result<serde_json::Value, ConfigClientError> {
    let input = publisher_input(device);
    let expected = node.to_owned();
    nuclei::task::spawn_blocking(move || {
        let graph = db::block::builder::ClientCreateSignatures::from_input(
            &storage::Crdts::default(),
            &publisher_schema()?,
            &input,
            &signer.config,
        )
        .map_err(|source| ConfigClientError::ClientAgentGraph(Box::new(source)))?;
        if graph.doc_id() != expected {
            return Err(ConfigClientError::SharedDeviceAdmission);
        }
        Ok(serde_json::to_value(graph.evidence())?)
    })
    .join()
    .await
    .map_err(|error| ConfigClientError::ClientAgentGraphJoin(error.to_string()))?
}

/// `account`'s signed registration of `device`'s Node and the Node
/// document it creates, as `device_registration_evidence` gives them.
#[cfg(all(any(test, feature = "test-fixtures"), feature = "vera"))]
pub fn signed_registration(
    account: &super::ClientSigningCapability,
    device: &Did,
) -> (serde_json::Value, String) {
    let signed = db::block::builder::ClientCreateSignatures::from_input(
        &storage::Crdts::default(),
        &publisher_schema().unwrap(),
        &publisher_input(device),
        &account.config,
    )
    .unwrap();
    (
        serde_json::to_value(signed.evidence()).unwrap(),
        signed.doc_id().to_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anonymous_access_has_no_account_signer() {
        let access = ConfigAccess::Graphql(super::super::GraphqlEndpoint::anonymous(
            "http://127.0.0.1:1/api/v0/graphql",
        ));
        assert!(matches!(
            access.require_account_signer(&Did::wildcard()),
            Err(AccountSigningError::MissingSigner)
        ));
    }

    #[nuclei::test]
    async fn set_shared_device_membership_rejects_wildcard_without_network_call() {
        let access = ConfigAccess::Graphql(super::super::GraphqlEndpoint::anonymous(
            "http://127.0.0.1:1/api/v0/graphql",
        ));
        let error = access
            .set_shared_device_membership("group-doc", &Did::wildcard(), true)
            .await
            .unwrap_err();
        assert!(matches!(error, ConfigClientError::SharedDeviceAdmission));
    }

    #[cfg(feature = "embedded-node")]
    #[test]
    fn publisher_registration_binds_the_device_and_the_account() {
        let signer = crate::test_support::config_signer();
        let other = crate::test_support::config_signer();
        let account = Did::new(signer.did()).unwrap();
        let device = Did::new(other.did()).unwrap();
        let signed = db::block::builder::ClientCreateSignatures::from_input(
            &storage::Crdts::default(),
            &publisher_schema().unwrap(),
            &publisher_input(&device),
            &signer.config,
        )
        .unwrap();
        let evidence = serde_json::to_value(signed.evidence()).unwrap();
        assert_eq!(
            verified_publisher_node(evidence.clone(), &device, &account).unwrap(),
            signed.doc_id()
        );
        assert!(verified_publisher_node(evidence.clone(), &account, &account).is_err());
        assert!(verified_publisher_node(evidence, &device, &device).is_err());
    }
}
