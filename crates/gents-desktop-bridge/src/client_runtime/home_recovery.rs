//! Recovering the shared home on this device with the account key this
//! desktop holds, once the device that ran the home is lost.

use super::ClientRuntime;

/// Why the home could not be recovered on this device.
#[derive(Debug, thiserror::Error)]
pub enum HomeRecoveryError {
    #[error("This build of Gents does not run homes shared between devices.")]
    Unsupported,
    #[error("Only the home on this device can be recovered here.")]
    NotLocal(#[source] super::writes::LocalHomeAccessError),
    #[error("This home is not shared with other devices.")]
    NotShared,
    #[error("The home's device list could not be read.")]
    Devices(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[cfg(feature = "vera")]
    #[error(fmt = gents_protocol::error_chain::held)]
    Recovery(#[from] gents_store::config_client::account_recovery::AccountRecoveryError),
}

impl ClientRuntime {
    /// Whether this device can take the shared home of `node_did` over: a
    /// build that runs shared homes, the home on this device, and this device
    /// listed in it as a backup.
    pub async fn home_recovery_available(&self, node_did: &str) -> bool {
        cfg!(feature = "vera")
            && self.own_device(node_did).await.is_ok_and(|device| {
                device.part == gents_store::local::document_acp::DevicePart::Backup
            })
    }

    /// Take the shared home over on this device with the account key, after
    /// checking that the device proposes this device's own key in the home
    /// the desktop's delegations already name.
    pub async fn recover_home_on_this_device(
        &self,
        node_did: &str,
    ) -> Result<(), HomeRecoveryError> {
        let (endpoint, own) = self.own_home(node_did).await?;
        recover(self, endpoint, own.key).await
    }

    async fn own_device(
        &self,
        node_did: &str,
    ) -> Result<gents_store::local::document_acp::HomeDevice, HomeRecoveryError> {
        Ok(self.own_home(node_did).await?.1)
    }

    /// The signed endpoint of the home of `node_did` on this device, and this
    /// device's entry in the home's device list.
    async fn own_home(
        &self,
        node_did: &str,
    ) -> Result<
        (
            gents_store::config_client::GraphqlEndpoint,
            gents_store::local::document_acp::HomeDevice,
        ),
        HomeRecoveryError,
    > {
        let records = self.directory.records();
        let home = records
            .iter()
            .find(|record| record.node_did == node_did)
            .and_then(|record| record.local_node_home.clone())
            .ok_or(HomeRecoveryError::NotLocal(
                super::writes::LocalHomeAccessError::NotLocal,
            ))?;
        let endpoint = self
            .local_home_operator_endpoint(node_did, std::path::Path::new(&home))
            .map_err(HomeRecoveryError::NotLocal)?;
        let data = gents_store::local::home::default_data_dir(std::path::Path::new(&home));
        let node = node_did.to_owned();
        let own = tokio::task::spawn_blocking(move || {
            gents_store::local::document_acp::recorded_devices(&data)
                .map(|devices| devices.into_iter().find(|device| device.node == node))
        })
        .await
        .map_err(|error| HomeRecoveryError::Devices(Box::new(error)))?
        .map_err(|error| HomeRecoveryError::Devices(Box::new(error)))?
        .ok_or(HomeRecoveryError::NotShared)?;
        Ok((endpoint, own))
    }
}

#[cfg(feature = "vera")]
async fn recover(
    runtime: &ClientRuntime,
    endpoint: gents_store::config_client::GraphqlEndpoint,
    own_key: String,
) -> Result<(), HomeRecoveryError> {
    endpoint
        .recover_home_with_account(
            runtime.paths(),
            &gents_store::config_client::account_recovery::RecoveryExpectation {
                genesis: None,
                holder: Some(own_key),
            },
        )
        .await?;
    Ok(())
}

#[cfg(not(feature = "vera"))]
async fn recover(
    _: &ClientRuntime,
    _: gents_store::config_client::GraphqlEndpoint,
    _: String,
) -> Result<(), HomeRecoveryError> {
    Err(HomeRecoveryError::Unsupported)
}
