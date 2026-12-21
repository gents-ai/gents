//! Pages held on the node as `Page` documents. Their create, read, update and
//! delete are the shared document verbs; this file adds what is specific to a
//! page: the lint, and the listing and module the `ux` verbs and the desktop
//! read. Every read here is the calling agent's own, under document ACP.

use super::*;
use gents_session::session::output_render::ordered;

use gents_documents::ux_page::UxListing;
use gents_documents::PageDocument;

impl ConfigCommandTool {
    pub(in crate::builtin::self_config::command) async fn page(
        &self,
        argv: &[String],
    ) -> Result<String> {
        if !(self.categories.contains("tools") || self.core.held_grants().pack_install) {
            self.ensure_resource("tools")?;
        }
        match argv {
            [verb, id] if verb == "lint" => self.page_lint(id).await,
            _ => bail!(
                "page supports list, get, create, update, delete and lint ID; see [\"help\",\"page\"]"
            ),
        }
    }

    /// The stored page document `id` on this node, as the calling agent
    /// may read it.
    pub(in crate::builtin::self_config::command) async fn page_stored(
        &self,
        id: &str,
    ) -> Result<Option<serde_json::Map<String, Value>>> {
        let owner = self.node_did.clone();
        let lookup = id.to_owned();
        let target = SelfConfigTarget::Page;
        Ok(
            gents_store::config_client::ConfigAccess::transact_local_readonly(
                &self.node,
                Some(self.core.identity()?),
                "self_config.page_read",
                |txn| {
                    let owner = owner.clone();
                    let lookup = lookup.clone();
                    Box::pin(async move { ops::read_owned_doc(txn, target, &owner, &lookup).await })
                },
            )
            .await?
            .map(|(_, document)| document),
        )
    }

    /// The page document `id` on this node, when the calling agent may read
    /// one by that id.
    async fn page_document_if_any(&self, id: &str) -> Result<Option<PageDocument>> {
        self.page_stored(id)
            .await?
            .map(|document| {
                serde_json::from_value(gents_documents::strip_tenant_metadata(&Value::Object(
                    document,
                )))
                .context("decoding the page document")
            })
            .transpose()
    }

    /// The page document `id` on this node, as the calling agent may read it.
    pub(in crate::builtin::self_config::command) async fn page_document(
        &self,
        id: &str,
    ) -> Result<PageDocument> {
        Ok(self
            .page_document_if_any(id)
            .await?
            .ok_or(super::ops::MissingConfigDocument {
                target: SelfConfigTarget::Page,
                id: id.to_owned(),
            })?)
    }

    /// The page document a `ux` verb's argument names: `page/ID`, which must
    /// exist, or a bare ID, which may name one.
    pub(in crate::builtin::self_config::command) async fn page_named(
        &self,
        name: &str,
    ) -> Result<Option<PageDocument>> {
        match gents_documents::ux_page::page_id(name) {
            Some(id) => self.page_document(id).await.map(Some),
            None if gents_documents::is_snake_case_name(name) => {
                self.page_document_if_any(name).await
            }
            None => Ok(None),
        }
    }

    /// Every page document on this node the calling agent may read.
    pub(in crate::builtin::self_config::command) async fn page_listings(
        &self,
    ) -> Result<Vec<UxListing>> {
        gents_documents::ux_page::list(&self.core.access()?, &self.node_did).await
    }

    pub(in crate::builtin::self_config::command) async fn page_lint(
        &self,
        id: &str,
    ) -> Result<String> {
        let id = gents_documents::ux_page::page_id(id).unwrap_or(id);
        let page = self.page_document(id).await?;
        let mut findings = ux::page::lint(&page);
        let module_findings = !findings.is_empty();
        if !page.data().is_empty() {
            let surfaces =
                gents_documents::list_datastore_tool_surfaces(&self.core.access()?, &self.node_did)
                    .await?;
            for problem in gents_documents::validate_page_data_against_surfaces(
                &page,
                &self.node_did,
                &surfaces,
            ) {
                findings.push(ux::lint::Finding {
                    rule: "data grant",
                    line: 0,
                    excerpt: problem.message,
                    stylesheet: false,
                });
            }
        }
        let invalid = page.validate().err().map(|error| format!("{error:#}"));
        let admitted = findings.is_empty() && invalid.is_none();
        let listing = gents_documents::ux_page::listing_id(&page.page_id);
        let renders = super::super::ux_preview::renders(self.ux_preview_assets.as_deref());
        ordered! {
            "page": page.page_id,
            "admitted": admitted,
            "invalid": invalid,
            "findings": findings,
            "enabled": page.enabled,
            "next_call": if !admitted {
                if !module_findings && invalid.is_none() {
                    Some(json!({"argv":["datastore","list"]}))
                } else {
                    Some(json!({"argv":["help","page","contributions"]}))
                }
            } else if renders {
                Some(json!({"argv":["ux","preview",listing]}))
            } else {
                None
            },
            "note": (admitted && !renders).then_some("Lint is the check this build has: it has no page renderer, so ux preview renders nothing here. The page is seen in the desktop app."),
        }
        .pretty()
    }
}
