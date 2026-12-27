use anyhow::{Context, Result};
use gents_documents::{
    DatastoreToolSurfaceDocument, InstalledDataAuthority, PageDocument, SurfaceToolDecl,
};
use gents_protocol::operations::pack::{DataCall, DataOperation};
use gents_store::{collection::Collection, config_client::ConfigApplyTxn};

use super::{key, live_documents, read_record};

pub struct PackDataGrant {
    node: String,
    request: DataCall,
}

impl PackDataGrant {
    pub fn new(node: String, request: DataCall) -> Self {
        Self { node, request }
    }
}

fn pack_data_allowed(current: bool, page: bool, surface: bool, permitted: bool) -> bool {
    current && page && surface && permitted
}

#[async_trait::async_trait]
impl InstalledDataAuthority for PackDataGrant {
    async fn resolve(&self, txn: &ConfigApplyTxn<'_>, surface: &str) -> Result<SurfaceToolDecl> {
        let call = &self.request;
        anyhow::ensure!(surface == call.surface, "pack data surface mismatch");
        let record = read_record(txn, &self.node, &call.coordinate).await?;
        let current = !record.plugin_store
            && !call.digest.is_empty()
            && record.digest.as_deref() == Some(call.digest.as_str());
        let page_id = call.page_id.as_str();
        let docs = live_documents(
            txn,
            &self.node,
            [
                (Collection::Page, page_id),
                (Collection::DatastoreToolSurface, surface),
            ],
        )
        .await?;
        let matches_installation = |collection: Collection, id: &str| {
            let recorded = record.documents.get(&key(collection.graphql_type(), id));
            let live = docs.get(&(collection, id.to_owned()));
            recorded.zip(live).is_some_and(|(recorded, live)| {
                live.origin.as_deref() == Some(call.coordinate.as_str())
                    && live.digest == recorded.digest
            })
        };
        let page = gents_documents::read_desired_state_typed_in_txn::<PageDocument>(
            txn,
            Collection::Page,
            &self.node,
            page_id,
        )
        .await?
        .context("pack data declaration is unavailable")?;
        let surface_doc = gents_documents::read_desired_state_typed_in_txn::<
            DatastoreToolSurfaceDocument,
        >(txn, Collection::DatastoreToolSurface, &self.node, surface)
        .await?;
        let entry = gents_documents::resolve_page_data_tool(
            &self.node,
            surface,
            &call.tool,
            surface_doc.as_ref(),
        )?;
        let declared = matches_installation(Collection::Page, page_id)
            && page.enabled
            && gents_documents::declares_data_tool(page.data(), surface, &call.tool);
        let permitted = match (call.operation, entry) {
            (DataOperation::Query, SurfaceToolDecl::Query(_)) => true,
            (DataOperation::Create, SurfaceToolDecl::Create(decl)) => decl.key_fields.is_none(),
            _ => false,
        };
        anyhow::ensure!(
            pack_data_allowed(
                current,
                declared,
                matches_installation(Collection::DatastoreToolSurface, surface),
                permitted
            ),
            "the installed pack does not expose this data operation"
        );
        Ok(entry.clone())
    }
}

#[test]
fn installed_pack_data_admission_matches_the_model() {
    gents_lean_vocab::families::document_operations_pack_data_allowed::replay(|i| {
        pack_data_allowed(i.current, i.page, i.surface, i.permitted)
    });
}
