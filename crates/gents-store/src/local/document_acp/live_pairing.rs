//! Issue a backup admission against a running embedded Vera home.

use std::{net::SocketAddr, num::NonZeroU16, path::Path};

use anyhow::{ensure, Context as _};
use commonware_codec::Encode as _;
use serde::{Deserialize, Serialize};
pub use vera_embedded::DeviceTransportEnrollment;
use vera_embedded::{
    external_approval, AdministrationState, AdministrativeCommand, AdministrativeRequest, Block,
    BlockId, BlsSigner, ConsensusPublicKey, DeviceTransportEnrollmentContext,
    DeviceTransportEvidence, FinalityTrust, LightBlock, LightBlockError, Mldsa65EvidenceStore,
    Mldsa65LiveFinality, Mldsa65ScheduleAnchor, SignedAdministrativeRequest, VeraClient,
};
use vera_modules::vera::command_keys::CommandKeyChange;
use vera_node::{read_mldsa65_activation_pin, read_solo_public_genesis, SoloPublicGenesis};

use super::{
    device_transport::DeviceTransportKeys, node_dir, parse_rpc_url, recorded_deployment,
    VeraBackup, VeraConnection, VeraDeploymentAnchor, VeraFinalityCheckpoint,
};
use crate::identity::NodeIdentity;

const REQUEST_DOMAIN: &str = "gents-vera-device-join-v1";

mod incumbent;
pub use incumbent::{
    enroll_host, migrate_host_custody, recorded_host_admission, AuthenticatedHostAdmission,
    VeraHostAdmission,
};

/// A joining Node's authorization to admit its locally held Vera transport key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VeraJoinRequest {
    pub genesis_id: [u8; 32],
    pub node: identity::Did,
    pub device: [u8; 32],
    pub signature: Vec<u8>,
}

impl VeraJoinRequest {
    pub async fn stage(
        keys: &DeviceTransportKeys,
        genesis_id: [u8; 32],
        joining: &dyn NodeIdentity,
    ) -> anyhow::Result<Self> {
        let mut request = Self {
            genesis_id,
            node: identity::Did::new(joining.did())?,
            device: keys.stage_identity(&genesis_id)?,
            signature: Vec::new(),
        };
        request.signature = joining.sign(&request.signing_payload()).await?;
        Ok(request)
    }

    fn signing_payload(&self) -> Vec<u8> {
        let genesis = hex::encode(self.genesis_id);
        let device = hex::encode(self.device);
        gents_protocol::enrollment::canonical_domain_payload(
            REQUEST_DOMAIN,
            [genesis.as_str(), self.node.as_str(), device.as_str()],
        )
    }

    async fn verify_signature(&self, verifier: &dyn NodeIdentity) -> anyhow::Result<()> {
        ensure!(
            verifier
                .verify(self.node.as_str(), &self.signing_payload(), &self.signature)
                .await?,
            "the joining Node did not sign its Vera transport identity"
        );
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VeraJoinChallenge {
    pub anchor: VeraDeploymentAnchor,
    pub transport: DeviceTransportEnrollmentContext,
}

/// Addresses by which the joining device reaches the active host and listens locally.
pub struct VeraJoinRoute {
    pub active: SocketAddr,
    pub listen: SocketAddr,
    pub active_rpc: String,
}

pub struct LivePairingHost<'a> {
    genesis: SoloPublicGenesis,
    anchor: VeraDeploymentAnchor,
    client: VeraClient,
    finality: PairingFinality,
    proof_floor: u64,
    host: &'a dyn NodeIdentity,
    account: &'a dyn NodeIdentity,
}

pub(super) enum PairingFinality {
    Historical(ConsensusPublicKey),
    Transition(Mldsa65LiveFinality),
}

impl FinalityTrust for PairingFinality {
    fn finalized_block(&self, light: &LightBlock) -> Result<Block, LightBlockError> {
        match self {
            Self::Historical(key) => key.finalized_block(light),
            Self::Transition(trust) => trust.finalized_block(light),
        }
    }
}

pub(super) struct InstalledPairingHost {
    pub(super) genesis: SoloPublicGenesis,
    pub(super) anchor: VeraDeploymentAnchor,
    pub(super) port: NonZeroU16,
    pub(super) peer_port: Option<NonZeroU16>,
    pub(super) finality: PairingFinality,
}

impl InstalledPairingHost {
    pub(super) fn read(data: &Path) -> anyhow::Result<Self> {
        let deployment =
            recorded_deployment(data)?.context("the home has no recorded Vera deployment")?;
        let VeraConnection::Host {
            account: owner,
            port,
            peer_port,
            hybrid_transport: true,
            ..
        } = deployment.connection
        else {
            anyhow::bail!("device pairing requires an embedded Vera host with hybrid transport");
        };
        let scope = deployment
            .transport
            .context("the home has no shared device group")?;
        ensure!(
            owner == scope.account,
            "the recorded account does not own this Vera home"
        );
        ensure!(
            scope.host_node == scope.device_node,
            "the home is not the group host"
        );
        let directory = node_dir(data);
        let genesis = read_solo_public_genesis(&directory)?;
        let consensus_key = hex::encode(genesis.consensus_key.encode());
        ensure!(
            deployment.consensus_key == consensus_key,
            "the installed Vera genesis differs from the recorded deployment"
        );
        let (finality, finality_transition) = match read_mldsa65_activation_pin(&directory)? {
            Some(pin) => (
                PairingFinality::Transition(Mldsa65LiveFinality::from_local_pin(
                    Mldsa65ScheduleAnchor {
                        genesis: BlockId(genesis.genesis_id.into()),
                        epoch_length: genesis.blocks_per_epoch,
                        historical_key: genesis.consensus_key,
                        activation_commitment: pin.commitment,
                    },
                    pin.epoch,
                    Mldsa65EvidenceStore::new(directory.join("committee-evidence")),
                )),
                Some(VeraFinalityCheckpoint {
                    activation_commitment: pin.commitment.0,
                    activation_epoch: pin.epoch,
                    epoch_length: genesis.blocks_per_epoch,
                    required_through: pin.epoch,
                }),
            ),
            None => (PairingFinality::Historical(genesis.consensus_key), None),
        };
        let anchor = VeraDeploymentAnchor {
            host_node: scope.host_node,
            group: scope.group,
            account: owner,
            deployment: genesis.chain_id,
            consensus_key,
            genesis_id: genesis.genesis_id,
            finality_transition,
            rpc_urls: Vec::new(),
        };
        Ok(Self {
            genesis,
            anchor,
            port,
            peer_port,
            finality,
        })
    }
}

impl<'a> LivePairingHost<'a> {
    /// Bind issuance to this home's recorded account, installed genesis and local RPC.
    pub async fn for_home(
        data: &Path,
        host: &'a dyn NodeIdentity,
        account: &'a dyn NodeIdentity,
    ) -> anyhow::Result<Self> {
        let InstalledPairingHost {
            genesis,
            anchor,
            port,
            finality,
            ..
        } = InstalledPairingHost::read(data)?;
        ensure!(
            anchor.account.as_str() == account.did(),
            "the signing account does not own this Vera home"
        );
        let client = VeraClient::new(format!("http://127.0.0.1:{port}"));
        let proof_floor = match (&finality, &anchor.finality_transition) {
            (PairingFinality::Transition(trust), Some(pins)) => {
                let height = client
                    .node_status()
                    .await?
                    .finalized_height
                    .context("the local Vera host has no finalized revision")?;
                let epoch = height / genesis.blocks_per_epoch.get();
                ensure!(
                    epoch >= pins.activation_epoch.get(),
                    "wait for the pinned Vera activation before pairing"
                );
                ensure!(
                    trust.refresh_through(epoch).await?,
                    "the local Vera checkpoint schedule is incomplete"
                );
                client
                    .read_finalized_revision_with_trust(height, trust)
                    .await?
                    .height
            }
            _ => 0,
        };
        Ok(Self {
            genesis,
            anchor,
            client,
            finality,
            proof_floor,
            host,
            account,
        })
    }

    /// Export the deployment trust and account scope for a joining device.
    pub fn anchor(&self) -> &VeraDeploymentAnchor {
        &self.anchor
    }

    pub fn group(&self) -> &str {
        &self.anchor.group
    }

    pub async fn verify_request(&self, request: &VeraJoinRequest) -> anyhow::Result<()> {
        ensure!(
            request.genesis_id == self.genesis.genesis_id,
            "the pairing request names another Vera deployment"
        );
        request.verify_signature(self.host).await
    }

    /// Admit a device or recover its current challenge after an interrupted exchange.
    pub async fn challenge(&self, request: &VeraJoinRequest) -> anyhow::Result<VeraJoinChallenge> {
        self.verify_request(request).await?;
        let list = self
            .client
            .read_devices_with_trust(self.proof_floor, &self.finality)
            .await?;
        let mut minimum = list.revision;
        if list
            .devices
            .get(&request.device)
            .is_none_or(|entry| entry.removed.is_some())
        {
            minimum = self
                .apply(AdministrativeCommand::AddDevice(request.device), minimum)
                .await?;
        }
        let transport = self.context(request.device, minimum).await?;
        Ok(VeraJoinChallenge {
            anchor: self.anchor.clone(),
            transport,
        })
    }

    /// Issue the public data a paired backup imports, after finalized key enrollment.
    pub async fn issue(
        &self,
        request: &VeraJoinRequest,
        enrollment: &DeviceTransportEnrollment,
        route: VeraJoinRoute,
    ) -> anyhow::Result<VeraBackup> {
        self.verify_request(request).await?;
        let active_rpc = parse_rpc_url(&route.active_rpc)?;
        ensure!(
            !route.active.ip().is_unspecified() && route.active.port() != 0,
            "the active Vera peer needs a reachable address"
        );
        let (admission, proof) = self.certify_enrollment(request, enrollment).await?;
        Ok(VeraBackup {
            record: self.genesis.record.clone(),
            active: route.active,
            listen: route.listen,
            peers: Vec::new(),
            proof_rpc: active_rpc,
            device: request.device,
            admission,
            evidence: serde_json::to_value(proof)?,
        })
    }

    async fn certify_enrollment(
        &self,
        request: &VeraJoinRequest,
        enrollment: &DeviceTransportEnrollment,
    ) -> anyhow::Result<(u64, DeviceTransportEvidence)> {
        ensure!(
            enrollment.device == request.device,
            "proof belongs to another device"
        );
        let (mut minimum, _, _) = self.administration(0).await?;
        let context = self.context(request.device, minimum).await?;
        ensure!(
            enrollment.key.genesis_id == context.genesis_id
                && enrollment.key.admission == context.admission,
            "the device's admission changed; request a new challenge"
        );
        let (_, already_enrolled) = self
            .client
            .read_device_transport_evidence(
                &self.genesis.genesis_id,
                &request.device,
                minimum,
                &self.finality,
            )
            .await?;
        if already_enrolled.as_ref() != Some(&enrollment.key) {
            enrollment
                .verify_possession(context.sequence)
                .context("the pairing challenge expired; request the current sequence")?;
            minimum = self
                .submit(
                    AdministrativeCommand::EnrollDeviceTransportKey(enrollment.encode()),
                    minimum,
                    context.sequence,
                )
                .await?;
        }
        let (proof, binding) = self
            .client
            .read_device_transport_evidence(
                &self.genesis.genesis_id,
                &request.device,
                minimum,
                &self.finality,
            )
            .await?;
        ensure!(
            binding.as_ref() == Some(&enrollment.key),
            "enrollment was not certified"
        );
        Ok((context.admission, proof))
    }

    /// Withdraw both current and pending transport credentials for this device.
    pub async fn remove(&self, request: &VeraJoinRequest) -> anyhow::Result<()> {
        self.verify_request(request).await?;
        let list = self
            .client
            .read_devices_with_trust(self.proof_floor, &self.finality)
            .await?;
        if list
            .devices
            .get(&request.device)
            .is_some_and(|entry| entry.removed.is_none())
        {
            let minimum = self
                .apply(
                    AdministrativeCommand::RemoveDevice(request.device),
                    list.revision,
                )
                .await?;
            let list = self
                .client
                .read_devices_with_trust(minimum.max(self.proof_floor), &self.finality)
                .await?;
            ensure!(
                list.devices
                    .get(&request.device)
                    .is_some_and(|entry| entry.removed.is_some()),
                "device removal was not certified"
            );
        }
        Ok(())
    }

    /// Enroll an operator-selected native worker using its device-local proof.
    /// Repeating a certified enrollment succeeds without another operator action.
    pub async fn enroll_worker(&self, proof: &[u8]) -> anyhow::Result<()> {
        let proof = CommandKeyChange::decode(proof)?;
        ensure!(
            proof.expected_generation == 0,
            "worker enrollment requires a first-generation possession proof"
        );
        proof.verify(&self.anchor.genesis_id)?;
        let (revision, current) = self
            .client
            .read_hybrid_command_key_with_trust(&proof.signer, self.proof_floor, &self.finality)
            .await?;
        let key = if let Some(current) = current {
            current
        } else {
            let revision = self
                .apply(
                    AdministrativeCommand::EnrollHybridCommandKey(proof.encode()),
                    revision,
                )
                .await?;
            self.client
                .read_hybrid_command_key_with_trust(&proof.signer, revision, &self.finality)
                .await?
                .1
                .context("the worker enrollment was not certified")?
        };
        ensure!(
            key.generation == 1 && key.public_key == proof.public_key,
            "the worker already has a different certified key or generation"
        );
        Ok(())
    }

    async fn context(
        &self,
        device: [u8; 32],
        minimum: u64,
    ) -> anyhow::Result<DeviceTransportEnrollmentContext> {
        let list = self
            .client
            .read_devices_with_trust(minimum.max(self.proof_floor), &self.finality)
            .await?;
        let admission = list
            .devices
            .get(&device)
            .filter(|entry| entry.removed.is_none())
            .context("the joining device has no active Vera admission")?
            .admission;
        let (_, state, _) = self.administration(list.revision).await?;
        Ok(DeviceTransportEnrollmentContext {
            genesis_id: self.genesis.genesis_id,
            device,
            admission,
            sequence: state.sequence,
        })
    }

    async fn administration(
        &self,
        minimum: u64,
    ) -> anyhow::Result<(u64, AdministrationState, u64)> {
        let recorded = self
            .client
            .read_administration_with_trust(minimum.max(self.proof_floor), &self.finality)
            .await?;
        Ok((
            recorded.revision,
            recorded.value.context("Vera operator policy is missing")?,
            recorded.timestamp,
        ))
    }

    async fn apply(&self, command: AdministrativeCommand, minimum: u64) -> anyhow::Result<u64> {
        let (revision, state, _) = self.administration(minimum).await?;
        self.submit(command, revision, state.sequence).await
    }

    async fn submit(
        &self,
        command: AdministrativeCommand,
        minimum: u64,
        expected_sequence: u64,
    ) -> anyhow::Result<u64> {
        let (revision, state, timestamp) = self.administration(minimum).await?;
        ensure!(
            state.sequence == expected_sequence,
            "the operator sequence advanced; request a new challenge"
        );
        let request = AdministrativeRequest {
            genesis_id: self.genesis.genesis_id,
            sequence: state.sequence,
            expires_at: timestamp.saturating_add(300),
            command,
        };
        let digest = request.signing_digest()?;
        let mut approvals = Vec::with_capacity(2);
        for signer in [self.host, self.account] {
            let index = state
                .policy
                .keys
                .iter()
                .position(|key| key == signer.did())
                .context("a local signing identity is not an operator of the deployment")?;
            if approvals
                .iter()
                .any(|approval: &vera_embedded::OperatorApproval| {
                    usize::from(approval.signer) == index
                })
            {
                continue;
            }
            let signature = signer.sign(&digest).await?;
            approvals.push(external_approval(
                &request,
                &state.policy,
                index.try_into()?,
                &signature,
            )?);
        }
        ensure!(
            approvals.len() >= usize::from(state.policy.threshold),
            "not enough operator approvals"
        );
        approvals.sort_unstable_by_key(|approval| approval.signer);
        let signed = SignedAdministrativeRequest { request, approvals };
        self.client
            .native_apply_administration(&BlsSigner::random(self.genesis.chain_id)?, &signed)
            .await?;
        // The RPC receipt above only bounds the wait. Callers confirm the result in
        // finalized state at a newer revision before issuing a challenge or admission.
        Ok(revision.saturating_add(1))
    }
}

#[cfg(test)]
mod tests {
    use std::{num::NonZeroU16, sync::Arc, time::Duration};

    use defra_node::{
        EmbeddedVeraActor, EmbeddedVeraConfig, EmbeddedVeraDeployment, EmbeddedVeraDevice,
        EmbeddedVeraTransport, Node,
    };

    use super::*;
    use crate::identity::KeyIdentity;
    use crate::local::{
        document_acp::{embedded_vera::WorkerKeyring, record, Deployment},
        store_key::StoreKey,
    };

    #[tokio::test]
    async fn running_home_issues_and_revokes_a_certified_backup() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let host_data = directory.path().join("host").join("data");
        let guest_home = directory.path().join("guest");
        let account = KeyIdentity::generate()?;
        let host_identity = Arc::new(KeyIdentity::generate()?);
        let guest = KeyIdentity::generate()?;
        let key = StoreKey::from_host(&[9; 32])?;
        let mut operator_keys = vec![host_identity.did().to_owned(), account.did().to_owned()];
        operator_keys.sort_unstable();
        let owner = identity::Did::new(account.did())?;
        let node = Node::builder()
            .with_embedded_vera(EmbeddedVeraConfig {
                transport: EmbeddedVeraTransport::KeyringValidator {
                    create: true,
                    allow_backups: true,
                },
                data_dir: node_dir(&host_data),
                deployment: EmbeddedVeraDeployment {
                    sealed_bulletin: false,
                    chain_id: 9551,
                    created: chrono::Utc::now().timestamp().try_into()?,
                    threshold: 2,
                    operator_keys,
                    policies: Vec::new(),
                    devices: Vec::new(),
                },
                device: EmbeddedVeraDevice::Alone,
                listen: "127.0.0.1:0".parse()?,
                dialable: None,
                start_deadline: Duration::from_secs(30),
                stop_deadline: Duration::from_secs(15),
                actor: EmbeddedVeraActor::Secp256k1Key(vec![7; 32]),
                rpc_listen: Some("127.0.0.1:0".parse()?),
                worker_dir: host_data.join("worker"),
                keyring: Arc::new(WorkerKeyring::for_home(&host_data, &key)),
                tuning: Default::default(),
            })
            .build()
            .await?;
        let embedded = node.embedded_vera().unwrap();
        let rpc = embedded.rpc_addr().unwrap();
        record(
            &host_data,
            &Deployment {
                consensus_key: embedded.consensus_key().to_owned(),
                connection: VeraConnection::Host {
                    account: owner.clone(),
                    port: NonZeroU16::new(rpc.port()).unwrap(),
                    peer_port: NonZeroU16::new(embedded.consensus_addr().port()),
                    sealed_bulletin: false,
                    hybrid_transport: true,
                },
                transport: Some(crate::schema::catalog::SharedTransportHome {
                    account: owner,
                    group: "test-group".into(),
                    host_node: "host-node-record".into(),
                    device_node: "host-node-record".into(),
                }),
            },
        )?;
        let operator =
            LivePairingHost::for_home(&host_data, host_identity.as_ref(), &account).await?;
        let host_keys = DeviceTransportKeys::for_home(&directory.path().join("host"), &key);
        let incumbent = operator.enroll_incumbent(&host_data, &host_keys).await?;
        assert_eq!(incumbent.anchor.genesis_id, embedded.genesis_id());
        assert_eq!(incumbent.request.node.as_str(), host_identity.did());
        let (_, after_enrollment, _) = operator.administration(0).await?;
        std::fs::remove_file(host_data.join(incumbent::ADMISSION_RECORD))?;
        let recovered = operator.enroll_incumbent(&host_data, &host_keys).await?;
        let (_, after_recovery, _) = operator.administration(0).await?;
        assert_eq!(after_recovery.sequence, after_enrollment.sequence);
        assert_eq!(incumbent.admission, recovered.admission);
        assert_eq!(incumbent.request.device, recovered.request.device);
        let saved = recorded_host_admission(&host_data)?.expect("public host admission");
        operator.verify_request(&saved.request).await?;
        let binding = saved
            .evidence
            .verify(
                &saved.anchor.genesis_id,
                &saved.request.device,
                0,
                &operator.finality,
            )?
            .expect("certified incumbent device binding");
        assert_eq!(binding.admission, incumbent.admission);
        #[cfg(unix)]
        {
            let floor = saved.evidence.height();
            let certified = saved
                .verify(
                    operator.anchor(),
                    host_identity.as_ref(),
                    &host_keys,
                    floor,
                    &operator.finality,
                )
                .await?;
            let (switching, transport) = certified.into_transport(Vec::new(), Default::default());
            assert_eq!(
                switching.device_key.public_key().as_ref(),
                &saved.request.device
            );
            assert_eq!(transport.device_anchor.unwrap().admission, saved.admission);
            assert_eq!(transport.device.unwrap().public_key(), binding.public_key);

            let mut wrong_account = operator.anchor().clone();
            wrong_account.account = identity::Did::new(guest.did())?;
            assert!(saved
                .verify(
                    &wrong_account,
                    host_identity.as_ref(),
                    &host_keys,
                    floor,
                    &operator.finality
                )
                .await
                .is_err());
            assert!(saved
                .verify(
                    operator.anchor(),
                    host_identity.as_ref(),
                    &host_keys,
                    floor + 1,
                    &operator.finality
                )
                .await
                .is_err());
            let uninitialized = DeviceTransportKeys::for_home(&guest_home, &key);
            assert!(saved
                .verify(
                    operator.anchor(),
                    host_identity.as_ref(),
                    &uninitialized,
                    floor,
                    &operator.finality
                )
                .await
                .is_err());
            assert!(!DeviceTransportKeys::has_custody(&guest_home)?);
        }
        let keys = DeviceTransportKeys::for_home(&guest_home, &key);
        let request = VeraJoinRequest::stage(&keys, embedded.genesis_id(), &guest).await?;
        let mut replaced = request.clone();
        replaced.device[0] ^= 1;
        assert!(operator.challenge(&replaced).await.is_err());
        let challenge = operator.challenge(&request).await?;
        assert_eq!(
            operator.challenge(&request).await?.transport,
            challenge.transport
        );

        let enrollment = keys.stage(&challenge.transport)?;
        let route = || -> anyhow::Result<VeraJoinRoute> {
            Ok(VeraJoinRoute {
                active: embedded.consensus_addr(),
                listen: "127.0.0.1:0".parse()?,
                active_rpc: format!("http://{rpc}"),
            })
        };
        let backup = operator.issue(&request, &enrollment, route()?).await?;
        assert_eq!(backup.device, request.device);
        assert_eq!(backup.admission, challenge.transport.admission);
        {
            use super::super::host_switching::{has_host_mode, prepare_host_mode};
            let replacement = directory.path().join("replacement-admission.json");
            std::fs::write(
                &replacement,
                serde_json::to_vec(&serde_json::json!({ "embedded_backup": &backup }))?,
            )?;
            let installed = InstalledPairingHost::read(&host_data)?;
            assert!(prepare_host_mode(
                &host_data,
                &key,
                host_identity.as_ref(),
                &installed,
                &replacement,
                embedded.consensus_addr(),
            )
            .await
            .is_err());
            assert!(!has_host_mode(&host_data)?);
        }
        assert_eq!(
            operator
                .issue(&request, &enrollment, route()?)
                .await?
                .admission,
            backup.admission
        );
        let guest_data = guest_home.join("data");
        std::fs::create_dir(&guest_data)?;
        let guest: Arc<dyn NodeIdentity> = Arc::new(guest);
        let backup_node = super::super::configure_fresh(
            Node::builder(),
            &guest_data,
            &key,
            super::super::DocumentAcp::Vera,
            &guest,
            &VeraConnection::EmbeddedBackup {
                anchor: challenge.anchor,
                backup: Box::new(backup.clone()),
                device_registration: serde_json::Value::Null,
                rpc_listen: None,
            },
        )
        .await?
        .build()
        .await?;
        let following = backup_node.embedded_vera().unwrap();
        assert_eq!(following.genesis_id(), request.genesis_id);
        assert_eq!(
            following.identity().await?.as_ref(),
            request.device.as_slice()
        );
        backup_node.shutdown().await?;
        let proof: vera_embedded::DeviceTransportEvidence =
            serde_json::from_value(backup.evidence)?;
        #[cfg(unix)]
        {
            use super::super::host_switching::{
                load_stable_deployment, store_stable_deployment, AuthenticatedHostPeer,
            };

            let installed = read_solo_public_genesis(&node_dir(&host_data))?;
            AuthenticatedHostPeer::verify(
                &installed,
                request.device,
                embedded.consensus_addr(),
                backup.admission,
                &proof,
                proof.height(),
                &operator.finality,
            )?;
            assert!(AuthenticatedHostPeer::verify(
                &installed,
                request.device,
                embedded.consensus_addr(),
                backup.admission + 1,
                &proof,
                proof.height(),
                &operator.finality,
            )
            .is_err());
            assert!(load_stable_deployment(&host_data, &key, &installed).is_err());
            let exported = embedded.export().await?;
            store_stable_deployment(&host_data, &key, &installed, &exported)?;
            store_stable_deployment(&host_data, &key, &installed, &exported)?;
            let reopened = load_stable_deployment(&host_data, &key, &installed)?;
            assert_eq!(reopened.record(), exported.record());
            assert_eq!(reopened.keys().public_key(), exported.keys().public_key());
        }
        let binding = proof
            .verify(
                &request.genesis_id,
                &request.device,
                0,
                &operator.genesis.consensus_key,
            )?
            .unwrap();
        assert_eq!(binding, enrollment.key);
        operator.remove(&request).await?;
        assert!(operator
            .issue(&request, &enrollment, route()?)
            .await
            .is_err());
        node.shutdown().await?;
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires the real embedded Vera activation fixture on stdin"]
    async fn running_host_issues_and_revokes_after_mldsa65_activation() -> anyhow::Result<()> {
        use serde::Deserialize;
        use std::path::PathBuf;

        #[derive(Deserialize)]
        #[serde(tag = "stage", rename_all = "snake_case")]
        enum Fixture {
            Prepare {
                home: PathBuf,
            },
            Exercise {
                home: PathBuf,
                peer: SocketAddr,
                rpc_port: NonZeroU16,
            },
        }
        let fixture: Fixture = serde_json::from_reader(std::io::stdin().lock())?;
        match fixture {
            Fixture::Prepare { home } => {
                let host = KeyIdentity::load_or_create(home.join("host.key"), None)?;
                let account = KeyIdentity::load_or_create(home.join("account.key"), None)?;
                std::fs::write(
                    home.join("operators.json"),
                    serde_json::to_vec(&[host.did(), account.did()])?,
                )?;
            }
            Fixture::Exercise {
                home,
                peer,
                rpc_port,
            } => {
                let host = KeyIdentity::load_existing(home.join("host.key"), None)?;
                let account = KeyIdentity::load_existing(home.join("account.key"), None)?;
                let data = home.join("data");
                let genesis = read_solo_public_genesis(&node_dir(&data))?;
                let account_did = identity::Did::new(account.did())?;
                record(
                    &data,
                    &Deployment {
                        consensus_key: hex::encode(genesis.consensus_key.encode()),
                        connection: VeraConnection::Host {
                            account: account_did.clone(),
                            port: rpc_port,
                            peer_port: NonZeroU16::new(peer.port()),
                            sealed_bulletin: false,
                            hybrid_transport: true,
                        },
                        transport: Some(crate::schema::catalog::SharedTransportHome {
                            account: account_did,
                            group: "activated-host".into(),
                            host_node: "active-node".into(),
                            device_node: "active-node".into(),
                        }),
                    },
                )?;
                let operator = LivePairingHost::for_home(&data, &host, &account).await?;
                let pins = operator
                    .anchor()
                    .finality_transition
                    .as_ref()
                    .context("the host did not export the activated schedule")?;
                assert!(
                    operator.proof_floor >= pins.activation_epoch.get() * pins.epoch_length.get()
                );
                let guest: Arc<dyn NodeIdentity> = Arc::new(KeyIdentity::generate()?);
                let guest_home = home.join("joining");
                let guest_data = guest_home.join("data");
                std::fs::create_dir_all(&guest_data)?;
                let store_key = StoreKey::from_host(&[27; 32])?;
                let keys = DeviceTransportKeys::for_home(&guest_home, &store_key);
                let request =
                    VeraJoinRequest::stage(&keys, genesis.genesis_id, guest.as_ref()).await?;
                let challenge = operator.challenge(&request).await?;
                assert_eq!(&challenge.anchor, operator.anchor());
                let enrollment = keys.stage(&challenge.transport)?;
                let route = || -> anyhow::Result<VeraJoinRoute> {
                    Ok(VeraJoinRoute {
                        active: peer,
                        listen: "127.0.0.1:0".parse()?,
                        active_rpc: format!("http://127.0.0.1:{rpc_port}"),
                    })
                };
                let backup = operator.issue(&request, &enrollment, route()?).await?;
                assert_eq!(
                    operator
                        .issue(&request, &enrollment, route()?)
                        .await?
                        .admission,
                    backup.admission
                );
                let connection = VeraConnection::EmbeddedBackup {
                    anchor: challenge.anchor,
                    backup: Box::new(backup),
                    device_registration: serde_json::Value::Null,
                    rpc_listen: None,
                };
                let follower = super::super::configure_fresh(
                    Node::builder(),
                    &guest_data,
                    &store_key,
                    super::super::DocumentAcp::Vera,
                    &guest,
                    &connection,
                )
                .await?
                .build()
                .await?;
                assert_eq!(
                    follower.embedded_vera().unwrap().genesis_id(),
                    genesis.genesis_id
                );
                follower.shutdown().await?;
                drop(follower);
                let VeraConnection::EmbeddedBackup { anchor, backup, .. } = connection else {
                    anyhow::bail!("expected an embedded backup");
                };
                let mut backup = *backup;
                let retired_rpc = std::net::TcpListener::bind("127.0.0.1:0")?;
                backup.proof_rpc = format!("http://{}", retired_rpc.local_addr()?);
                // The socket stays bound, so no unrelated service can provide evidence.
                super::super::embedded_vera::prepare_backup(
                    &guest_data,
                    &store_key,
                    &guest,
                    &anchor,
                    &backup,
                    true,
                )
                .await
                .context("restart preflight should restore its certified admission locally")?;
                operator.remove(&request).await?;
                operator.remove(&request).await?;
                let (_, active) = operator
                    .client
                    .read_device_transport_evidence(
                        &genesis.genesis_id,
                        &request.device,
                        operator.proof_floor,
                        &operator.finality,
                    )
                    .await?;
                assert!(
                    active.is_none(),
                    "revocation kept a certified transport credential"
                );
            }
        }
        Ok(())
    }
}
