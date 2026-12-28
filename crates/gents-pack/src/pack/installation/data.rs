use anyhow::Result;
use gents_documents::{
    DatastoreToolSurfaceDocument, InstalledDataAuthority, PageDocument, SurfaceToolDecl,
};
use gents_protocol::operations::pack::{DataCall, DataOperation};
use gents_store::{collection::Collection, config_client::ConfigApplyTxn};

use super::{key, live_documents, read_record};

pub struct PackDataGrant {
    node: String,
    coordinate: String,
    digest: String,
    page_id: String,
    surface: String,
    tool: String,
    operation: DataOperation,
}

impl PackDataGrant {
    pub fn split(
        node: String,
        call: DataCall,
    ) -> (Self, serde_json::Map<String, serde_json::Value>) {
        let DataCall {
            coordinate,
            digest,
            page_id,
            surface,
            tool,
            operation,
            args,
        } = call;
        (
            Self {
                node,
                coordinate,
                digest,
                page_id,
                surface,
                tool,
                operation,
            },
            args,
        )
    }
}

fn bound(present: bool, same_origin: bool, same_digest: bool) -> bool {
    present && same_origin && same_digest
}

struct Admission {
    plugin_store: bool,
    digest_present: bool,
    digest_matches: bool,
    page_bound: bool,
    surface_bound: bool,
    declared: bool,
    enabled: bool,
    create: bool,
    query_entry: bool,
    plain_create: bool,
}

impl Admission {
    fn allowed(self) -> bool {
        !self.plugin_store
            && self.digest_present
            && self.digest_matches
            && self.page_bound
            && self.surface_bound
            && gents_documents::page_data_call_allowed(self.declared, self.enabled)
            && matches!(
                (self.create, self.query_entry, self.plain_create),
                (false, true, false) | (true, false, true)
            )
    }
}

#[async_trait::async_trait]
impl InstalledDataAuthority for PackDataGrant {
    fn surface(&self) -> &str {
        &self.surface
    }

    async fn resolve(&self, txn: &ConfigApplyTxn<'_>) -> Result<Option<SurfaceToolDecl>> {
        let call = self;
        let surface = self.surface();
        let record = read_record(txn, &self.node, &call.coordinate).await?;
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
            bound(
                recorded.is_some() && live.is_some(),
                live.and_then(|doc| doc.origin.as_deref()) == Some(call.coordinate.as_str()),
                recorded
                    .zip(live)
                    .is_some_and(|(recorded, live)| live.digest == recorded.digest),
            )
        };
        let page = gents_documents::read_desired_state_typed_in_txn::<PageDocument>(
            txn,
            Collection::Page,
            &self.node,
            page_id,
        )
        .await?;
        let surface_doc = gents_documents::read_desired_state_typed_in_txn::<
            DatastoreToolSurfaceDocument,
        >(txn, Collection::DatastoreToolSurface, &self.node, surface)
        .await?;
        let entry = gents_documents::resolve_page_data_tool(
            &self.node,
            surface,
            &call.tool,
            surface_doc.as_ref(),
        )
        .ok();
        let observed = Admission {
            plugin_store: record.plugin_store,
            digest_present: !call.digest.is_empty(),
            digest_matches: record.digest.as_deref() == Some(call.digest.as_str()),
            page_bound: matches_installation(Collection::Page, page_id),
            surface_bound: matches_installation(Collection::DatastoreToolSurface, surface),
            declared: page.as_ref().is_some_and(|p| {
                gents_documents::declares_data_tool(p.data(), surface, &call.tool)
            }),
            enabled: page.is_some_and(|p| p.enabled),
            create: matches!(call.operation, DataOperation::Create),
            query_entry: matches!(entry, Some(SurfaceToolDecl::Query(_))),
            plain_create: matches!(entry, Some(SurfaceToolDecl::Create(decl)) if decl.key_fields.is_none()),
        };
        Ok(entry.filter(|_| observed.allowed()).cloned())
    }
}

#[test]
fn installed_pack_data_admission_matches_the_model() {
    gents_lean_vocab::families::pack_data_bound::replay(|i| {
        bound(i.present, i.same_origin, i.same_digest)
    });
    gents_lean_vocab::families::pack_data_allowed::replay(|i| {
        Admission {
            plugin_store: i.plugin_store,
            digest_present: i.digest_present,
            digest_matches: i.digest_matches,
            page_bound: i.page_bound,
            surface_bound: i.surface_bound,
            declared: i.declared,
            enabled: i.enabled,
            create: i.create,
            query_entry: i.query_entry,
            plain_create: i.plain_create,
        }
        .allowed()
    });
}
