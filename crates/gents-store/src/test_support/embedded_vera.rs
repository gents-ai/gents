use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use defra_node::{
    EmbeddedVeraActor, EmbeddedVeraConfig, EmbeddedVeraDeployment, EmbeddedVeraDevice,
    EmbeddedVeraPolicy,
};

/// A single-device embedded Vera deployment created now and seeded with
/// `policies`, keeping its store, worker journal and keyring under
/// `directory`; its actor signs with the Ed25519 `signing_key`.
pub(crate) fn alone(
    directory: &Path,
    signing_key: &[u8],
    policies: Vec<EmbeddedVeraPolicy>,
) -> anyhow::Result<EmbeddedVeraConfig> {
    Ok(EmbeddedVeraConfig {
        transport: defra_node::EmbeddedVeraTransport::default(),
        device: EmbeddedVeraDevice::Alone,
        dialable: None,
        data_dir: directory.join("vera"),
        deployment: EmbeddedVeraDeployment {
            chain_id: 9403,
            sealed_bulletin: false,
            threshold: 1,
            devices: Vec::new(),
            operator_keys: vec![
                "0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798".into(),
            ],
            created: SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
            policies,
        },
        listen: "127.0.0.1:0".parse()?,
        start_deadline: Duration::from_secs(60),
        stop_deadline: Duration::from_secs(30),
        actor: EmbeddedVeraActor::Signer(Arc::new(vera_delegation::Ed25519Signer::from_slice(
            signing_key,
        )?)),
        rpc_listen: None,
        worker_dir: directory.join("worker"),
        keyring: Arc::new(defra_node::keyring::FileKeyring::open(
            directory.join("keys"),
            b"embedded-vera-fixture",
        )?),
        tuning: vera::AcpTuning::default(),
    })
}
