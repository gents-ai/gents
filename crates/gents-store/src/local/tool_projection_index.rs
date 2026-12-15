use std::collections::BTreeSet;
use std::fmt::Write as _;

use db::{Error, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use storage::corekv::IterOptions;

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub(super) struct IndexedAgent {
    pub agent_did: String,
    pub context_id: Option<String>,
    pub tool_sources: Vec<(String, String)>,
    pub plugin_members: Vec<(String, String)>,
    pub tenant_scoped: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct IndexedContext {
    pub context_id: String,
    pub tools_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct IndexedTools {
    pub tools_id: String,
    pub surface_ids: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct IndexedSurface {
    pub surface_id: String,
}

struct RestoreScanValidation {
    view: db::DocumentMutationView,
    previous: bool,
}

impl RestoreScanValidation {
    fn enable(view: &db::DocumentMutationView) -> Self {
        let previous = view.scans_validated();
        view.set_scans_validated(true);
        Self {
            view: view.clone(),
            previous,
        }
    }
}

impl Drop for RestoreScanValidation {
    fn drop(&mut self) {
        self.view.set_scans_validated(self.previous);
    }
}

/// Transaction-scoped reverse index in `Namespace::Systemstore` so keyed
/// document projections resolve prior identities and affected Agents without
/// scanning untouched rows. Commits and aborts atomically with the document
/// mutation and its Acpstore tuples.
pub(crate) struct ToolProjectionIndex {
    prefix: String,
}

impl ToolProjectionIndex {
    pub(crate) fn new(node: &str) -> Self {
        let mut prefix = String::from("gents/tool-projection/v1/");
        for byte in Sha256::digest(node.as_bytes()) {
            write!(&mut prefix, "{byte:02x}").expect("writing to a string cannot fail");
        }
        prefix.push('/');
        Self { prefix }
    }

    pub(super) async fn is_ready(&self, system: &db::DocumentMutationView) -> Result<bool> {
        system
            .has(self.ready_key().as_bytes())
            .await
            .map_err(Into::into)
    }

    pub(super) async fn mark_ready(&self, system: &db::DocumentMutationView) -> Result<()> {
        system
            .set(self.ready_key().as_bytes(), b"1")
            .await
            .map_err(Into::into)
    }

    pub(super) async fn clear_all(&self, system: &db::DocumentMutationView) -> Result<()> {
        let keys = scan_keys(system, self.prefix.as_bytes()).await?;
        for key in keys {
            system.delete(&key).await?;
        }
        Ok(())
    }

    pub(super) async fn read_agent(
        &self,
        system: &db::DocumentMutationView,
        agent_doc: &str,
    ) -> Result<Option<IndexedAgent>> {
        read_json(system, &self.agent_key(agent_doc)).await
    }

    pub(super) async fn replace_agent(
        &self,
        system: &db::DocumentMutationView,
        agent_doc: &str,
        prior: Option<&IndexedAgent>,
        next: Option<&IndexedAgent>,
    ) -> Result<()> {
        let old_cid = prior.and_then(|entry| entry.context_id.as_deref());
        let new_cid = next.and_then(|entry| entry.context_id.as_deref());
        if old_cid != new_cid {
            if let Some(cid) = old_cid {
                system
                    .delete(self.ctx_agent_key(cid, agent_doc).as_bytes())
                    .await?;
            }
            if let Some(cid) = new_cid {
                system
                    .set(self.ctx_agent_key(cid, agent_doc).as_bytes(), b"")
                    .await?;
            }
        }
        match next {
            Some(entry) if prior != Some(entry) => {
                write_json(system, &self.agent_key(agent_doc), entry).await
            }
            Some(_) => Ok(()),
            None if prior.is_some() => system
                .delete(self.agent_key(agent_doc).as_bytes())
                .await
                .map_err(Into::into),
            None => Ok(()),
        }
    }

    pub(super) async fn read_context(
        &self,
        system: &db::DocumentMutationView,
        context_doc: &str,
    ) -> Result<Option<IndexedContext>> {
        read_json(system, &self.context_key(context_doc)).await
    }

    pub(super) async fn replace_context(
        &self,
        system: &db::DocumentMutationView,
        context_doc: &str,
        prior: Option<&IndexedContext>,
        next: Option<&IndexedContext>,
    ) -> Result<()> {
        let old_cid = prior.map(|entry| entry.context_id.as_str());
        let new_cid = next.map(|entry| entry.context_id.as_str());
        if old_cid != new_cid {
            if let Some(cid) = old_cid {
                system
                    .delete(self.ctx_id_key(cid, context_doc).as_bytes())
                    .await?;
            }
            if let Some(cid) = new_cid {
                system
                    .set(self.ctx_id_key(cid, context_doc).as_bytes(), b"")
                    .await?;
            }
        }
        let old_tid = prior.and_then(|entry| entry.tools_id.as_deref());
        let new_tid = next.and_then(|entry| entry.tools_id.as_deref());
        if old_tid != new_tid {
            if let Some(tid) = old_tid {
                system
                    .delete(self.tools_ctx_key(tid, context_doc).as_bytes())
                    .await?;
            }
            if let Some(tid) = new_tid {
                system
                    .set(self.tools_ctx_key(tid, context_doc).as_bytes(), b"")
                    .await?;
            }
        }
        match next {
            Some(entry) if prior != Some(entry) => {
                write_json(system, &self.context_key(context_doc), entry).await
            }
            Some(_) => Ok(()),
            None if prior.is_some() => system
                .delete(self.context_key(context_doc).as_bytes())
                .await
                .map_err(Into::into),
            None => Ok(()),
        }
    }

    pub(super) async fn read_tools(
        &self,
        system: &db::DocumentMutationView,
        tools_doc: &str,
    ) -> Result<Option<IndexedTools>> {
        read_json(system, &self.tools_key(tools_doc)).await
    }

    pub(super) async fn replace_tools(
        &self,
        system: &db::DocumentMutationView,
        tools_doc: &str,
        prior: Option<&IndexedTools>,
        next: Option<&IndexedTools>,
    ) -> Result<()> {
        let old_tid = prior.map(|entry| entry.tools_id.as_str());
        let new_tid = next.map(|entry| entry.tools_id.as_str());
        if old_tid != new_tid {
            if let Some(tid) = old_tid {
                system
                    .delete(self.tools_id_key(tid, tools_doc).as_bytes())
                    .await?;
            }
            if let Some(tid) = new_tid {
                system
                    .set(self.tools_id_key(tid, tools_doc).as_bytes(), b"")
                    .await?;
            }
        }
        let old_surfaces = prior.map(|entry| entry.surface_ids.as_ref());
        let new_surfaces = next.map(|entry| entry.surface_ids.as_ref());
        if old_surfaces != new_surfaces {
            if let Some(prior) = prior {
                match &prior.surface_ids {
                    Some(ids) => {
                        for sid in ids {
                            system
                                .delete(self.surface_tools_key(sid, tools_doc).as_bytes())
                                .await?;
                        }
                    }
                    None => {
                        system
                            .delete(self.surface_tools_all_key(tools_doc).as_bytes())
                            .await?;
                    }
                }
            }
            if let Some(next) = next {
                match &next.surface_ids {
                    Some(ids) => {
                        for sid in ids {
                            system
                                .set(self.surface_tools_key(sid, tools_doc).as_bytes(), b"")
                                .await?;
                        }
                    }
                    None => {
                        system
                            .set(self.surface_tools_all_key(tools_doc).as_bytes(), b"")
                            .await?;
                    }
                }
            }
        }
        match next {
            Some(entry) if prior != Some(entry) => {
                write_json(system, &self.tools_key(tools_doc), entry).await
            }
            Some(_) => Ok(()),
            None if prior.is_some() => system
                .delete(self.tools_key(tools_doc).as_bytes())
                .await
                .map_err(Into::into),
            None => Ok(()),
        }
    }

    pub(super) async fn read_surface(
        &self,
        system: &db::DocumentMutationView,
        surface_doc: &str,
    ) -> Result<Option<IndexedSurface>> {
        read_json(system, &self.surface_key(surface_doc)).await
    }

    pub(super) async fn replace_surface(
        &self,
        system: &db::DocumentMutationView,
        surface_doc: &str,
        prior: Option<&IndexedSurface>,
        next: Option<&IndexedSurface>,
    ) -> Result<()> {
        let old_sid = prior.map(|entry| entry.surface_id.as_str());
        let new_sid = next.map(|entry| entry.surface_id.as_str());
        if old_sid != new_sid {
            if let Some(sid) = old_sid {
                system
                    .delete(self.surface_id_key(sid, surface_doc).as_bytes())
                    .await?;
            }
            if let Some(sid) = new_sid {
                system
                    .set(self.surface_id_key(sid, surface_doc).as_bytes(), b"")
                    .await?;
            }
        }
        match next {
            Some(entry) if prior != Some(entry) => {
                write_json(system, &self.surface_key(surface_doc), entry).await
            }
            Some(_) => Ok(()),
            None if prior.is_some() => system
                .delete(self.surface_key(surface_doc).as_bytes())
                .await
                .map_err(Into::into),
            None => Ok(()),
        }
    }

    pub(super) async fn agents_for_context(
        &self,
        system: &db::DocumentMutationView,
        context_id: &str,
    ) -> Result<BTreeSet<String>> {
        scan_suffixes(system, &self.ctx_agent_prefix(context_id)).await
    }

    pub(super) async fn context_docs_for_id(
        &self,
        system: &db::DocumentMutationView,
        context_id: &str,
    ) -> Result<BTreeSet<String>> {
        scan_suffixes(system, &self.ctx_id_prefix(context_id)).await
    }

    pub(super) async fn contexts_for_tools(
        &self,
        system: &db::DocumentMutationView,
        tools_id: &str,
    ) -> Result<BTreeSet<String>> {
        scan_suffixes(system, &self.tools_ctx_prefix(tools_id)).await
    }

    pub(super) async fn tools_docs_for_id(
        &self,
        system: &db::DocumentMutationView,
        tools_id: &str,
    ) -> Result<BTreeSet<String>> {
        scan_suffixes(system, &self.tools_id_prefix(tools_id)).await
    }

    pub(super) async fn tools_for_surface(
        &self,
        system: &db::DocumentMutationView,
        surface_id: &str,
    ) -> Result<BTreeSet<String>> {
        scan_suffixes(system, &self.surface_tools_prefix(surface_id)).await
    }

    pub(super) async fn wildcard_tools(
        &self,
        system: &db::DocumentMutationView,
    ) -> Result<BTreeSet<String>> {
        scan_suffixes(system, &self.surface_tools_all_prefix()).await
    }

    pub(super) async fn surface_docs_for_id(
        &self,
        system: &db::DocumentMutationView,
        surface_id: &str,
    ) -> Result<BTreeSet<String>> {
        scan_suffixes(system, &self.surface_id_prefix(surface_id)).await
    }

    pub(super) async fn all_surface_docs(
        &self,
        system: &db::DocumentMutationView,
    ) -> Result<BTreeSet<String>> {
        scan_suffixes(system, &self.surface_prefix()).await
    }

    fn ready_key(&self) -> String {
        format!("{}ready", self.prefix)
    }

    fn agent_key(&self, agent_doc: &str) -> String {
        format!("{}agent/{agent_doc}", self.prefix)
    }

    fn ctx_agent_prefix(&self, context_id: &str) -> String {
        format!("{}ctx_agent/{}/", self.prefix, hex_encode(context_id))
    }

    fn ctx_agent_key(&self, context_id: &str, agent_doc: &str) -> String {
        format!("{}{agent_doc}", self.ctx_agent_prefix(context_id))
    }

    fn context_key(&self, context_doc: &str) -> String {
        format!("{}context/{context_doc}", self.prefix)
    }

    fn ctx_id_prefix(&self, context_id: &str) -> String {
        format!("{}ctx_id/{}/", self.prefix, hex_encode(context_id))
    }

    fn ctx_id_key(&self, context_id: &str, context_doc: &str) -> String {
        format!("{}{context_doc}", self.ctx_id_prefix(context_id))
    }

    fn tools_ctx_prefix(&self, tools_id: &str) -> String {
        format!("{}tools_ctx/{}/", self.prefix, hex_encode(tools_id))
    }

    fn tools_ctx_key(&self, tools_id: &str, context_doc: &str) -> String {
        format!("{}{context_doc}", self.tools_ctx_prefix(tools_id))
    }

    fn tools_key(&self, tools_doc: &str) -> String {
        format!("{}tools/{tools_doc}", self.prefix)
    }

    fn tools_id_prefix(&self, tools_id: &str) -> String {
        format!("{}tools_id/{}/", self.prefix, hex_encode(tools_id))
    }

    fn tools_id_key(&self, tools_id: &str, tools_doc: &str) -> String {
        format!("{}{tools_doc}", self.tools_id_prefix(tools_id))
    }

    fn surface_tools_prefix(&self, surface_id: &str) -> String {
        format!("{}surface_tools/{}/", self.prefix, hex_encode(surface_id))
    }

    fn surface_tools_key(&self, surface_id: &str, tools_doc: &str) -> String {
        format!("{}{tools_doc}", self.surface_tools_prefix(surface_id))
    }

    fn surface_tools_all_prefix(&self) -> String {
        format!("{}surface_tools_all/", self.prefix)
    }

    fn surface_tools_all_key(&self, tools_doc: &str) -> String {
        format!("{}{tools_doc}", self.surface_tools_all_prefix())
    }

    fn surface_prefix(&self) -> String {
        format!("{}surface/", self.prefix)
    }

    fn surface_key(&self, surface_doc: &str) -> String {
        format!("{}{surface_doc}", self.surface_prefix())
    }

    fn surface_id_prefix(&self, surface_id: &str) -> String {
        format!("{}surface_id/{}/", self.prefix, hex_encode(surface_id))
    }

    pub(super) async fn mark_deferred_agent(
        &self,
        system: &db::DocumentMutationView,
        agent_doc: &str,
    ) -> Result<()> {
        system
            .set(self.deferred_agent_key(agent_doc).as_bytes(), b"1")
            .await
            .map_err(Into::into)
    }

    pub(super) async fn clear_deferred_agent(
        &self,
        system: &db::DocumentMutationView,
        agent_doc: &str,
    ) -> Result<()> {
        system
            .delete(self.deferred_agent_key(agent_doc).as_bytes())
            .await
            .map_err(Into::into)
    }

    pub(super) async fn deferred_agents(
        &self,
        system: &db::DocumentMutationView,
    ) -> Result<BTreeSet<String>> {
        scan_suffixes(system, &self.deferred_agent_prefix()).await
    }

    pub(super) async fn mark_deferred_full(&self, system: &db::DocumentMutationView) -> Result<()> {
        system
            .set(self.deferred_full_key().as_bytes(), b"1")
            .await
            .map_err(Into::into)
    }

    pub(super) async fn has_deferred_full(
        &self,
        system: &db::DocumentMutationView,
    ) -> Result<bool> {
        system
            .has(self.deferred_full_key().as_bytes())
            .await
            .map_err(Into::into)
    }

    pub(super) async fn read_plugin_roots(
        &self,
        system: &db::DocumentMutationView,
    ) -> Result<Option<BTreeSet<String>>> {
        read_json(system, &self.plugin_roots_key()).await
    }

    pub(super) async fn write_plugin_roots(
        &self,
        system: &db::DocumentMutationView,
        roots: &BTreeSet<String>,
    ) -> Result<()> {
        write_json(system, &self.plugin_roots_key(), roots).await
    }

    fn deferred_prefix(&self) -> String {
        format!("{}deferred/", self.prefix)
    }

    fn deferred_agent_prefix(&self) -> String {
        format!("{}agent/", self.deferred_prefix())
    }

    fn deferred_agent_key(&self, agent_doc: &str) -> String {
        format!("{}{agent_doc}", self.deferred_agent_prefix())
    }

    fn deferred_full_key(&self) -> String {
        format!("{}full", self.deferred_prefix())
    }

    fn plugin_roots_key(&self) -> String {
        format!("{}plugin_roots", self.prefix)
    }

    pub(crate) async fn has_any_deferred(&self, system: &db::DocumentMutationView) -> Result<bool> {
        let prefix = self.deferred_prefix();
        let _guard = RestoreScanValidation::enable(system);
        let mut iter = system
            .iterator(IterOptions::new().with_prefix(prefix.into_bytes()))
            .await?;
        let has_any = iter.next().await?.is_some();
        iter.close().await?;
        Ok(has_any)
    }

    fn surface_id_key(&self, surface_id: &str, surface_doc: &str) -> String {
        format!("{}{surface_doc}", self.surface_id_prefix(surface_id))
    }
}

fn hex_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len() * 2);
    for byte in value.as_bytes() {
        write!(&mut out, "{byte:02x}").expect("writing to a string cannot fail");
    }
    out
}

async fn read_json<T>(system: &db::DocumentMutationView, key: &str) -> Result<Option<T>>
where
    T: serde::de::DeserializeOwned,
{
    let Some(bytes) = system.get(key.as_bytes()).await? else {
        return Ok(None);
    };
    Ok(Some(
        serde_json::from_slice(&bytes).map_err(document::Error::JsonParse)?,
    ))
}

async fn write_json<T>(system: &db::DocumentMutationView, key: &str, value: &T) -> Result<()>
where
    T: Serialize,
{
    let bytes =
        serde_json::to_vec(value).map_err(|error| Error::Serialization(error.to_string()))?;
    system.set(key.as_bytes(), &bytes).await.map_err(Into::into)
}

async fn scan_keys(system: &db::DocumentMutationView, prefix: &[u8]) -> Result<Vec<Vec<u8>>> {
    let _guard = RestoreScanValidation::enable(system);
    let mut iter = system
        .iterator(IterOptions::new().with_prefix(prefix.to_vec()))
        .await?;
    let mut keys = Vec::new();
    while let Some(pair) = iter.next().await? {
        keys.push(pair.key);
    }
    iter.close().await?;
    Ok(keys)
}

async fn scan_suffixes(
    system: &db::DocumentMutationView,
    prefix: &str,
) -> Result<BTreeSet<String>> {
    let keys = scan_keys(system, prefix.as_bytes()).await?;
    let mut suffixes = BTreeSet::new();
    for key in keys {
        if let Some(rest) = key.strip_prefix(prefix.as_bytes()) {
            let suffix = String::from_utf8(rest.to_vec())
                .map_err(|error| Error::text_decode("tool projection index key", error))?;
            suffixes.insert(suffix);
        }
    }
    Ok(suffixes)
}
