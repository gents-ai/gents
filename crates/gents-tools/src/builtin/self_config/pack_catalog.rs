use super::*;
use gents_session::session::output_render::ordered;

impl PackInstaller {
    pub(super) async fn list(
        &self,
        is_node_admin: bool,
        limit: usize,
        cursor: Option<&str>,
    ) -> anyhow::Result<String> {
        let access = self.core.access()?;
        let packs = self.packs(&access);
        let (source, listing) = if is_node_admin {
            ("store_and_installations", packs.list(limit, cursor).await?)
        } else {
            (
                "acp_installations",
                packs.list_acp_scoped(limit, cursor).await?,
            )
        };
        Ok(serde_json::to_string_pretty(&json!({
            "source": source,
            "page": {
                "limit": limit,
                "total": listing.total,
                "returned": listing.items.len(),
                "truncated": listing.truncated,
                "next_cursor": listing.next_cursor,
            },
            "items": listing.items,
            "registry_lookup": "Use pack search to discover registry packages, then pack get NAMESPACE/NAME to inspect one. List shows installed packs visible to this caller.",
        }))?)
    }

    pub(super) async fn search(&self, query: &str, page: u32) -> anyhow::Result<String> {
        let registry = self.core.registry_url();
        let response = NodePacks::search(registry, query, page).await?;
        let packs = response["packs"]
            .as_array()
            .context("registry search returned no packs array")?;
        let items = packs
            .iter()
            .map(|pack| {
                let mut item = pack.clone();
                if let (Some(namespace), Some(name)) =
                    (pack["namespace"].as_str(), pack["name"].as_str())
                {
                    item["inspect"] = json!({"argv":["pack","get",format!("{namespace}/{name}")]});
                }
                item
            })
            .collect::<Vec<_>>();
        let has_more = response["has_more"].as_bool().unwrap_or(false);
        ordered! {
            "items": items,
            "next_call": if has_more { page.checked_add(1).map(|next| json!({"argv":["pack","search"],"options":{"query":query,"page":next}})) } else { None },
            "guidance": "Inspect a candidate with pack get before installation: it reports its kind, inference slots and installed state. This installer installs document, plugins and assets packs.",
            "registry": registry,
            "page": page,
            "has_more": has_more,
        }.pretty()
    }

    pub(super) async fn get(&self, package: &str) -> anyhow::Result<String> {
        let distribution = self.resolve("get", &PackChangeInput::of(package)).await?;
        let access = self.core.access()?;
        let packs = self.packs(&access);
        let node_binding = self.core.refresh_node_binding().await?;
        let inference = packs
            .inference(
                distribution.manifest(),
                &BTreeMap::new(),
                node_binding.as_ref(),
            )
            .await?;
        let installed = packs.status(distribution.manifest()).await?;
        Ok(serde_json::to_string_pretty(&json!({
            "source": distribution.source(),
            "manifest": distribution.manifest(),
            "artifact_digest": distribution.digest(),
            "registry_artifact_digest": distribution.registry_artifact_digest(),
            "inference": inference,
            "installed": installed,
            "installable": true,
            "installation_blockers": packs.install_blockers(distribution.manifest()),
            "supported_operations": ["preview install", "install", "preview update", "update", "remove"],
        }))?)
    }

    /// Why a pack's plugins were not retired, for the model: the Tools it can
    /// read that still select them, and the `pack wire --remove` call that
    /// drops the first such selection (Lean `Configuration.selected_plugin_refuses_retirement`).
    fn plugin_retirement_refusal(
        coordinate: &str,
        plugins: &BTreeSet<String>,
        selections: Option<Vec<node_packs::PluginSelection>>,
        cause: anyhow::Error,
        reported: &str,
    ) -> anyhow::Error {
        let Some(first) = selections
            .as_ref()
            .and_then(|selections| selections.first())
        else {
            return cause;
        };
        let selections = selections.iter().flatten();
        let names = plugins.iter().cloned().collect::<Vec<_>>().join(", ");
        command::CommandGuidance {
            message: format!(
                "{coordinate} was not removed ({names}): selected by {}. The pack wire call below takes the first selection out of those Tools; when no Tools selects the plugin, repeat [\"pack\",\"remove\",{coordinate:?}].{reported}",
                selections
                    .map(|selection| format!(
                        "Tools {:?} of agent {} ({})",
                        selection.tools, selection.agent, selection.plugin
                    ))
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            next_call: json!({
                "argv": ["pack", "wire", coordinate, "--remove"],
                "options": {"agent": first.agent},
            }),
        }
        .into()
    }

    /// A documents pack retires the plugins it ships inside its removal
    /// transaction, which a Tools outside the pack that still selects one
    /// refuses. When the caller can read such a selection, the failed removal
    /// is answered as that refusal, with the unwiring call; an agent the pack
    /// ships goes with the pack and refuses nothing. Otherwise `cause` stands.
    async fn surviving_selection_refusal(
        &self,
        access: &gents_store::config_client::ConfigAccess,
        coordinate: &str,
        cause: anyhow::Error,
    ) -> anyhow::Error {
        let Some(Ok(Some(record))) = self
            .home()
            .map(|home| node_packs::read_home_install(home, coordinate))
        else {
            return cause;
        };
        let (namespace, _) = node_packs::split_pack_coordinate(coordinate);
        let plugins: BTreeSet<String> = record
            .plugins
            .iter()
            .map(|plugin| format!("{namespace}/{}", plugin.name))
            .collect();
        let node_did = self.core.node_did();
        let Ok(owned) = node_packs::installed_pack_documents(access, node_did, coordinate).await
        else {
            return cause;
        };
        let selections = node_packs::visible_plugin_selections(access, node_did, &plugins)
            .await
            .ok()
            .map(|selections| {
                selections
                    .into_iter()
                    .filter(|selection| {
                        !owned.iter().any(|(collection, id)| {
                            *collection == gents_store::collection::Collection::Agent
                                && *id == selection.agent
                        })
                    })
                    .collect()
            });
        // The transaction may have stopped on something else first, so what
        // it said is kept beside the selection the caller must also drop.
        let reported = format!(" The removal reported: {cause:#}");
        Self::plugin_retirement_refusal(coordinate, &plugins, selections, cause, &reported)
    }

    /// What `pack remove` would do to an installed pack, read from its
    /// installation record: nothing is resolved or changed.
    pub(super) async fn preview_remove(
        &self,
        package: &str,
        with_collections: bool,
        edited: Option<&str>,
    ) -> anyhow::Result<String> {
        let edited_decision = EditedDocuments::decision(edited)
            .map_err(|error| Self::refusal(PackOperation::Remove, package, &[], error))?;
        let coordinate = node_packs::coordinate_of(package, false)?;
        let access = self.core.access()?;
        let packs = self.packs(&access);
        let installed = packs
            .installed(&coordinate)
            .await?
            .with_context(|| format!("{coordinate} is not installed; see pack list"))?;
        let is_home_pack = packs.home_pack(&coordinate)?.is_some();
        let edited = if is_home_pack {
            None
        } else {
            self.edited_documents(&coordinate, true).await?
        };
        let (preview_kind, collections) = if is_home_pack {
            (
                RemovePreviewKind::HomePack,
                json!({
                    "note": "Assets and plugins packs declare no collections; --with-collections has no additional collections to remove.",
                    "collections": [],
                }),
            )
        } else {
            let pack = gents_pack::pack::collection_ownership::pack_collections(
                &access,
                self.home(),
                self.core.node_did(),
                &coordinate,
            )
            .await;
            match pack {
                Ok(pack) => (
                    RemovePreviewKind::Documents {
                        collections_available: true,
                        has_edited_documents: edited.is_some(),
                    },
                    json!({
                        "note": "What --with-collections would do to each collection the pack declares. removable: true is emptied and removed with the documents counted here, which are only the ones you can read. A user that is one of this pack's own documents goes with the pack; whatever still names a collection after that keeps it.",
                        "collections": gents_pack::pack::collection_ownership::collection_cleanup_plan(
                            &access,
                            self.home(),
                            self.core.node_did(),
                            &pack,
                        )
                        .await?,
                    }),
                ),
                Err(error) => (
                    RemovePreviewKind::Documents {
                        collections_available: false,
                        has_edited_documents: edited.is_some(),
                    },
                    json!({
                        "unavailable": format!("the pack's declared collections cannot be read ({error:#}), so --with-collections would be refused and remove nothing"),
                    }),
                ),
            }
        };
        let (apply_with, effect) =
            preview_remove_plan(&coordinate, preview_kind, with_collections, edited_decision);
        ordered! {
            "committed": false,
            "operation": "remove",
            "pack": coordinate,
            "installed": installed,
            "edited_documents": edited,
            "with_collections": collections,
            "apply_with": apply_with,
            "effect": effect,
        }
        .pretty()
    }

    /// Removes an installed pack. An assets or plugins pack releases its home
    /// record and retires the plugins it owns; a documents pack removes its
    /// `PackInstallation` record and everything it lists. Both release the
    /// cached assets, plugin bytes and archives nothing else references.
    /// Nothing is resolved (no store or registry lookup). `with_collections`
    /// then also empties and removes each collection the pack's SDL declared
    /// that nothing else on the node names.
    pub(super) async fn remove(
        &self,
        package: &str,
        with_collections: bool,
        edited: Option<&str>,
        words: &[String],
    ) -> anyhow::Result<String> {
        let refusal = |error| Self::refusal(PackOperation::Remove, package, words, error);
        let edited = EditedDocuments::decision(edited).map_err(refusal)?;
        gents_pack::operations::pack::admit_input(&PackChangeInput::of(package))
            .map_err(refusal)?;
        let coordinate = node_packs::coordinate_of(package, true)?;
        let access = self.core.access()?;
        let packs = self.packs(&access);
        if let Some(record) = packs.home_pack(&coordinate)? {
            let removal = packs
                .remove_home_pack(
                    &coordinate,
                    record,
                    self.core.identity().ok(),
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
                .map_err(|error| match error {
                    HomePackRemovalError::PluginsNotRetired {
                        plugins,
                        selections,
                        cause,
                    } => Self::plugin_retirement_refusal(
                        &coordinate,
                        &plugins,
                        selections,
                        cause,
                        "",
                    ),
                    HomePackRemovalError::Other(error) => error,
                })?;
            // A plugin built on the node keeps its source workspace, which
            // `source build` and `source install` can publish again.
            let source = coordinate
                .strip_prefix("node/")
                .filter(|_| !removal.plugins.is_empty());
            return ordered! {
                "pack": coordinate,
                "removed": json!({"has_documents": removal.record.has_documents, "plugins": removal.plugins, "plugin_bytes": removal.plugin_bytes, "assets": removal.assets, "retained": removal.retained, "archives": removal.archives}),
                "effect": if removal.plugins.is_empty() {
                    "The pack's install record, its cached assets and the archive nothing else uses were released."
                } else {
                    "The pack's plugins are retired: no call resolves them and plugin list no longer shows them. Their records, the bytes no other plugin uses, the install record, its cached assets and the archive nothing else uses were released."
                },
                "source": source.map(|name| format!("The source workspace {name} is kept, and [\"source\",\"build\",{name:?}] + [\"source\",\"install\",{name:?}] publishes it again. Delete it with the call below to stop building it.")),
                "next_call": source.map(|name| json!({"argv":["source","preview","delete"],"target_id":name})),
            }
            .pretty();
        }
        let declared = if with_collections {
            gents_pack::pack::collection_ownership::pack_collections(
                &access,
                self.home(),
                self.core.node_did(),
                &coordinate,
            )
            .await
            .with_context(|| format!("{coordinate}: its declared collections cannot be read, so nothing was removed; remove without --with-collections"))?
        } else {
            gents_pack::pack::collection_ownership::PackCollections::default()
        };
        gents_pack::operations::pack::admit_edited(
            &access,
            self.core.node_did(),
            &coordinate,
            true,
            edited,
        )
        .await
        .map_err(refusal)?;
        let (report, released) = match packs
            .remove_documents(
                &coordinate,
                gents_pack::operations::pack::drift_policy(edited),
                &gents_inference::resolved::ProviderProfilePolicy,
            )
            .await
        {
            Ok(report) => report,
            Err(cause) => {
                return Err(self
                    .surviving_selection_refusal(&access, &coordinate, cause)
                    .await)
            }
        };
        let collections = gents_pack::pack::collection_ownership::remove_unused_collections(
            &access,
            self.home(),
            self.core.node_did(),
            &declared,
        )
        .await
        .with_context(|| format!("{coordinate} and its documents were removed, but cleaning up its collections failed; inspect them with schema collection list"))?;
        ordered! {
            "pack": coordinate,
            "removed": report,
            "released": released,
            "collections": with_collections.then_some(collections),
            "effect": if with_collections {
                "The package's documents were removed. Each collection its install created that nothing else names was emptied and removed; the rest are listed with what keeps them."
            } else {
                "The package's documents were removed. Its collections and their documents stay; pack remove PACKAGE --with-collections also removes the ones nothing else uses, or use schema collection preview remove NAME."
            },
        }
        .pretty()
    }
}

enum RemovePreviewKind {
    HomePack,
    Documents {
        collections_available: bool,
        has_edited_documents: bool,
    },
}

fn preview_remove_plan(
    coordinate: &str,
    kind: RemovePreviewKind,
    with_collections: bool,
    edited_decision: EditedDocuments,
) -> (Option<Value>, &'static str) {
    match kind {
        RemovePreviewKind::HomePack => (
            Some(json!({"argv": ["pack", "remove", coordinate]})),
            "Removes the installed home pack, its plugins and cached assets, and any archive nothing else uses; --with-collections and --edited apply only to documents packs.",
        ),
        RemovePreviewKind::Documents {
            collections_available,
            has_edited_documents,
        } => {
            let apply_with = (!with_collections || collections_available).then(|| {
                let mut apply_argv = vec!["pack", "remove", coordinate];
                if with_collections {
                    apply_argv.push("--with-collections");
                }
                let apply_edited = match edited_decision {
                    EditedDocuments::Keep => Some("keep"),
                    EditedDocuments::Overwrite => Some("overwrite"),
                    EditedDocuments::Refuse => has_edited_documents.then_some("keep"),
                };
                match apply_edited {
                    Some(decision) => json!({"argv": apply_argv, "options": {"edited": decision}}),
                    None => json!({"argv": apply_argv}),
                }
            });
            let effect = if !with_collections {
                "Removes the documents the pack created; its collections and their documents stay unless --with-collections is added, which does what with_collections lists."
            } else if collections_available {
                "Removes the documents the pack created and empties and removes each removable: true collection listed in with_collections; collections still referenced elsewhere stay."
            } else {
                "Would be refused and remove nothing because the pack's declared collections cannot be read; remove without --with-collections to delete only the pack's documents."
            };
            (apply_with, effect)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_remove_plan_omits_apply_with_when_with_collections_is_unavailable() {
        let (apply_with, effect) = preview_remove_plan(
            "acme/demo",
            RemovePreviewKind::Documents {
                collections_available: false,
                has_edited_documents: false,
            },
            true,
            EditedDocuments::Refuse,
        );
        assert_eq!(apply_with, None);
        assert!(effect.contains("Would be refused"), "{effect}");

        let (apply_without, _) = preview_remove_plan(
            "acme/demo",
            RemovePreviewKind::Documents {
                collections_available: false,
                has_edited_documents: false,
            },
            false,
            EditedDocuments::Refuse,
        );
        assert_eq!(
            apply_without,
            Some(json!({"argv": ["pack", "remove", "acme/demo"]}))
        );

        let (apply_with_ready, effect_ready) = preview_remove_plan(
            "acme/demo",
            RemovePreviewKind::Documents {
                collections_available: true,
                has_edited_documents: true,
            },
            true,
            EditedDocuments::Overwrite,
        );
        assert_eq!(
            apply_with_ready,
            Some(json!({
                "argv": ["pack", "remove", "acme/demo", "--with-collections"],
                "options": {"edited": "overwrite"},
            }))
        );
        assert!(effect_ready.contains("removable: true"), "{effect_ready}");

        let (home_apply, home_effect) = preview_remove_plan(
            "acme/demo",
            RemovePreviewKind::HomePack,
            true,
            EditedDocuments::Keep,
        );
        assert_eq!(
            home_apply,
            Some(json!({"argv": ["pack", "remove", "acme/demo"]}))
        );
        assert!(
            home_effect.contains("home pack")
                && home_effect.contains("--with-collections")
                && home_effect.contains("--edited")
                && !home_effect.contains("empties and removes"),
            "{home_effect}"
        );
    }
}
