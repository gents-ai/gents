use acp::{zanzibar::store::TransactionZanzibarStore, Relationship, ZanzibarStore};
use anyhow::{ensure, Context, Result};
use defra_node::Node;
use gents_protocol::schemas::{BuiltInPolicy, HomePolicyIds};
use schema::CollectionVersion;
use storage::corekv::{IterOptions, Iterator as _, Key};
use storage::keys::systemstore::CollectionKey;

use super::HOUSEHOLD;
use crate::schema::catalog::{baseline, rc8::UPGRADES};

fn expected() -> Result<Vec<CollectionVersion>> {
    let ids = HomePolicyIds::node_store();
    let sdl = baseline(ids)
        .iter()
        .map(|e| e.sdl)
        .collect::<Vec<_>>()
        .join("\n");
    Ok(query::parse_sdl(&ids.render(&sdl))?)
}

pub(super) async fn source(node: &Node) -> Result<Vec<String>> {
    let versions = node.get_all_collection_versions().await?;
    let mut bindings = Vec::new();
    for mut target in expected()? {
        let name = &target.name;
        let mut found = versions.iter().filter(|v| v.name == *name);
        if name == "Attachment" {
            ensure!(
                found.next().is_none(),
                "unexpected RC8 Attachment collection"
            );
            continue;
        }
        let current = found
            .next()
            .with_context(|| format!("missing RC8 collection {name}"))?;
        let pin = UPGRADES
            .iter()
            .find(|p| p.name == name)
            .map_or(target.version_id.as_str(), |p| p.root);
        let (pin, collection) = crate::schema::catalog::rc8::retained(name, pin).unwrap_or((
            pin,
            if pin == target.version_id {
                &target.collection_id
            } else {
                pin
            },
        ));
        ensure!(
            found.next().is_none()
                && current.is_active
                && current.version_id == pin
                && current.collection_id == collection
                && current.previous_version.is_none()
                && current.policy_cid.is_none(),
            "unknown RC8 lineage for {name}"
        );
        if let Some(policy) = &mut target.policy {
            if policy.id == HomePolicyIds::node_store().id(BuiltInPolicy::Household) {
                policy.id = HOUSEHOLD.into();
                bindings.push(pin.to_owned());
            }
        }
        ensure!(
            current.policy == target.policy,
            "unexpected RC8 policy on {name}"
        );
    }
    ensure!(!bindings.is_empty(), "no household collections");
    for v in &versions {
        if v.policy.as_ref().is_some_and(|p| p.id == HOUSEHOLD) {
            ensure!(
                bindings.contains(&v.version_id),
                "unrecognized household collection"
            );
        }
    }
    Ok(bindings)
}

async fn relationships(txn: &db::DbTxn, policy: &str) -> Result<Vec<Relationship>> {
    let view = txn.acpstore()?;
    let prefix = format!("/zanzibar/{policy}/rel/");
    let mut iter = view
        .iterator(IterOptions::new().with_prefix(prefix.into_bytes()))
        .await?;
    let mut rows = Vec::new();
    while let Some(pair) = iter.next().await? {
        let rel: Relationship = serde_json::from_slice(&pair.value)?;
        ensure!(
            pair.key.as_slice() == format!("/zanzibar/{policy}{}", rel.storage_key()).as_bytes(),
            "inconsistent ACP relationship"
        );
        rows.push(rel);
    }
    iter.close().await?;
    Ok(rows)
}

/// Only ungoverned versions have a separate local policy binding. Keep every
/// signed block and collection ID intact, as in Defra's local backup restore.
pub(super) async fn rebind(node: &Node, bindings: &[String], new: &str) -> Result<usize> {
    let txn = node.database().new_txn(false).await?;
    let store = TransactionZanzibarStore::new(txn.acpstore()?);
    let _old = store
        .get_policy(HOUSEHOLD)
        .await?
        .context("no RC8 household policy")?;
    let _new = store
        .get_policy(new)
        .await?
        .context("missing target policy")?;
    ensure!(
        relationships(&txn, new).await?.is_empty(),
        "target policy already has grants"
    );
    let old = relationships(&txn, HOUSEHOLD).await?;
    ensure!(!old.is_empty(), "missing household relationships");
    for rel in &old {
        ensure!(
            !matches!(
                rel.relation.as_str(),
                "archive" | "archive_worker" | "archive_manager"
            ),
            "unexpected archive grant"
        );
        store.store_relationship(new, rel).await?;
    }
    let system = txn.systemstore()?;
    for pin in bindings {
        let key = CollectionKey::new(pin).bytes();
        let raw = system
            .get(&key)
            .await?
            .context("missing collection definition")?;
        let mut version: CollectionVersion = serde_json::from_slice(&raw)?;
        ensure!(
            version.version_id == *pin && version.policy_cid.is_none(),
            "cannot rebind a governed version"
        );
        let policy = version.policy.as_mut().context("unprotected collection")?;
        ensure!(policy.id == HOUSEHOLD, "unexpected policy");
        policy.id = new.to_owned();
        system.set(&key, &serde_json::to_vec(&version)?).await?;
    }
    drop(system);
    drop(store);
    txn.commit().await?;
    Ok(old.len())
}

pub(super) async fn verify(node: &Node, count: usize) -> Result<()> {
    let txn = node.database().new_txn(true).await?;
    let old = relationships(&txn, HOUSEHOLD).await?;
    let new = relationships(
        &txn,
        HomePolicyIds::node_store().id(BuiltInPolicy::Household),
    )
    .await?;
    ensure!(
        old.len() == count && old == new,
        "household relationship mismatch after migration"
    );
    txn.discard()?;
    Ok(())
}
