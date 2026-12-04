use std::future::Future;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use vera_embedded::{
    AdministrativeCommand, AdministrativeRequest, DeviceChange, SignedAdministrativeRequest,
};

use super::super::{device_state, device_sync, prepare_device_change, sign_device_change};
use super::{
    embedded_vera, membership_changes, recorded_deployment, DeviceList, DocumentAcpError, HomeDesk,
    Result,
};
use crate::config_client::{transport_sentinel, ConfigAccess, RequestBoundAudience};
use crate::schema::catalog::SharedTransportHome;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceRemovalProposal {
    group: String,
    device: identity::Did,
    device_key: String,
    node_document: String,
    request: Option<AdministrativeRequest>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceRemovalApproval {
    group: String,
    device: identity::Did,
    device_key: String,
    node_document: String,
    signed: Option<SignedAdministrativeRequest>,
    grants: [String; 3],
}

impl DeviceRemovalProposal {
    pub async fn approve(
        self,
        owner: &ConfigAccess,
        group: &str,
        device: &identity::Did,
        bound: &RequestBoundAudience,
    ) -> Result<DeviceRemovalApproval> {
        let signer = owner.client_signer().map_err(grants_error)?;
        let account = identity::Did::new(signer.did()).map_err(grants_error)?;
        if self.group != group || &self.device != device {
            return Err(DocumentAcpError::DeviceApprovalMismatch);
        }
        let signed = match self.request {
            Some(request) => {
                let genesis = bound
                    .audience
                    .genesis_id
                    .as_deref()
                    .and_then(|value| value.strip_prefix("0x"))
                    .and_then(|value| hex::decode(value).ok())
                    .and_then(|bytes| <[u8; 32]>::try_from(bytes).ok())
                    .ok_or(DocumentAcpError::DeviceApprovalMismatch)?;
                let change = DeviceChange::Remove(embedded_vera::device_key(&self.device_key)?);
                Some(sign_device_change(owner, &account, genesis, &change, &request).await?)
            }
            None => None,
        };
        let grants = transport_sentinel::sign_device_grant_revocation(
            &account,
            group,
            &self.node_document,
            device,
            &signer,
            bound,
        )
        .map_err(grants_error)?;
        Ok(DeviceRemovalApproval {
            group: self.group,
            device: self.device,
            device_key: self.device_key,
            node_document: self.node_document,
            signed,
            grants,
        })
    }
}

impl HomeDesk {
    pub async fn prepare_removal(
        &self,
        caller: &identity::Did,
        device: &identity::Did,
    ) -> Result<Option<DeviceRemovalProposal>> {
        let Some((scope, device_key, node_document)) = self.removal_target(caller, device)? else {
            return Ok(None);
        };
        let node = self.node()?;
        let change = DeviceChange::Remove(embedded_vera::device_key(&device_key)?);
        let request = prepare_device_change(&self.data, &node, change)
            .await?
            .map(|prepared| prepared.request().clone());
        Ok(Some(DeviceRemovalProposal {
            group: scope.group,
            device: device.clone(),
            device_key,
            node_document,
            request,
        }))
    }

    /// Keep the roster entry until the device's Vera key, transport grants,
    /// and enrollment authorization have all been withdrawn.
    pub async fn remove_with_approval<F, Fut, T>(
        self: Arc<Self>,
        caller: identity::Did,
        approval: DeviceRemovalApproval,
        withdraw_enrollment: F,
    ) -> Result<Option<T>>
    where
        F: FnOnce(identity::Did) -> Fut + Send + 'static,
        Fut: Future<Output = anyhow::Result<T>> + Send + 'static,
        T: Send + 'static,
    {
        tokio::spawn(async move {
            let _switching = self.switching.lock().await;
            let node = self.node()?;
            let changes = membership_changes(&node);
            let _changing = changes.0.lock().await;
            let (scope, key, document) = match self.removal_target(&caller, &approval.device)? {
                Some(target) => target,
                None if self.pairing_data(&caller)?.1 == approval.group => return Ok(None),
                None => return Err(DocumentAcpError::DeviceApprovalMismatch),
            };
            if (scope.group.as_str(), key.as_str(), document.as_str())
                != (
                    approval.group.as_str(),
                    approval.device_key.as_str(),
                    approval.node_document.as_str(),
                )
            {
                return Err(DocumentAcpError::DeviceApprovalMismatch);
            }
            let hosted = node.embedded_vera().ok_or(DocumentAcpError::Unavailable)?;
            if !hosted.is_active().await {
                return Err(DocumentAcpError::NotActive);
            }
            let public = embedded_vera::device_key(&key)?;
            match approval.signed {
                Some(signed) => {
                    if signed.request.command
                        != AdministrativeCommand::RemoveDevice(device_state::key_bytes(&public)?)
                    {
                        return Err(DocumentAcpError::DeviceApprovalMismatch);
                    }
                    let prepared = device_state::PreparedDeviceChange::recorded(
                        caller,
                        signed.request.clone(),
                    );
                    device_state::apply_change(hosted, &prepared, &signed)
                        .await
                        .map_err(|error| error.error)?;
                }
                None => {
                    let change = DeviceChange::Remove(public);
                    if prepare_device_change(&self.data, &node, change)
                        .await?
                        .is_some()
                    {
                        return Err(DocumentAcpError::DeviceApprovalMismatch);
                    }
                }
            }
            transport_sentinel::apply_device_grant_revocation(
                &node,
                &scope,
                &document,
                &approval.device,
                approval.grants,
            )
            .await
            .map_err(grants_error)?;
            let enrollment = withdraw_enrollment(approval.device)
                .await
                .map_err(|error| {
                    DocumentAcpError::DeviceEnrollmentNotRevoked(error.into_boxed_dyn_error())
                })?;
            let own = node
                .node_identity_did()
                .ok_or(DocumentAcpError::Unavailable)?;
            device_sync::withdraw(&self.data, own, &key, |devices| {
                node.set_embedded_vera_devices(devices)
            })
            .await?;
            Ok(Some(enrollment))
        })
        .await
        .map_err(|error| DocumentAcpError::DevicesNotChanged(Box::new(error)))?
    }

    fn removal_target(
        &self,
        caller: &identity::Did,
        target: &identity::Did,
    ) -> Result<Option<(SharedTransportHome, String, String)>> {
        self.pairing_data(caller)?;
        let scope = recorded_deployment(&self.data)?
            .and_then(|deployment| deployment.transport)
            .ok_or(DocumentAcpError::TransportGrantsAwaitProvider)?;
        let devices = DeviceList::of(&self.data).read()?;
        let mut matches = devices
            .into_iter()
            .filter(|device| device.node == target.as_str());
        let Some(device) = matches.next() else {
            return Ok(None);
        };
        if matches.next().is_some() {
            return Err(DocumentAcpError::DevicesDamaged);
        }
        if device.key == self.own_key() {
            return Err(DocumentAcpError::RemoveActiveDevice);
        }
        let document = device
            .node_document
            .ok_or(DocumentAcpError::TransportGrantsAwaitProvider)?;
        Ok(Some((scope, device.key, document)))
    }
}

fn grants_error(error: impl std::error::Error + Send + Sync + 'static) -> DocumentAcpError {
    DocumentAcpError::DeviceGrantsNotRevoked(Box::new(error))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local::document_acp::{
        change_device, device_state::tests::transport_grants, node_delegation_audience,
        node_provider_time, pairing::tests::Paired, recorded_devices,
    };

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_account_can_finish_device_removal_after_vera_has_applied_it() -> anyhow::Result<()>
    {
        let paired = Paired::start().await?;
        let account = paired.account()?;
        let backup = identity::Did::new(paired.backup_home.identity.did())?;
        let key = paired.key_of(&paired.backup_home)?;
        let scope = recorded_deployment(&paired.backup_home.data)?
            .and_then(|deployment| deployment.transport)
            .expect("the backup is bound to the account's device group");
        let desk = Arc::new(
            HomeDesk::open(&paired.active_home.data, &paired.active_home.key)?
                .expect("the active home has a device desk"),
        );
        desk.attach(&paired.active);
        assert!(matches!(
            desk.prepare_removal(&backup, &backup).await,
            Err(DocumentAcpError::MoveNeedsAccount)
        ));
        let active = identity::Did::new(paired.active_home.identity.did())?;
        assert!(matches!(
            desk.prepare_removal(&account, &active).await,
            Err(DocumentAcpError::RemoveActiveDevice)
        ));

        let proposal = desk.prepare_removal(&account, &backup).await?.unwrap();
        assert!(proposal.request.is_some());
        let bound = || RequestBoundAudience {
            audience: node_delegation_audience(&paired.active).unwrap(),
            issued_at: node_provider_time(&paired.active).unwrap(),
        };
        let mut approval = proposal
            .approve(&paired.owner, &scope.group, &backup, &bound())
            .await?;
        approval.signed = None;
        assert!(matches!(
            desk.clone()
                .remove_with_approval(account.clone(), approval, |_| async { Ok(()) })
                .await,
            Err(DocumentAcpError::DeviceApprovalMismatch)
        ));
        assert_eq!(
            transport_grants(&paired.active, &scope, &backup).await?,
            [true; 3]
        );

        change_device(
            &paired.active_home.data,
            &paired.active,
            &paired.owner,
            DeviceChange::Remove(embedded_vera::device_key(&key)?),
        )
        .await?;
        let proposal = desk.prepare_removal(&account, &backup).await?.unwrap();
        assert!(proposal.request.is_none());
        let approval = proposal
            .approve(&paired.owner, &scope.group, &backup, &bound())
            .await?;
        let wire = serde_json::to_vec(&approval)?;
        let refused: Result<Option<()>> = desk
            .clone()
            .remove_with_approval(account.clone(), serde_json::from_slice(&wire)?, |_| async {
                anyhow::bail!("enrollment service unavailable");
            })
            .await;
        assert!(matches!(
            refused,
            Err(DocumentAcpError::DeviceEnrollmentNotRevoked(_))
        ));
        assert_eq!(
            transport_grants(&paired.active, &scope, &backup).await?,
            [false; 3]
        );
        assert!(recorded_devices(&paired.active_home.data)?
            .iter()
            .any(|device| device.key == key));
        desk.clone()
            .remove_with_approval(account.clone(), serde_json::from_slice(&wire)?, |_| async {
                Ok(())
            })
            .await?;
        assert_eq!(
            transport_grants(&paired.active, &scope, &backup).await?,
            [false; 3]
        );
        assert!(recorded_devices(&paired.active_home.data)?
            .iter()
            .all(|device| device.key != key));
        desk.clone()
            .remove_with_approval(account.clone(), serde_json::from_slice(&wire)?, |_| async {
                Ok(())
            })
            .await?;
        assert!(desk.prepare_removal(&account, &backup).await?.is_none());
        paired.stop().await
    }
}
