use super::*;
use gents_documents::{
    validate_desired_state_plan, DesiredStateApplyDocument, DesiredStateApplyPlan,
};
use gents_session::session::output_render::ordered;
use gents_store::config_client::ConfigAccess;

impl ConfigCommandTool {
    pub(super) async fn validate_saved(&self, argv: &[String]) -> Result<String> {
        self.ensure_resource("node")?;
        anyhow::ensure!(argv.is_empty(), "validate takes no parameters; it checks saved configuration for your authenticated node");
        let identity = self.core.identity()?;
        let (counts, mut errors, selected_surfaces) = ConfigAccess::transact_local_readonly(
            &self.node,
            Some(identity),
            "self_config.validate",
            |txn| Box::pin(async move {
                let references = gents_documents::ConfigReferences::load_in_txn(txn, &self.node_did).await?;
                let mut counts = BTreeMap::<&str, usize>::new();
                let mut errors = Vec::new();
                for ((collection, id), document) in references.documents() {
                    *counts.entry(collection.graphql_type()).or_default() += 1;
                    if let Err(error) = references.validate_document(*collection, document) {
                        let mut diagnostic = json!({
                            "collection": collection.graphql_type(),
                            "id": id,
                            "error": format!("{error:#}")
                        });
                        if let Some(missing) = gents_documents::MissingReference::in_error(&error) {
                            diagnostic["field"] = json!(missing.field);
                            diagnostic["missing"] = json!({"collection":missing.target.graphql_type(),"id":missing.target_id});
                        }
                        if let Some((resource, _)) = HELP_INDEX.iter().find(|(resource, _)| {
                            crud::resource_target(resource).is_some_and(|target| target.collection_name() == collection.graphql_type())
                                && self.enabled_resources().contains(resource)
                        }) {
                            diagnostic["inspect_with"] = json!({"argv":[resource,"get"],"target_id":id});
                        }
                        errors.push(diagnostic);
                    }
                }
                if errors.is_empty() {
                    // Marking every document as a candidate also runs the
                    // owner's affected-field checks.
                    let plan = DesiredStateApplyPlan::new(references.documents().map(|((collection, _), value)| DesiredStateApplyDocument {
                        collection: *collection, add: value.clone(), update: value.clone(),
                    }).collect())?;
                    if let Err(error) = validate_desired_state_plan(txn, &plan, &gents_inference::resolved::ProviderProfilePolicy).await {
                        if gents_store::config_client::is_transaction_step_unavailable(&error) {
                            return Err(error);
                        }
                        errors.push(json!({"error":format!("{error:#}")}));
                    }
                }
                let all_surfaces: Vec<(String, gents_documents::DatastoreToolSurfaceDocument)> =
                    references
                        .scoped_documents()
                        .filter(|((collection, _, _), _)| {
                            *collection == gents_store::collection::Collection::DatastoreToolSurface
                        })
                        .filter_map(|((_, tenant_id, _), value)| {
                            gents_documents::decode_desired_state_document::<
                                gents_documents::DatastoreToolSurfaceDocument,
                            >(value)
                            .ok()
                            .map(|surface| (tenant_id.clone(), surface))
                        })
                        .collect();
                let surface_index: rapidhash::RapidHashMap<
                    (&str, &str),
                    &gents_documents::DatastoreToolSurfaceDocument,
                > = all_surfaces
                    .iter()
                    .map(|(tenant_id, surface)| {
                        ((tenant_id.as_str(), surface.surface_id.as_str()), surface)
                    })
                    .collect();
                let mut selected: std::collections::BTreeSet<(String, String)> = references
                    .scoped_documents()
                    .filter(|((collection, _, _), _)| {
                        *collection == gents_store::collection::Collection::Tools
                    })
                    .filter_map(|((_, tenant_id, _), value)| {
                        gents_documents::decode_desired_state_document::<gents_documents::Tools>(
                            value,
                        )
                        .ok()
                        .map(|tools| (tenant_id, tools))
                    })
                    .flat_map(|(tenant_id, tools)| {
                        tools
                            .datastore
                            .and_then(|d| d.datastore_tool_surface_ids)
                            .unwrap_or_default()
                            .into_iter()
                            .map(|surface_id| (tenant_id.clone(), surface_id))
                    })
                    .collect();
                for ((_, tenant_id, _), value) in references
                    .scoped_documents()
                    .filter(|((collection, _, _), _)| {
                        *collection == gents_store::collection::Collection::Page
                    })
                {
                    let Ok(page) = gents_documents::decode_desired_state_document::<
                        gents_documents::PageDocument,
                    >(value)
                    else {
                        continue;
                    };
                    for grant in page.data() {
                        selected.insert((tenant_id.clone(), grant.surface.clone()));
                    }
                    for problem in gents_documents::validate_page_data_with(
                        &page,
                        &self.node_did,
                        |surface_id| {
                            surface_index
                                .get(&(tenant_id.as_str(), surface_id))
                                .copied()
                        },
                    ) {
                        let mut diagnostic = json!({
                            "collection": "Page",
                            "id": page.page_id,
                            "field": "data",
                            "surface": problem.surface,
                            "error": problem.message,
                            "inspect_with": {"argv": ["page", "get"], "target_id": page.page_id},
                        });
                        if let Some(tool) = problem.tool {
                            diagnostic["tool"] = json!(tool);
                        }
                        errors.push(diagnostic);
                    }
                }
                let surfaces = all_surfaces
                    .into_iter()
                    .filter(|(tenant_id, surface)| {
                        selected.contains(&(tenant_id.clone(), surface.surface_id.clone()))
                    })
                    .map(|(_, surface)| surface)
                    .collect::<Vec<_>>();
                Ok((counts, errors, surfaces))
            }),
        ).await?;
        for surface in selected_surfaces {
            for entry in surface.entries.unwrap_or_default() {
                use gents_documents::SurfaceToolDecl;
                let (tool_name, collection, result) = match entry {
                    SurfaceToolDecl::Create(decl) => {
                        let result = crate::builtin::defra_write::BoundedWriteTool::new(
                            gents_store::config_client::ConfigAccess::local(self.node.clone()),
                            decl.clone(),
                        )
                        .ensure_well_formed();
                        (decl.tool_name, decl.collection, result)
                    }
                    SurfaceToolDecl::Update(decl) => {
                        let result = crate::builtin::defra_write::BoundedUpdateTool::new(
                            gents_store::config_client::ConfigAccess::local(self.node.clone()),
                            decl.clone(),
                        )
                        .ensure_well_formed();
                        (decl.tool_name, decl.collection, result)
                    }
                    SurfaceToolDecl::Delete(decl) => {
                        let result = crate::builtin::defra_write::BoundedDeleteTool::new(
                            gents_store::config_client::ConfigAccess::local(self.node.clone()),
                            decl.clone(),
                        )
                        .ensure_well_formed();
                        (decl.tool_name, decl.collection, result)
                    }
                    SurfaceToolDecl::Query(decl) => {
                        let result = crate::builtin::defra_query::BoundedQueryTool::new(
                            gents_store::config_client::ConfigAccess::local(self.node.clone()),
                            decl.clone(),
                        )
                        .validate_schema()
                        .await;
                        (decl.tool_name, decl.collection, result)
                    }
                };
                if let Err(error) = result {
                    errors.push(json!({
                        "collection":"DatastoreToolSurface", "id":surface.surface_id,
                        "tool_name":tool_name, "schema_collection":collection,
                        "error":format!("{error:#}"),
                        "inspect_with":{"argv":["datastore","get"],"target_id":surface.surface_id},
                        "inspect_schema_with":{"tool":"db","args":{"argv":["schema","collection","get",collection]}},
                        "next":"Use datastore update to correct this entry or db schema collection update to correct the existing collection. Preserve unrelated fields and entries, then run config validate again."
                    }));
                }
            }
        }
        ordered! {
            "valid": errors.is_empty(),
            "checked_documents": counts.values().sum::<usize>(),
            "collections": counts,
            "errors": errors,
            "scope": "Saved documents only: fields, references, publication and selected datastore tools against current schemas. Not credentials, remote destinations, runtime execution or user intent ([\"help\",\"validate\"]).",
            "next": if errors.is_empty() { "Inspect agent get to verify selections match the user's request; exercise tools to verify runtime agent. Report what remains untested." } else { "Read the named objects, correct existing objects with resource update (create only missing objects), and run validate again before reporting completion." },
            "committed": false,
        }.pretty()
    }
}
