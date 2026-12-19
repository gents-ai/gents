//! Sidecar dispatcher for `gents __desktop-op`.
//!
//! Executes pack management, dynamic workflow promotion, and standard-home
//! provisioning for the thin desktop client without duplicating `gents-pack`,
//! `afterburner`, `oxc`, `gents-core-packs`, or the full runtime into the
//! desktop binary.

use gents_pack::pack::{EditedDocumentRefusal, PackChangeError, PackChangeSurface};
use gents_protocol::desktop_op::{DesktopOpRequest, DesktopOpResponse};
use gents_protocol::operations::pack::hosted::HostedInstallFailure;
use gents_protocol::operations::pack::{
    PackInstallRefusal, PackInstallRefusalClass, PackOperationError,
};
use gents_protocol::operations::skill::SkillFileView;
use gents_service::args::ToolCeilingArg;
use gents_store::local::store_key::StoreKeyCustodyChoice;
use serde_json::{json, Value};

use crate::pack::update::outdated_packs_with_installed;
use crate::packs::{self, PackInstall};
use crate::server_host::{ensure_standard_home, ProvisionOptions};

fn parse_tool_ceiling(value: &str) -> anyhow::Result<ToolCeilingArg> {
    match value {
        "meta_only" | "meta-only" | "minimal" => Ok(ToolCeilingArg::MetaOnly),
        "readonly" => Ok(ToolCeilingArg::Readonly),
        "readwrite" | "yolo" => Ok(ToolCeilingArg::Readwrite),
        other => anyhow::bail!("unsupported tool_ceiling {other:?}"),
    }
}

fn parse_store_key_custody(value: &str) -> anyhow::Result<StoreKeyCustodyChoice> {
    match value {
        "keychain" => Ok(StoreKeyCustodyChoice::Keychain),
        "file" => Ok(StoreKeyCustodyChoice::File),
        other => anyhow::bail!("unsupported store_key_custody {other:?}"),
    }
}

/// An install's refusal as the desktop install review asks about it, matched by
/// variant; any other failure is its text.
pub fn install_failed(
    error: PackChangeError,
    surface: PackChangeSurface,
) -> (String, Option<PackInstallRefusal>) {
    let edited = |documents: EditedDocumentRefusal| PackInstallRefusal {
        class: PackInstallRefusalClass::DocumentsEdited,
        sentence: documents.message_for_surface(surface),
        coordinate: Some(documents.coordinate),
        named: documents.named,
        unnamed: documents.unnamed,
    };
    let asks = |class, sentence: &str| PackInstallRefusal {
        class,
        coordinate: None,
        named: Vec::new(),
        unnamed: 0,
        sentence: sentence.to_owned(),
    };
    let refusal = match &error {
        PackChangeError::Edited {
            coordinate,
            edited: names,
        } => Some(edited(EditedDocumentRefusal {
            coordinate: coordinate.clone(),
            named: names.clone(),
            unnamed: 0,
        })),
        PackChangeError::Hosted(refused)
            if refused.class == HostedInstallFailure::DocumentsEdited =>
        {
            Some(match &refused.documents {
                Some(documents) => edited(documents.clone()),
                None => asks(
                    PackInstallRefusalClass::DocumentsEdited,
                    &refused.message_for_surface(surface),
                ),
            })
        }
        PackChangeError::Grant(
            gents_pack::plugin::authority::GrantError::Ungranted { .. }
            | gents_pack::plugin::authority::GrantError::PrivilegedTools { .. },
        ) => Some(asks(
            PackInstallRefusalClass::AuthorityRequired,
            "Allow the requested access in this install review.",
        )),
        PackChangeError::Refused {
            error: PackOperationError::DigestChanged { .. },
            ..
        } => Some(asks(
            PackInstallRefusalClass::DigestChanged,
            "The pack changed since it was reviewed. Review it again.",
        )),
        _ => None,
    };
    let message = match &refusal {
        Some(refusal) => refusal.sentence.clone(),
        None => match &error {
            PackChangeError::Differing { .. } | PackChangeError::Hosted(_) => {
                error.message_for_surface(surface)
            }
            _ => format!("{error:#}"),
        },
    };
    (message, refusal)
}

fn from_anyhow(result: anyhow::Result<Value>) -> DesktopOpResponse {
    match result {
        Ok(value) => DesktopOpResponse::Ok { value },
        Err(error) => DesktopOpResponse::Error {
            message: format!("{error:#}"),
            pack_refusal: None,
        },
    }
}

fn from_pack_change(result: Result<Value, PackChangeError>) -> DesktopOpResponse {
    match result {
        Ok(value) => DesktopOpResponse::Ok { value },
        Err(error) => {
            let (message, pack_refusal) = install_failed(error, PackChangeSurface::Desktop);
            DesktopOpResponse::Error {
                message,
                pack_refusal,
            }
        }
    }
}

async fn run_pinned<F, Fut>(edge: &edge::Edge, operation: F) -> DesktopOpResponse
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = DesktopOpResponse> + 'static,
{
    match edge
        .spawn_pinned(operation)
        .within(std::time::Duration::MAX)
        .await
    {
        Ok(response) => response,
        Err(error) => DesktopOpResponse::Error {
            message: format!("the pack operation stopped: {error}"),
            pack_refusal: None,
        },
    }
}

pub async fn execute(edge: &edge::Edge, request: DesktopOpRequest) -> DesktopOpResponse {
    match request {
        DesktopOpRequest::EnsureStandardHome {
            home,
            desktop_root,
            node_name,
            tool_ceiling,
            tool_root,
            store_key_custody,
            default_packs,
            registry,
        } => {
            let tool_ceiling = match parse_tool_ceiling(&tool_ceiling) {
                Ok(value) => value,
                Err(error) => return from_anyhow(Err(error)),
            };
            let store_key_custody = match parse_store_key_custody(&store_key_custody) {
                Ok(value) => value,
                Err(error) => return from_anyhow(Err(error)),
            };
            from_anyhow(
                ensure_standard_home(
                    edge,
                    ProvisionOptions {
                        home,
                        desktop_root,
                        node_name,
                        tool_ceiling,
                        tool_root,
                        store_key_custody,
                        default_packs,
                        registry,
                    },
                )
                .await
                .map(|()| Value::Null),
            )
        }
        DesktopOpRequest::SkillFileRead { contents } => {
            let reading = gents_documents::skills::read_skill_file(&contents);
            from_anyhow(
                serde_json::to_value(SkillFileView {
                    name: reading.frontmatter.name,
                    description: reading.frontmatter.description,
                    instructions: reading.instructions,
                    warnings: reading.problems.iter().map(ToString::to_string).collect(),
                })
                .map_err(anyhow::Error::from),
            )
        }
        DesktopOpRequest::PackInstalled {
            home,
            node_installed,
            registry,
        } => {
            run_pinned(edge, move || async move {
                let result = match (home, node_installed) {
                    (Some(home), None) => packs::installed(home, registry).await,
                    (home, node_installed) => outdated_packs_with_installed(
                        home.as_deref(),
                        node_installed.unwrap_or_default(),
                        registry.as_deref(),
                    )
                    .await
                    .map(|packs| json!({ "packs": packs })),
                };
                from_anyhow(result)
            })
            .await
        }
        DesktopOpRequest::PackSearch {
            home,
            registry,
            query,
            page,
        } => {
            run_pinned(edge, move || async move {
                from_anyhow(packs::search(home, registry, query, page.max(1)).await)
            })
            .await
        }
        DesktopOpRequest::PackInfo {
            home,
            registry,
            package,
        } => {
            run_pinned(edge, move || async move {
                from_anyhow(packs::info(home, registry, package).await)
            })
            .await
        }
        DesktopOpRequest::CorePacks { home } => {
            run_pinned(edge, move || async move {
                from_anyhow(packs::core_packs(home).await)
            })
            .await
        }
        DesktopOpRequest::EnableCorePacks { home, packs: names } => {
            run_pinned(edge, move || async move {
                from_anyhow(packs::enable_core_packs(home, names).await)
            })
            .await
        }
        DesktopOpRequest::PackInstall {
            home,
            package,
            registry,
            inference_slots,
            edited,
            grant_authority,
            preview,
            expect_digest,
            root_agents,
        } => {
            run_pinned(edge, move || async move {
                from_pack_change(
                    packs::install(
                        home,
                        PackInstall {
                            package,
                            registry,
                            inference_slots,
                            edited,
                            grant_authority,
                            preview,
                            expect_digest,
                            root_agents,
                        },
                    )
                    .await,
                )
            })
            .await
        }
        DesktopOpRequest::PackUpdate {
            home,
            package,
            registry,
            edited,
        } => {
            run_pinned(edge, move || async move {
                from_pack_change(packs::update(home, package, registry, edited).await)
            })
            .await
        }
        DesktopOpRequest::PackRemove {
            home,
            package,
            edited,
        } => {
            run_pinned(edge, move || async move {
                from_pack_change(packs::remove(home, package, edited).await)
            })
            .await
        }
        DesktopOpRequest::PackLogin {
            home,
            registry,
            token,
        } => {
            run_pinned(edge, move || async move {
                from_anyhow(packs::login(home, registry, token).await)
            })
            .await
        }
        DesktopOpRequest::PackLogout { home, registry } => {
            run_pinned(edge, move || async move {
                from_anyhow(packs::logout(home, registry).await)
            })
            .await
        }
        DesktopOpRequest::PackWhoami { home, registry } => {
            run_pinned(edge, move || async move {
                from_anyhow(packs::whoami(home, registry).await)
            })
            .await
        }
        DesktopOpRequest::PackPluginSlots { home } => {
            run_pinned(edge, move || async move {
                from_anyhow(packs::plugin_slots(home).await)
            })
            .await
        }
        DesktopOpRequest::PackPluginBind {
            home,
            plugin,
            profile,
        } => {
            run_pinned(edge, move || async move {
                from_anyhow(packs::bind_plugin_slot(home, plugin, profile).await)
            })
            .await
        }
        DesktopOpRequest::PackWire {
            home,
            plugin,
            agent,
            targets_from,
            remove,
            preview,
        } => {
            run_pinned(edge, move || async move {
                from_anyhow(packs::wire(home, plugin, agent, targets_from, remove, preview).await)
            })
            .await
        }
        DesktopOpRequest::PackWireSources { home } => {
            run_pinned(edge, move || async move {
                from_anyhow(packs::wire_sources(home).await)
            })
            .await
        }
        DesktopOpRequest::DynamicWorkflows { home } => {
            run_pinned(edge, move || async move {
                from_anyhow(packs::dynamic_workflows(home).await)
            })
            .await
        }
        DesktopOpRequest::DynamicWorkflow { home, selector } => {
            run_pinned(edge, move || async move {
                from_anyhow(packs::dynamic_workflow(home, selector).await)
            })
            .await
        }
        DesktopOpRequest::PromoteWorkflow {
            home,
            selector,
            name,
            agent,
        } => {
            run_pinned(edge, move || async move {
                from_anyhow(packs::promote(home, selector, name, agent).await)
            })
            .await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_pack::pack::HostedRefusal;
    use gents_protocol::operations::pack::hosted::HostedInstallOutcome;

    #[test]
    fn local_and_hosted_edited_refusals_reach_the_review_typed() {
        for hosted in [false, true] {
            let documents = EditedDocumentRefusal {
                coordinate: "fixture/root".into(),
                named: vec!["Tools/literal-tools".into()],
                unnamed: if hosted { 2 } else { 0 },
            };
            let expected = documents.message_for_surface(PackChangeSurface::Desktop);
            let input = if hosted {
                PackChangeError::Hosted(HostedRefusal::new(
                    HostedInstallFailure::DocumentsEdited,
                    HostedInstallOutcome::NotInstalled,
                    Some(documents.message_for_surface(PackChangeSurface::Hosted)),
                    Some(documents.clone()),
                ))
            } else {
                PackChangeError::Edited {
                    coordinate: documents.coordinate.clone(),
                    edited: documents.named.clone(),
                }
            };
            let (message, refusal) = install_failed(input, PackChangeSurface::Desktop);
            let refusal = refusal.unwrap();
            assert_eq!(refusal.class, PackInstallRefusalClass::DocumentsEdited);
            assert_eq!(
                (&refusal.named, refusal.unnamed),
                (&documents.named, documents.unnamed)
            );
            assert_eq!(refusal.sentence, expected);
            assert_eq!(message, expected);
            for cli in ["--overwrite", "gents config", "the runtime refused"] {
                assert!(!expected.contains(cli), "{expected}");
            }
        }
    }

    #[test]
    fn a_refusal_is_classified_by_variant_never_by_its_text() {
        let (_message, refusal) = install_failed(
            PackChangeError::Other(anyhow::anyhow!(
                "--overwrite documents_edited not the expected --grant-authority"
            )),
            PackChangeSurface::Desktop,
        );
        assert!(refusal.is_none());
        let (_message, digest) = install_failed(
            PackChangeError::Refused {
                error: PackOperationError::DigestChanged {
                    expected: "sha256:a".into(),
                    resolved: "sha256:b".into(),
                },
                next: "preview".into(),
            },
            PackChangeSurface::Desktop,
        );
        assert_eq!(
            digest.unwrap().class,
            PackInstallRefusalClass::DigestChanged
        );
    }

    #[nuclei::test]
    async fn skill_file_read_parses_frontmatter_and_body() {
        let edge = gents_store::test_support::test_edge();
        let response = execute(
            &edge,
            DesktopOpRequest::SkillFileRead {
                contents: "---\nname: release-notes\ndescription: Drafts release notes\n---\n\n## Steps\n\nRead the log.\n"
                    .into(),
            },
        )
        .await;
        let DesktopOpResponse::Ok { value } = response else {
            panic!("expected Ok from SkillFileRead, got {response:?}");
        };
        assert_eq!(
            serde_json::from_value::<SkillFileView>(value).unwrap(),
            SkillFileView {
                name: Some("release-notes".into()),
                description: Some("Drafts release notes".into()),
                instructions: "## Steps\n\nRead the log.".into(),
                warnings: Vec::new(),
            }
        );

        let malformed = "---\nname: release-notes\n\n## Steps\n";
        let response = execute(
            &edge,
            DesktopOpRequest::SkillFileRead {
                contents: malformed.into(),
            },
        )
        .await;
        let DesktopOpResponse::Ok { value } = response else {
            panic!("expected Ok from SkillFileRead, got {response:?}");
        };
        let view = serde_json::from_value::<SkillFileView>(value).unwrap();
        assert_eq!(view.instructions, malformed.trim());
        assert_eq!(view.name, None);
        assert!(
            !view.warnings.is_empty(),
            "malformed frontmatter must report warnings, got {view:?}"
        );
    }

    #[nuclei::test]
    async fn desktop_op_plugin_slots_and_logout_dispatch_through_owners() {
        let edge = gents_store::test_support::test_edge();
        let home = tempfile::tempdir().unwrap();
        let DesktopOpResponse::Ok { value } = execute(
            &edge,
            DesktopOpRequest::PackPluginSlots {
                home: home.path().to_path_buf(),
            },
        )
        .await
        else {
            panic!("expected Ok from PackPluginSlots");
        };
        assert_eq!(value["plugins"].as_array().map(Vec::len), Some(0));
        assert_eq!(value["profiles"].as_array().map(Vec::len), Some(0));

        let DesktopOpResponse::Ok { value } = execute(
            &edge,
            DesktopOpRequest::PackLogout {
                home: home.path().to_path_buf(),
                registry: Some("https://registry.example".into()),
            },
        )
        .await
        else {
            panic!("expected Ok from PackLogout");
        };
        assert_eq!(value["registry"], "https://registry.example");
        assert_eq!(value["signed_out"], false);
    }

    #[nuclei::test]
    async fn pack_installed_without_connected_core_reads_node_pack_installations() {
        let edge = gents_store::test_support::test_edge();
        let home = tempfile::tempdir().unwrap();
        let desktop_root = tempfile::tempdir().unwrap();
        let response = execute(
            &edge,
            DesktopOpRequest::EnsureStandardHome {
                home: home.path().to_path_buf(),
                desktop_root: desktop_root.path().to_path_buf(),
                node_name: "default".into(),
                tool_ceiling: "readonly".into(),
                tool_root: None,
                store_key_custody: "file".into(),
                default_packs: false,
                registry: None,
            },
        )
        .await;
        assert!(
            matches!(response, DesktopOpResponse::Ok { .. }),
            "expected Ok from EnsureStandardHome, got {response:?}"
        );

        let init: Value = serde_json::from_slice(
            &std::fs::read(gents_store::local::home::init_config_path(home.path())).unwrap(),
        )
        .unwrap();
        let node_did = init["node_did"].as_str().unwrap().to_owned();
        let scope = crate::args::ScopeArgs {
            home: Some(home.path().to_path_buf()),
            graphql: None,
            node_did: None,
        };
        let (access, owner) = crate::pack::resolve_scope_owner(&scope).await.unwrap();
        assert_eq!(owner, node_did);
        for (coordinate, version, digest_char) in [
            ("acme/doc_only_pack", "1.2.3", "a"),
            ("acme/versioned_pack", "2.0.0", "b"),
        ] {
            let input = json!({
                "node_did": owner,
                "coordinate": coordinate,
                "version": version,
                "digest": format!("sha256:{}", digest_char.repeat(64)),
                "explicit": true,
                "plugin_store": false,
            });
            access
                .transact_write("test.pack_installation.create", |txn| {
                    let input = &input;
                    Box::pin(async move {
                        txn.execute_client_signed_create(
                            "mutation($input: PackInstallationMutationInputArg!) { create_PackInstallation(input: $input) { _docID } }",
                            &json!({ "input": input }),
                            gents_protocol::schemas::PACK_INSTALLATION,
                        )
                        .await
                        .map(|_| ())
                    })
                })
                .await
                .unwrap();
        }
        if let Some(node) = access.local_node() {
            node.shutdown().await.unwrap();
        }
        drop(access);

        gents_pack::pack::write_home_install(
            home.path(),
            &gents_pack::pack::HomePackInstall {
                coordinate: "acme/versioned_pack".into(),
                version: "1.0.0".into(),
                digest: format!("sha256:{}", "c".repeat(64)),
                has_documents: true,
                assets: "packs/versioned_pack".into(),
                plugins: Vec::new(),
                dependency_assets: Vec::new(),
                installed_via: None,
                installed_at: "2026-01-01T00:00:00Z".into(),
                source: None,
                source_history: Vec::new(),
                created_collections: Vec::new(),
                pack_identity: Default::default(),
            },
        )
        .unwrap();

        let response = execute(
            &edge,
            DesktopOpRequest::PackInstalled {
                home: Some(home.path().to_path_buf()),
                node_installed: None,
                registry: Some("http://127.0.0.1:1".into()),
            },
        )
        .await;
        let DesktopOpResponse::Ok { value } = response else {
            panic!("expected Ok from PackInstalled with node_installed: None, got {response:?}");
        };
        let packs = value["packs"].as_array().expect("packs array");
        assert!(
            packs
                .iter()
                .any(|pack| pack["pack"] == "acme/doc_only_pack" && pack["installed"] == "1.2.3"),
            "expected node-only PackInstallation to be returned, got: {packs:?}"
        );
        assert!(
            packs
                .iter()
                .any(|pack| pack["pack"] == "acme/versioned_pack" && pack["installed"] == "2.0.0"),
            "expected node PackInstallation version 2.0.0 to take precedence over filesystem version 1.0.0, got: {packs:?}"
        );
    }

    #[nuclei::test]
    async fn desktop_onboarding_owns_local_runtime_as_native_admin_even_with_stale_cli_key() {
        let edge = gents_store::test_support::test_edge();
        let home = tempfile::tempdir().unwrap();
        let desktop_root = tempfile::tempdir().unwrap();
        let desktop_paths =
            gents_store::client_journal::paths::DesktopPaths::from_root(desktop_root.path());
        let stale_cli_paths = desktop_paths.cli_client();
        stale_cli_paths.ensure_root_dirs().await.unwrap();
        let stale_cli =
            gents_store::client_journal::principal_identity::PrincipalIdentity::load_or_create(
                &stale_cli_paths,
            )
            .await
            .unwrap();

        let response = execute(
            &edge,
            DesktopOpRequest::EnsureStandardHome {
                home: home.path().to_path_buf(),
                desktop_root: desktop_root.path().to_path_buf(),
                node_name: "Mandrake".into(),
                tool_ceiling: "readonly".into(),
                tool_root: None,
                store_key_custody: "file".into(),
                default_packs: false,
                registry: None,
            },
        )
        .await;
        assert!(
            matches!(response, DesktopOpResponse::Ok { .. }),
            "expected Ok from EnsureStandardHome, got {response:?}"
        );

        let recorded = gents_store::local::home::recorded_client_identity(home.path())
            .expect("init.json must record client_identity");
        assert_eq!(
            std::fs::canonicalize(&recorded).unwrap(),
            std::fs::canonicalize(desktop_paths.root()).unwrap()
        );
        let desktop_identity =
            gents_store::client_journal::principal_identity::PrincipalIdentity::load_existing(
                &desktop_paths,
            )
            .expect("Desktop principal must be created by onboarding");
        assert_ne!(desktop_identity.did(), stale_cli.did());
        let resolved_cli = gents_service::home_state::client_identity_for(home.path())
            .await
            .unwrap();
        assert_eq!(
            resolved_cli.did(),
            desktop_identity.did(),
            "CLI commands targeting this home must share Desktop's User DID"
        );

        let scope = crate::args::ScopeArgs {
            home: Some(home.path().to_path_buf()),
            graphql: None,
            node_did: None,
        };
        let (access, _owner) = crate::pack::resolve_scope_owner(&scope).await.unwrap();
        assert_eq!(access.actor_did().as_deref(), Some(desktop_identity.did()));
        let node = access.local_node().expect("local home node");
        let desktop_did = identity::Did::new(desktop_identity.did()).unwrap();
        let stale_cli_did = identity::Did::new(stale_cli.did()).unwrap();
        assert_eq!(
            node.nac_manager().owner().await.as_ref(),
            Some(&desktop_did),
            "Desktop principal must be the NAC owner of the local runtime it created"
        );
        assert!(
            node.nac_manager().is_admin(&desktop_did).await.unwrap(),
            "Desktop principal must be NAC admin of the local runtime it created"
        );
        assert!(
            !node.nac_manager().is_admin(&stale_cli_did).await.unwrap(),
            "stale desktop/cli principal must not own the new runtime"
        );
        node.shutdown().await.unwrap();
    }
}
