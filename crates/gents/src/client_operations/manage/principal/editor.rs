#[cfg(test)]
use anyhow::Result;
pub use gents_observe::client_operations::manage::principal::editor::*;
#[cfg(test)]
use gents_store::config_client::ConfigAccess;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client_test_support::ServedRuntimeHome;
    use anyhow::Context;
    use gents_documents::patch::SelfConfigTarget;
    use gents_documents::{apply_desired_state_plan, DesiredStateApplyPlan};
    use gents_inference::backends::rotation::BackendRotation;
    use serde_json::{json, Map, Value};

    /// The runtime and the User's access to it, with one API-key backend.
    async fn fixture() -> Result<(ServedRuntimeHome, ConfigAccess)> {
        let runtime = ServedRuntimeHome::start().await;
        let editor = runtime.node_did();
        let config = serde_json::from_value(json!({
            "node": {"node_did":editor},
            "inference_backends": [{"node_did":editor,"backend_id":"backend","name":"Original",
                "provider_kind":"OpenAiCompatible","endpoint":"http://localhost:8000/v1",
                "auth":{"kind":"api_key","key":"private-test-credential"}}]
        }))?;
        let plan = DesiredStateApplyPlan::from_node_export_config(&config)?;
        let access = runtime.user_access();
        access
            .transact_write("test.editor.seed", |txn| {
                let plan = &plan;
                Box::pin(async move {
                    apply_desired_state_plan(
                        txn,
                        plan,
                        &gents_inference::resolved::ProviderProfilePolicy,
                    )
                    .await?;
                    Ok::<_, anyhow::Error>(())
                })
            })
            .await?;
        Ok((runtime, access))
    }

    #[nuclei::test]
    async fn config_editor_saves_canonical_fields_and_retains_private_authentication() -> Result<()>
    {
        let (runtime, access) = fixture().await?;
        let editor = runtime.node_did();
        let original = read_config_editor_on(
            &access,
            editor,
            SelfConfigTarget::InferenceBackend,
            "backend",
        )
        .await?;
        assert!(!original.content.contains("private-test-credential"));
        let mut content: Map<String, Value> = serde_json::from_str(&original.content)?;
        assert!(!content.contains_key("auth"));
        assert!(!content.contains_key("node_did"));
        content.insert("name".into(), json!("Updated"));
        let saved = save_config_editor_on(
            &access,
            editor,
            SelfConfigTarget::InferenceBackend,
            "backend",
            &original.revision,
            &serde_json::to_string(&content)?,
        )
        .await?
        .context("saved projection")?;
        assert_eq!(saved.revision.document_id, original.revision.document_id);
        assert_ne!(
            saved.revision.composite_cid,
            original.revision.composite_cid
        );
        access
            .transact_readonly("test.editor.verify", |txn| {
                Box::pin(async move {
                    let (_, value) =
                        read_in_txn(txn, editor, SelfConfigTarget::InferenceBackend, "backend")
                            .await?;
                    assert_eq!(value["name"], "Updated");
                    assert_eq!(value["auth"]["kind"], "credential");
                    assert!(value["auth"].get("key").is_none());
                    Ok::<_, anyhow::Error>(())
                })
            })
            .await?;
        let mut private = content.clone();
        private.insert("auth".into(), json!({"kind":"unauthenticated"}));
        assert!(save_config_editor_on(
            &access,
            editor,
            SelfConfigTarget::InferenceBackend,
            "backend",
            &saved.revision,
            &serde_json::to_string(&private)?
        )
        .await
        .is_err());
        let after = read_config_editor_on(
            &access,
            editor,
            SelfConfigTarget::InferenceBackend,
            "backend",
        )
        .await?;
        assert_eq!(saved.revision, after.revision);
        Ok(())
    }

    #[nuclei::test]
    async fn config_editor_allows_only_one_writer_from_the_same_revision() -> Result<()> {
        let (runtime, access) = fixture().await?;
        let editor = runtime.node_did();
        let original = read_config_editor_on(
            &access,
            editor,
            SelfConfigTarget::InferenceBackend,
            "backend",
        )
        .await?;
        let first = original.content.replace("Original", "First editor");
        let second = original.content.replace("Original", "Second editor");
        let (first, second) = nuclei::join!(
            save_config_editor_on(
                &access,
                editor,
                SelfConfigTarget::InferenceBackend,
                "backend",
                &original.revision,
                &first
            ),
            save_config_editor_on(
                &access,
                editor,
                SelfConfigTarget::InferenceBackend,
                "backend",
                &original.revision,
                &second
            ),
        );
        assert_ne!(first.is_ok(), second.is_ok(), "exactly one editor may save");
        let conflict = first.err().or_else(|| second.err()).unwrap();
        assert!(
            conflict.to_string().contains("Configuration changed"),
            "{conflict:#}"
        );
        let current = read_config_editor_on(
            &access,
            editor,
            SelfConfigTarget::InferenceBackend,
            "backend",
        )
        .await?;
        assert_ne!(current.revision, original.revision);
        Ok(())
    }

    #[nuclei::test]
    async fn config_editor_native_authentication_rejects_stale_edits_and_retains_public_settings(
    ) -> Result<()> {
        let (runtime, access) = fixture().await?;
        let editor = runtime.node_did();
        let (revision, original) =
            read_backend_authentication_on(&access, editor, "backend").await?;
        let replacement = gents_documents::BackendAuth::ApiKey {
            key: "replacement-private-key".into(),
        };
        save_backend_authentication_on(&access, editor, "backend", &revision, &replacement).await?;
        let (current, saved) = read_backend_authentication_on(&access, editor, "backend").await?;
        assert!(matches!(
            saved.auth,
            gents_documents::BackendAuth::Credential { .. }
        ));
        let stored = saved.auth.clone();
        assert_ne!(
            stored, original.auth,
            "the replacement is a new credential version"
        );
        assert_eq!(saved.endpoint, original.endpoint);
        assert_eq!(saved.name, original.name);
        assert!(save_backend_authentication_on(
            &access,
            editor,
            "backend",
            &revision,
            &gents_documents::BackendAuth::Unauthenticated
        )
        .await
        .is_err());
        let (unchanged, saved) = read_backend_authentication_on(&access, editor, "backend").await?;
        assert_eq!(current, unchanged);
        // The rejected edit leaves the credential that stores the replacement.
        assert_eq!(saved.auth, stored);
        let public = read_config_editor_on(
            &access,
            editor,
            SelfConfigTarget::InferenceBackend,
            "backend",
        )
        .await?;
        assert!(!public.content.contains("replacement-private-key"));
        Ok(())
    }

    async fn claude_backend(access: &ConfigAccess, editor: &str) -> Result<()> {
        let backend: gents_documents::InferenceBackend = serde_json::from_value(json!({
            "node_did":editor,"backend_id":"claude","name":"Claude",
            "provider_kind":"ClaudeCliSubscription","endpoint":"claude-cli://subscription",
            "auth":{"kind":"node_oauth"}
        }))?;
        gents_documents::write_inference_backend_document(
            access,
            &backend,
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await?;
        Ok(())
    }

    #[nuclei::test]
    async fn backend_rotation_round_trips_and_keeps_the_other_fields() -> Result<()> {
        let (runtime, access) = fixture().await?;
        let editor = runtime.node_did();
        claude_backend(&access, editor).await?;
        let did = editor;
        let (revision, before) = read_backend_authentication_on(&access, did, "claude").await?;
        let pool = set_backend_rotation_on(
            &access,
            did,
            "claude",
            Some(&revision),
            BackendRotation::Pool {
                allow_overage: Some(true),
            },
        )
        .await?;
        assert_eq!(
            pool.backend.auth,
            gents_documents::BackendAuth::NodeOAuthPool {
                allow_overage: true
            }
        );
        let (revision, stored) = read_backend_authentication_on(&access, did, "claude").await?;
        assert_eq!(stored.auth, pool.backend.auth);
        assert_eq!(stored.endpoint, before.endpoint);
        assert_eq!(stored.name, before.name);
        let kept = set_backend_rotation_on(
            &access,
            did,
            "claude",
            Some(&revision),
            BackendRotation::Pool {
                allow_overage: None,
            },
        )
        .await?;
        assert_eq!(kept.backend.auth.pool_allow_overage(), Some(true));
        let (revision, _) = read_backend_authentication_on(&access, did, "claude").await?;
        let single = set_backend_rotation_on(
            &access,
            did,
            "claude",
            Some(&revision),
            BackendRotation::Single,
        )
        .await?;
        assert_eq!(
            single.backend.auth,
            gents_documents::BackendAuth::NodeOAuth { account_ref: None }
        );
        assert!(single.members.is_empty());
        Ok(())
    }

    #[nuclei::test]
    async fn backend_rotation_refuses_a_stale_revision_and_changes_nothing() -> Result<()> {
        let (runtime, access) = fixture().await?;
        let editor = runtime.node_did();
        claude_backend(&access, editor).await?;
        let did = editor;
        let (stale, _) = read_backend_authentication_on(&access, did, "claude").await?;
        set_backend_rotation_on(
            &access,
            did,
            "claude",
            None,
            BackendRotation::Pool {
                allow_overage: None,
            },
        )
        .await?;
        let error = set_backend_rotation_on(
            &access,
            did,
            "claude",
            Some(&stale),
            BackendRotation::Single,
        )
        .await
        .unwrap_err();
        assert!(
            error.to_string().contains("Configuration changed"),
            "{error:#}"
        );
        let (_, stored) = read_backend_authentication_on(&access, did, "claude").await?;
        assert_eq!(stored.auth.pool_allow_overage(), Some(false));
        Ok(())
    }

    #[nuclei::test]
    async fn backend_rotation_refuses_a_backend_that_cannot_rotate() -> Result<()> {
        let (runtime, access) = fixture().await?;
        let editor = runtime.node_did();
        let did = editor;
        let (revision, _) = read_backend_authentication_on(&access, did, "backend").await?;
        let error = set_backend_rotation_on(
            &access,
            did,
            "backend",
            Some(&revision),
            BackendRotation::Pool {
                allow_overage: None,
            },
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("subscription"), "{error:#}");
        let (after, stored) = read_backend_authentication_on(&access, did, "backend").await?;
        assert_eq!(after, revision);
        assert!(matches!(
            stored.auth,
            gents_documents::BackendAuth::Credential { .. }
        ));
        let missing =
            set_backend_rotation_on(&access, did, "absent", None, BackendRotation::Single)
                .await
                .unwrap_err();
        assert!(
            missing.to_string().contains("does not exist"),
            "{missing:#}"
        );
        Ok(())
    }
}

#[cfg(test)]
mod conformance {
    use super::*;
    use gents_documents::patch::SelfConfigTarget;

    #[test]
    fn revision_matching_matches_lean() {
        let revision = |value: &gents_lean_vocab::families::client_settings_revisions::Revision| {
            ConfigEditorRevision {
                document_id: value.document.to_string(),
                composite_cid: value.composite.to_string(),
            }
        };
        gents_lean_vocab::families::client_settings_revisions::replay(|i| {
            gents_lean_vocab::families::client_settings_revisions::RevisionOutput {
                matches: revision_matches(
                    i.expected.as_ref().map(revision).as_ref(),
                    i.current.as_ref().map(revision).as_ref(),
                ),
            }
        });
    }

    #[test]
    fn editable_fields_match_lean() {
        gents_lean_vocab::families::client_settings_fields::replay(|i| {
            let target = SelfConfigTarget::from_collection_name(&i.collection).unwrap();
            gents_lean_vocab::families::client_settings_fields::FieldsOutput {
                editable: editable_fields(target)
                    .into_iter()
                    .map(str::to_owned)
                    .collect(),
            }
        });
    }

    #[test]
    fn saved_projection_adoption_matches_lean() {
        gents_lean_vocab::families::client_shell_settings_adopt_saved_projection::replay(|i| {
            adopt_saved_projection(i.read_succeeded, i.physical_matches, i.content_matches)
        });
    }
}
