use std::{io::Write as _, path::Path};

use anyhow::{ensure, Context as _, Result};
use gents_service::{
    args::ToolCeilingArg,
    home_state::{
        load_initialized_home_identity, read_finished_init_config, read_init_config,
        resolve_home_dir,
    },
    state::StoredInitConfig,
};
use gents_store::{
    identity::{KeyIdentity, NodeIdentity as _},
    local::{
        document_acp::{
            device_transport::DeviceTransportKeys,
            live_pairing::{VeraJoinChallenge, VeraJoinRequest},
            DocumentAcp, VeraDeploymentAnchor,
        },
        home::default_key_path,
        store_key::{home_key_file, StoreKey, StoreKeyCustodyChoice},
    },
};

use crate::{
    cli::args::{ProveVeraJoinArgs, StageVeraJoinArgs},
    commands::init::{initialize_home_store, lock_init_store},
    default_data_dir, print_json,
};

const STAGED_ANCHOR: &str = ".gents-vera-join.json";
const NODE_NAME: &str = "default";

pub(super) async fn stage(args: StageVeraJoinArgs) -> Result<()> {
    let home = resolve_home_dir(args.home.as_deref());
    let anchor: VeraDeploymentAnchor = serde_json::from_slice(
        &tokio::fs::read(&args.vera_anchor)
            .await
            .with_context(|| format!("reading {}", args.vera_anchor.display()))?,
    )?;
    let request = stage_home(
        &home,
        anchor.into_validated()?,
        gents_host::args::store_key_custody(args.store_key_custody),
    )
    .await?;
    print_json(&serde_json::to_value(request)?)
}

async fn stage_home(
    home: &Path,
    anchor: VeraDeploymentAnchor,
    custody: StoreKeyCustodyChoice,
) -> Result<VeraJoinRequest> {
    ensure!(
        anchor.finality_transition.is_none() && anchor.rpc_urls.is_empty(),
        "this pairing flow requires an embedded Vera host"
    );
    let data = default_data_dir(home);
    let _lock = lock_init_store(home, &data, false).await?;
    ensure!(
        read_finished_init_config(home)?.is_none(),
        "this home has already been initialized"
    );
    ensure!(
        tokio::fs::read_dir(&data)
            .await?
            .next_entry()
            .await?
            .is_none(),
        "stage Vera pairing before creating the document store"
    );
    let existing = read_init_config(home)?;
    match staged_anchor(home)? {
        Some(previous) => ensure!(
            previous == anchor,
            "this home was staged for another Vera deployment"
        ),
        None => {
            ensure!(
                existing.is_none(),
                "this home already has an initialization in progress"
            );
            publish(
                &home.join(STAGED_ANCHOR),
                &serde_json::to_vec(&anchor)?,
                false,
            )?;
        }
    }
    let (mut stored, node) = match existing {
        Some(stored) => {
            ensure!(
                stored.document_acp == DocumentAcp::Vera,
                "the staged home does not use Vera"
            );
            let node = load_initialized_home_identity(home, &stored)?;
            (stored, node)
        }
        None => {
            let path = default_key_path(home, NODE_NAME);
            let node = KeyIdentity::load_or_create(&path, None)?;
            let stored = StoredInitConfig {
                home: home.to_string_lossy().into_owned(),
                node_name: NODE_NAME.to_owned(),
                node_did: node.did().to_owned(),
                key_path: Some(path.to_string_lossy().into_owned()),
                identity_backend: None,
                keychain_label: None,
                secure_enclave_label: None,
                tool_package: None,
                tool_ceiling: ToolCeilingArg::MetaOnly,
                tool_root: None,
                store_encryption: None,
                document_acp: DocumentAcp::Vera,
                client_identity: None,
                registry: None,
            };
            (
                stored,
                std::sync::Arc::new(node)
                    as std::sync::Arc<dyn gents_store::identity::NodeIdentity>,
            )
        }
    };
    let key = if DeviceTransportKeys::has_custody(home)? {
        load_staged_store_key(home, &data)?
    } else {
        initialize_home_store(home, &data, custody, &mut stored).await?
    };
    let keys = DeviceTransportKeys::for_home(home, &key);
    VeraJoinRequest::stage(&keys, anchor.genesis_id, node.as_ref()).await
}

pub(super) async fn prove(args: ProveVeraJoinArgs) -> Result<()> {
    let home = resolve_home_dir(args.home.as_deref());
    let challenge: VeraJoinChallenge = serde_json::from_slice(
        &tokio::fs::read(&args.challenge)
            .await
            .with_context(|| format!("reading {}", args.challenge.display()))?,
    )?;
    let proof = prove_for_home(&home, challenge).await?;
    publish(&args.output, &proof, true)
}

async fn prove_for_home(home: &Path, challenge: VeraJoinChallenge) -> Result<Vec<u8>> {
    let data = default_data_dir(home);
    let _lock = lock_init_store(home, &data, false).await?;
    ensure!(
        read_finished_init_config(home)?.is_none(),
        "this home has already been initialized"
    );
    let anchor =
        staged_anchor(home)?.context("stage the joining home with stage-vera-join first")?;
    ensure!(
        challenge.anchor.into_validated()? == anchor
            && challenge.transport.genesis_id == anchor.genesis_id,
        "the challenge names another Vera deployment"
    );
    let key = load_staged_store_key(home, &data)?;
    let enrollment = DeviceTransportKeys::for_home(home, &key).stage(&challenge.transport)?;
    Ok(enrollment.encode())
}

pub(crate) fn staged_anchor(home: &Path) -> Result<Option<VeraDeploymentAnchor>> {
    match std::fs::read(home.join(STAGED_ANCHOR)) {
        Ok(bytes) => Ok(Some(
            serde_json::from_slice::<VeraDeploymentAnchor>(&bytes)?.into_validated()?,
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn load_staged_store_key(home: &Path, data: &Path) -> Result<StoreKey> {
    let stored =
        read_init_config(home)?.context("the staged home has no identity or store key custody")?;
    let custody = stored
        .store_encryption
        .context("the staged home has no store key custody")?;
    Ok(custody.load(&home_key_file(home), data)?)
}

pub(crate) fn clear_staged_join(home: &Path) -> Result<()> {
    match std::fs::remove_file(home.join(STAGED_ANCHOR)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn publish(path: &Path, bytes: &[u8], replace: bool) -> Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    temporary.write_all(bytes)?;
    temporary.as_file().sync_all()?;
    if replace {
        temporary
            .persist(path)
            .with_context(|| format!("writing {}", path.display()))?;
    } else {
        temporary
            .persist_noclobber(path)
            .with_context(|| format!("writing {}", path.display()))?;
    }
    #[cfg(unix)]
    std::fs::File::open(parent)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_store::local::document_acp::{
        live_pairing::DeviceTransportEnrollment, CONSENSUS_KEY_BYTES,
    };

    fn anchor() -> anyhow::Result<VeraDeploymentAnchor> {
        let account = "did:key:z6MkeXBLjYiSvqnhFb6D7sHm8yKm4jV45wwBFRaatf1cfZ76";
        Ok(VeraDeploymentAnchor {
            host_node: account.into(),
            account: identity::Did::new(account)?,
            group: "test-group".into(),
            deployment: 42,
            consensus_key: "11".repeat(CONSENSUS_KEY_BYTES),
            genesis_id: [4; 32],
            finality_transition: None,
            rpc_urls: Vec::new(),
        })
    }

    #[tokio::test]
    async fn vera_pairing_stages_and_proves_keys_before_creating_a_store() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let user_home = directory.path();
        let home = &user_home.join("joining");
        let anchor = anchor()?;
        let staged = stage_home(home, anchor.clone(), StoreKeyCustodyChoice::File).await?;
        assert_eq!(
            stage_home(home, anchor.clone(), StoreKeyCustodyChoice::File).await?,
            staged
        );
        let mut challenge: VeraJoinChallenge = serde_json::from_value(serde_json::json!({
            "anchor": anchor,
            "transport": {
                "genesis_id": staged.genesis_id,
                "device": staged.device,
                "admission": 3,
                "sequence": 8,
            },
        }))?;
        let first =
            DeviceTransportEnrollment::decode(&prove_for_home(home, challenge.clone()).await?)?;
        assert_eq!(first.device, staged.device);
        first.verify_possession(8)?;
        challenge.transport.sequence += 1;
        let retry =
            DeviceTransportEnrollment::decode(&prove_for_home(home, challenge.clone()).await?)?;
        assert_eq!(retry.key, first.key);
        retry.verify_possession(9)?;

        challenge.anchor.group = "untrusted-group".into();
        assert!(prove_for_home(home, challenge.clone()).await.is_err());
        assert!(read_finished_init_config(home)?.is_none());
        let data = default_data_dir(home);
        assert!(std::fs::read_dir(&data)?.next().is_none());
        let overwrite =
            crate::commands::init::lock_init_store_for_user(home, &data, true, Some(user_home))
                .await;
        assert!(matches!(overwrite, Err(error) if error.to_string().contains("staged Vera home")));

        let key_file = home_key_file(home);
        std::fs::rename(&key_file, home.join("saved-store-key"))?;
        assert!(stage_home(home, anchor, StoreKeyCustodyChoice::File)
            .await
            .is_err());
        assert!(!key_file.exists());

        std::fs::rename(home.join("saved-store-key"), &key_file)?;
        gents_service::home_state::clear_init_pending(home)?;
        challenge.anchor.group = "test-group".into();
        assert!(prove_for_home(home, challenge).await.is_err());
        Ok(())
    }
}
