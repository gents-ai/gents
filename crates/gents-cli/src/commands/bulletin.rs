use std::{io::Write, path::Path};

use anyhow::{anyhow, ensure, Context as _, Result};
use futures_util::io::AsyncReadExt as _;
use gents_store::local::document_acp::{
    sealed_bulletin::{
        BulletinSetup, ReaderPossession, SealedBulletinKeys, SealedPost, MAX_POST_PAYLOAD_BYTES,
        MAX_RECIPIENTS,
    },
    stage_node_hybrid_worker,
};
use zeroize::Zeroizing;

use crate::cli::{BulletinArgs, BulletinCommand};

pub(crate) async fn run(args: BulletinArgs) -> Result<()> {
    let resolved =
        gents_client_ops::access::resolve_local_operator_access(args.home.as_deref(), None)
            .await?
            .context("stop the running home before managing its encrypted bulletin")?;
    let node = resolved
        .access
        .local_node()
        .context("stop the running home before managing its encrypted bulletin")?;
    let result = async {
        let data = gents_service::home_state::default_data_dir(&resolved.home);
        let setup = match args.command {
            BulletinCommand::AdmitDevice { device } => BulletinSetup::AdmitDevice(device),
            BulletinCommand::EnrollSigningKey => BulletinSetup::EnrollSigningKey,
            BulletinCommand::StageSigningKey { output } => {
                let enrollment = stage_node_hybrid_worker(node).await?;
                return write_private_file(output, Zeroizing::new(enrollment.encode())).await;
            }
            command => {
                let key = &resolved.store_key;
                let bulletin = SealedBulletinKeys::for_home(node, &data, key)?;
                return apply(&bulletin, &data, key, command).await;
            }
        };
        let owner = gents_store::config_client::ConfigAccess::Graphql(resolved.endpoint);
        setup
            .apply(node, &data, resolved.identity.as_ref(), Some(&owner))
            .await?;
        Ok(())
    }
    .await;
    let shutdown = node.shutdown().await.context("stop the local home");
    result.and(shutdown)
}

async fn apply(
    bulletin: &SealedBulletinKeys<'_>,
    data: &Path,
    store_key: &gents_store::local::store_key::StoreKey,
    command: BulletinCommand,
) -> Result<()> {
    match command {
        BulletinCommand::AdmitDevice { .. }
        | BulletinCommand::EnrollSigningKey
        | BulletinCommand::StageSigningKey { .. } => {
            unreachable!("operator setup is handled before opening the bulletin")
        }
        BulletinCommand::Register { namespace } => bulletin.register_namespace(&namespace).await?,
        BulletinCommand::Enable { namespace } => bulletin.enable_namespace(&namespace).await?,
        BulletinCommand::StageReader {
            namespace,
            device_key,
            version,
        } => {
            let staged = if let Some(device_key) = device_key {
                let seed = nuclei::task::spawn_blocking(move || {
                    let mut seed = Zeroizing::new([0; 32]);
                    let encoded = Zeroizing::new(
                        std::fs::read_to_string(&device_key)
                            .with_context(|| format!("read {}", device_key.display()))?,
                    );
                    hex::decode_to_slice(encoded.trim(), seed.as_mut())
                        .context("the device key file holds no 32-byte hexadecimal seed")?;
                    Ok::<_, anyhow::Error>(seed)
                })
                .await?;
                bulletin.stage_reader(&namespace, &seed, version).await?
            } else {
                bulletin
                    .stage_home_reader(data, store_key, &namespace, version)
                    .await?
            };
            writeln!(
                std::io::stdout().lock(),
                "{}{}",
                hex::encode(staged.public_key),
                hex::encode(staged.proof)
            )?;
        }
        BulletinCommand::SetReader {
            namespace,
            device,
            possession,
            details,
        } => {
            let (public_key, proof) = possession.split_at(1216);
            let reader = ReaderPossession {
                public_key: public_key.try_into().context("reader public key")?,
                proof: proof.try_into().context("reader acceptance")?,
            };
            let fence = bulletin
                .set_reader_with_fence(&namespace, device, Some(&reader))
                .await?;
            if details {
                crate::print_json(
                    &serde_json::json!({ "revision": fence.revision, "fence": fence }),
                )?;
            }
        }
        BulletinCommand::RevokeReader {
            namespace,
            device,
            details,
        } => {
            let fence = bulletin
                .set_reader_with_fence(&namespace, device, None)
                .await?;
            if details {
                crate::print_json(
                    &serde_json::json!({ "revision": fence.revision, "fence": fence }),
                )?;
            }
        }
        BulletinCommand::Seal {
            namespace,
            recipients,
            minimum_revision,
            after,
            input,
            output,
        } => {
            ensure!(
                recipients.len() <= MAX_RECIPIENTS,
                "at most {MAX_RECIPIENTS} bulletin recipients are supported"
            );
            let plaintext = read_input(&input).await?;
            let post = if let Some(fence) = after {
                bulletin
                    .prepare_post_after(&namespace, &recipients, &plaintext, &fence)
                    .await?
            } else {
                bulletin
                    .prepare_post_at_least(
                        &namespace,
                        &recipients,
                        &plaintext,
                        minimum_revision.map_or(0, std::num::NonZeroU64::get),
                    )
                    .await?
            };
            write_private_file(output, Zeroizing::new(post.encode()?)).await?;
        }
        BulletinCommand::Publish { envelope, details } => {
            let post = SealedPost::decode(&read_input(&envelope).await?)?;
            if details {
                crate::print_json(&bulletin.publish_with_revision(&post).await?)?;
            } else {
                let id = bulletin.publish_post(&post).await?;
                writeln!(std::io::stdout().lock(), "{id}")?;
            }
        }
        BulletinCommand::Open {
            namespace,
            post_id,
            reader,
            minimum_revision,
            after,
            output,
        } => {
            let plaintext = if let Some(fence) = after {
                bulletin
                    .open_post_after(&namespace, &post_id, &reader.device, reader.version, &fence)
                    .await?
            } else {
                bulletin
                    .open_post_at_least(
                        &namespace,
                        &post_id,
                        &reader.device,
                        reader.version,
                        minimum_revision.map_or(0, std::num::NonZeroU64::get),
                    )
                    .await?
            }
            .with_context(|| format!("no certified bulletin post {post_id}"))?;
            write_private_file(output, Zeroizing::new(plaintext)).await?;
        }
    }
    Ok(())
}

async fn read_input(path: &Path) -> Result<Zeroizing<Vec<u8>>> {
    let file = nuclei::fs::File::open(path)
        .await
        .with_context(|| format!("open {}", path.display()))?;
    let mut bytes = Zeroizing::new(Vec::new());
    file.take(MAX_POST_PAYLOAD_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .await
        .with_context(|| format!("read {}", path.display()))?;
    ensure!(
        bytes.len() <= MAX_POST_PAYLOAD_BYTES,
        "{} exceeds the bulletin limit of {MAX_POST_PAYLOAD_BYTES} bytes for the complete encoded envelope, including encryption and recipient overhead",
        path.display()
    );
    Ok(bytes)
}

async fn write_private_file(path: std::path::PathBuf, bytes: Zeroizing<Vec<u8>>) -> Result<()> {
    nuclei::task::spawn_blocking(move || {
        let parent = path
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut staged = tempfile::NamedTempFile::new_in(parent)
            .with_context(|| format!("stage {}", path.display()))?;
        staged.write_all(&bytes)?;
        staged.as_file().sync_all()?;
        staged
            .persist_noclobber(&path)
            .map_err(|error| anyhow!("write {}: {}", path.display(), error.error))?;
        #[cfg(unix)]
        std::fs::File::open(parent)?.sync_all()?;
        Ok(())
    })
    .join()
    .await
    .map_err(|error| anyhow!("write private bulletin file: {error}"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[nuclei::test]
    async fn bulletin_file_bound_and_private_no_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("body");
        let bytes = b"decrypted bulletin".to_vec();
        write_private_file(file.clone(), Zeroizing::new(bytes.clone()))
            .await
            .unwrap();
        assert!(
            write_private_file(file.clone(), Zeroizing::new(b"replacement".to_vec()))
                .await
                .is_err()
        );
        assert_eq!(read_input(&file).await.unwrap().as_slice(), bytes);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        std::fs::write(&file, vec![0; MAX_POST_PAYLOAD_BYTES]).unwrap();
        assert_eq!(
            read_input(&file).await.unwrap().len(),
            MAX_POST_PAYLOAD_BYTES
        );
        std::fs::write(&file, vec![0; MAX_POST_PAYLOAD_BYTES + 1]).unwrap();
        assert!(read_input(&file)
            .await
            .unwrap_err()
            .to_string()
            .contains("exceeds the bulletin limit"));
    }
}
