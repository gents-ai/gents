use std::sync::Arc;

use crate::plugin::executor::PluginExecutor;
use crate::plugin::tool::PluginTool;
pub use crate::test_support::host_call_plugin_wat;
use gents_documents::PluginToolRef;
use gents_loop::tool::ToolDyn;
use gents_pack::plugin::store::{self, InstalledPlugin};
pub use gents_pack::plugin::test_fixtures::{
    asking_plugin_wat, installed_echo, installed_plugin, ECHO_WAT,
};

#[test]
fn staged_plugin_resolution_conforms_to_lean() {
    let (home, _) = installed_echo();
    let executor = PluginExecutor::new(Some(home.path().to_owned()));
    gents_lean_vocab::families::contracts_pack_installation_wire_lock_resolution::replay(|i| {
        let _stage = i.held.then(|| store::try_lock_store(home.path()).unwrap());
        gents_lean_vocab::families::contracts_pack_installation_wire_lock_resolution::WireLockResolution {
            resolve_allowed: executor.resolve("team/plugin", None).is_ok(),
        }
    });
}

#[test]
fn own_folder_grant_conforms_to_lean() {
    use crate::plugin::executor::BindContext;
    use gents_lean_vocab::families::pack_allowed_folders_fixture_grant as family;
    use gents_pack::pack::BindAccess;
    use gents_pack::plugin::allowed::ReleaseDigests;

    #[derive(serde::Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum Target {
        OwnFolder,
        InsideOwnFolder,
        OutsideOwnFolder,
        InsideGentsHome,
    }

    const RELEASE: &str = "sha256:release-pack";
    let (_plugins, record) = installed_echo();
    family::replay::<BindAccess, Target>(|input| {
        let world = tempfile::tempdir().unwrap();
        let root = world.path().canonicalize().unwrap();
        let user_home = root.join("home").join("user");
        let gents_home = user_home.join(".gents");
        let own = root.join("work").join("engineer");
        let other = root.join("work").join("other");
        let keys = gents_home.join("keys");
        for dir in [&own, &other, &keys] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(own.join("chart.svg"), "<svg/>").unwrap();
        let executor = PluginExecutor::new(Some(gents_home.clone()))
            .with_release(ReleaseDigests::from_digests([RELEASE]));
        let mut record = record.clone();
        let pack = if input.release {
            RELEASE
        } else {
            "sha256:registry-pack"
        };
        record.owner_pack_digest = Some(pack.to_owned());
        let context = BindContext {
            workdir: Some(&own),
            own_folder: input.own_folder.then_some(own.as_path()),
            session_id: None,
            interactive: false,
        };
        let target = match input.target {
            Target::OwnFolder => own.clone(),
            Target::InsideOwnFolder => own.join("chart.svg"),
            Target::OutsideOwnFolder => other.clone(),
            Target::InsideGentsHome => keys.clone(),
        };
        executor
            .bind_scope(None, &gents_home, &record, &context, Some(&user_home))
            .unwrap()
            .granted(&target)
    });
}

fn tool_ref(digest: Option<&str>) -> PluginToolRef {
    PluginToolRef {
        tool_calls: false,
        plugin: "team/plugin".into(),
        digest: digest.map(str::to_owned),
        input_fields: Vec::new(),
        job: None,
    }
}

#[nuclei::test]
async fn installed_filesystem_grants_cannot_expose_operator_aliases() {
    use afterburner_core::manifold::FsAccess;
    use gents_pack::plugin::Manifold;

    for write in [false, true] {
        let wat = if write {
            gents_pack::plugin::test_fixtures::create_file_wat("out.json")
        } else {
            gents_pack::plugin::test_fixtures::open_and_copy_wat("in.json", 0)
        };
        let (home, mut record) = installed_plugin(&wat, None);
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().canonicalize().unwrap();
        std::fs::write(root.join("in.json"), r#"{"read":true}"#).unwrap();
        let granted = Manifold {
            fs: if write {
                FsAccess::ReadWrite(vec![root.clone()])
            } else {
                FsAccess::ReadOnly(vec![root.clone()])
            },
            ..Manifold::sealed()
        };
        record.declaration.manifold = Some(serde_json::to_value(&granted).unwrap());
        record.granted = Some(granted);
        store::write_record(home.path(), &record).unwrap();
        let executor = PluginExecutor::new(Some(home.path().to_owned()));
        let first = executor
            .call(
                &record,
                serde_json::json!({}),
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .unwrap();
        assert_eq!(
            first.outcome.verdict,
            gents_pack::plugin::PluginVerdict::Success
        );
        if write {
            assert_eq!(
                std::fs::read_to_string(root.join("out.json")).unwrap(),
                "{}"
            );
            std::fs::remove_file(root.join("out.json")).unwrap();
        } else {
            assert_eq!(first.outcome.output, serde_json::json!({"read":true}));
        }
        let permissions = home
            .path()
            .join(gents_store::local::home::ALLOWED_DIRS_FILE_NAME);
        std::fs::write(&permissions, "operator state").unwrap();
        std::fs::hard_link(&permissions, root.join("operator-alias")).unwrap();
        let error = executor
            .call(
                &record,
                serde_json::json!({}),
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("protected runtime permissions"),
            "{error:#}"
        );
        assert_eq!(
            std::fs::read_to_string(&permissions).unwrap(),
            "operator state"
        );
        assert!(!root.join("out.json").exists());
    }
}

#[nuclei::test]
async fn a_model_tool_runs_the_installed_plugin_with_its_declared_schema() {
    let (home, record) = installed_echo();
    let executor = Arc::new(PluginExecutor::new(Some(home.path().to_owned())));
    let tool =
        PluginTool::resolve(executor.clone(), &tool_ref(Some(&record.digest)), None).unwrap();

    let definition = tool.definition(String::new()).await;
    assert_eq!(definition.name, "plugin");
    assert_eq!(definition.description, record.declaration.description);
    assert_eq!(definition.parameters, record.declaration.input_schema);

    for n in 0..2 {
        let output = tool
            .call(
                format!(r#"{{"n":{n}}}"#),
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .unwrap();
        assert_eq!(output, format!(r#"{{"n":{n}}}"#));
    }
    assert_eq!(
        executor.admitted_len(),
        1,
        "a second call reuses the admission"
    );
}

#[test]
fn a_pin_that_no_longer_matches_the_installed_plugin_is_refused() {
    let (home, _) = installed_echo();
    let executor = Arc::new(PluginExecutor::new(Some(home.path().to_owned())));
    let stale = format!("sha256:{}", "0".repeat(64));
    let error = PluginTool::resolve(executor, &tool_ref(Some(&stale)), None)
        .err()
        .expect("a stale pin must not resolve");
    assert!(format!("{error:#}").contains("not the pinned"), "{error:#}");
}

#[test]
fn a_plugin_that_is_not_installed_is_refused() {
    let (home, _) = installed_echo();
    let executor = PluginExecutor::new(Some(home.path().to_owned()));
    assert!(executor.resolve("team/missing", None).is_err());
    assert!(executor.resolve("../escape", None).is_err());
    assert!(PluginExecutor::default()
        .resolve("team/plugin", None)
        .is_err());
}

#[nuclei::test]
async fn changed_resource_declaration_invalidates_admission_without_new_artifact() {
    let (home, mut record) = installed_plugin(
        &gents_pack::plugin::tests::large_json_output_wat(1536 * 1024),
        None,
    );
    record.granted = Some(gents_pack::plugin::Manifold::sealed());
    record.declaration.limits = Some(gents_pack::pack::PluginLimits {
        max_output_mib: Some(2),
        ..Default::default()
    });
    store::write_record(home.path(), &record).unwrap();
    let executor = PluginExecutor::new(Some(home.path().to_owned()));
    let input = serde_json::json!({});
    assert_eq!(
        executor
            .call(
                &record,
                input.clone(),
                &gents_loop::tool::ToolCallEnvelope::default()
            )
            .await
            .unwrap()
            .outcome
            .verdict,
        gents_pack::plugin::PluginVerdict::Success
    );
    record.declaration.limits = None;
    store::write_record(home.path(), &record).unwrap();
    assert_eq!(
        executor
            .call(
                &record,
                input,
                &gents_loop::tool::ToolCallEnvelope::default()
            )
            .await
            .unwrap()
            .outcome
            .verdict,
        gents_pack::plugin::PluginVerdict::BadOutput
    );
}

mod bound {
    use super::*;
    use crate::plugin::executor::BindContext;
    use gents_pack::pack::BindAccess;
    use gents_pack::plugin::allowed;
    use gents_pack::plugin::test_fixtures::{create_file_wat, open_and_copy_wat};
    use gents_tools::plugin::approval;
    use gents_tools::runtime_context::ToolWorkspaceScope;

    fn tool_for(home: &tempfile::TempDir, record: &InstalledPlugin) -> PluginTool {
        let executor = Arc::new(PluginExecutor::new(Some(home.path().to_owned())));
        PluginTool::resolve(executor, &tool_ref(Some(&record.digest)), None).unwrap()
    }

    fn args(path: &std::path::Path) -> String {
        serde_json::json!({ "path": path }).to_string()
    }

    async fn refusal(tool: &PluginTool, path: &std::path::Path) -> String {
        format!(
            "{:#}",
            tool.call(args(path), &gents_loop::tool::ToolCallEnvelope::default())
                .await
                .unwrap_err()
        )
    }

    fn session_call(
        workdir: &std::path::Path,
        token: &nuclei::sync::CancellationToken,
        host: gents_tools::runtime_context::ToolHostContext,
    ) -> gents_loop::tool::ToolCallEnvelope {
        gents_tools::runtime_context::entered_with_workspace_overlay(
            &host.call(),
            ToolWorkspaceScope::cwd_only(Some(workdir.to_owned())),
            gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry {
                identity: None,
                deadline_at: None,
                cancellation_token: token.clone(),
                workspace_cwd: None,
                live_output: None,
                session_id: Some("session-1".into()),
                correlation: None,
                source_fields: Default::default(),
                background: false,
            },
        )
    }

    async fn in_session(
        tool: &PluginTool,
        path: &std::path::Path,
        workdir: &std::path::Path,
        interactive: bool,
        approval: Option<approval::workspace::Context>,
    ) -> Result<String, String> {
        let token = nuclei::sync::CancellationToken::new();
        let call = session_call(
            workdir,
            &token,
            gents_tools::runtime_context::ToolHostContext {
                interactive,
                approval: approval.clone(),
                ..Default::default()
            },
        );
        tool.call(args(path), &call)
            .await
            .map_err(|error| format!("{error:#}"))
    }

    async fn answer(
        home: &std::path::Path,
        allow: bool,
        always: bool,
    ) -> approval::testing::Operator {
        let answer = match (allow, always) {
            (false, _) => approval::Answer::Deny,
            (true, false) => approval::Answer::Once,
            (true, true) => approval::Answer::AlwaysFolder,
        };
        approval::testing::Operator::answer(home, answer)
            .await
            .unwrap()
    }

    struct Fixture {
        home: tempfile::TempDir,
        record: InstalledPlugin,
        root: std::path::PathBuf,
        _dir: tempfile::TempDir,
    }

    fn fixture(wat: &str, access: BindAccess) -> Fixture {
        let (home, record) = installed_plugin(wat, Some(access));
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for folder in ["work", "docs", "outside"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
            std::fs::write(root.join(folder).join("in.json"), r#"{"read":true}"#).unwrap();
            std::fs::write(root.join(folder).join("sibling.json"), "{}").unwrap();
        }
        Fixture {
            home,
            record,
            root,
            _dir: dir,
        }
    }

    #[nuclei::test]
    async fn workspace_modes_bind_routine_plugin_writes_to_the_selected_consent_policy() {
        use approval::workspace::{self, Mode, WorkspaceKey};

        for mode in [Mode::Ask, Mode::AutoReview, Mode::FullAccess] {
            let fx = fixture(&create_file_wat("out.json"), BindAccess::ReadWrite);
            let work = fx.root.join("work");
            let key = WorkspaceKey::canonical("node", "requester", "agent", &work).unwrap();
            let reviewer = workspace::ReviewTaskSelection::for_task(
                &workspace::default_review_task("node", "agent"),
            );
            workspace::save_mode(
                fx.home.path(),
                &key,
                0,
                mode,
                (mode == Mode::AutoReview).then_some(&reviewer),
            )
            .unwrap();
            let context = workspace::for_request(
                Some(fx.home.path()),
                "node",
                Some("requester"),
                "agent",
                Some(&work),
                None,
            )
            .unwrap();
            let tool = tool_for(&fx.home, &fx.record);
            let operator = if mode == Mode::Ask {
                Some(answer(fx.home.path(), true, false).await)
            } else {
                None
            };
            in_session(&tool, &work, &work, mode == Mode::Ask, context)
                .await
                .unwrap();
            if let Some(operator) = operator {
                operator.await.unwrap();
            }
            assert_eq!(
                std::fs::read_to_string(work.join("out.json")).unwrap(),
                "{}"
            );
            assert!(allowed::list(fx.home.path()).unwrap().is_empty());
            assert!(approval::pending_requests(fx.home.path())
                .unwrap()
                .is_empty());
        }
    }

    #[nuclei::test]
    async fn unrestricted_run_bypasses_plugin_approval_but_refuses_protected_files() {
        let fx = fixture(&open_and_copy_wat("in.json", 0), BindAccess::Read);
        let work = fx.root.join("work");
        let outside = fx.root.join("outside");
        let tool = tool_for(&fx.home, &fx.record);

        let denied = in_session(&tool, &outside, &work, false, None).await;
        assert!(denied.is_err(), "unattended normal run denies outside read");

        let token = nuclei::sync::CancellationToken::new();
        let yolo_call = session_call(
            &work,
            &token,
            gents_tools::runtime_context::ToolHostContext {
                interactive: false,
                approval: None,
                unrestricted_run: true,
                ..Default::default()
            },
        );
        let allowed = tool
            .call(args(&outside), &yolo_call)
            .await
            .expect("unrestricted run bypasses plugin filesystem approval");
        assert!(allowed.contains("true"), "{allowed}");
        assert!(approval::pending_requests(fx.home.path())
            .unwrap()
            .is_empty());

        let protected = approval::workspace::preferences_file(fx.home.path());
        std::fs::write(&protected, r#"{"entries":[]}"#).unwrap();
        let refused = tool.call(args(&protected), &yolo_call).await;
        assert!(
            refused.is_err(),
            "protected runtime permission files stay closed even under unrestricted_run"
        );
    }

    #[nuclei::test]
    async fn a_bound_plugin_rejects_changed_input_and_revised_workspace_consent() {
        use approval::workspace::{self, Mode, WorkspaceKey};

        let fx = fixture(&create_file_wat("out.json"), BindAccess::ReadWrite);
        let work = fx.root.join("work");
        let docs = fx.root.join("docs");
        let key = WorkspaceKey::canonical("node", "requester", "agent", &work).unwrap();
        let settings =
            workspace::save_mode(fx.home.path(), &key, 0, Mode::FullAccess, None).unwrap();
        let context = workspace::for_request(
            Some(fx.home.path()),
            "node",
            Some("requester"),
            "agent",
            Some(&work),
            None,
        )
        .unwrap();
        let executor = PluginExecutor::new(Some(fx.home.path().to_owned()));
        let input = serde_json::json!({"path": docs});
        let approval_call = gents_tools::runtime_context::ToolHostContext {
            approval: context.clone(),
            ..Default::default()
        }
        .call();
        let bound = executor
            .bind_input(
                &fx.record,
                &input,
                &BindContext::headless(Some(&work)),
                &approval_call,
            )
            .await
            .unwrap()
            .unwrap();
        let changed = serde_json::json!({"path": docs, "operation": "different"});
        let error = executor
            .call_bound(
                &fx.record,
                changed,
                bound.clone(),
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("invocation changed"),
            "{error:#}"
        );
        assert!(!docs.join("out.json").exists());

        executor
            .call_bound(
                &fx.record,
                input.clone(),
                bound.clone(),
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(docs.join("out.json")).unwrap(),
            "{}"
        );
        std::fs::remove_file(docs.join("out.json")).unwrap();
        workspace::save_mode(
            fx.home.path(),
            &key,
            settings.selection.revision,
            Mode::Ask,
            None,
        )
        .unwrap();
        let error = executor
            .call_bound(
                &fx.record,
                input,
                bound,
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("permissions changed"),
            "{error:#}"
        );
        assert!(!docs.join("out.json").exists());
    }

    #[nuclei::test]
    async fn plugin_mounts_reject_operator_aliases_at_admission_and_execution() {
        use approval::workspace::{self, Mode, WorkspaceKey};

        for added_after_binding in [false, true] {
            let fx = fixture(&create_file_wat("out.json"), BindAccess::ReadWrite);
            let work = fx.root.join("work");
            let docs = fx.root.join("docs");
            let key = WorkspaceKey::canonical("node", "requester", "agent", &work).unwrap();
            workspace::save_mode(fx.home.path(), &key, 0, Mode::FullAccess, None).unwrap();
            let permission_file = workspace::preferences_file(fx.home.path());
            let before = std::fs::read(&permission_file).unwrap();
            let context = workspace::for_request(
                Some(fx.home.path()),
                "node",
                Some("requester"),
                "agent",
                Some(&work),
                None,
            )
            .unwrap();
            let executor = PluginExecutor::new(Some(fx.home.path().to_owned()));
            let input = serde_json::json!({"path": docs});
            let bind = BindContext::headless(Some(&work));
            let bound = if added_after_binding {
                let approval_call = gents_tools::runtime_context::ToolHostContext {
                    approval: context.clone(),
                    ..Default::default()
                }
                .call();
                Some(
                    executor
                        .bind_input(&fx.record, &input, &bind, &approval_call)
                        .await
                        .unwrap()
                        .unwrap(),
                )
            } else {
                None
            };
            std::fs::create_dir(docs.join("nested")).unwrap();
            let alias = docs.join("nested/operator-alias");
            std::fs::hard_link(&permission_file, &alias).unwrap();
            let approval_call = gents_tools::runtime_context::ToolHostContext {
                approval: context.clone(),
                ..Default::default()
            }
            .call();
            let error = match bound {
                Some(bound) => format!(
                    "{:#}",
                    executor
                        .call_bound(
                            &fx.record,
                            input,
                            bound,
                            &gents_loop::tool::ToolCallEnvelope::default()
                        )
                        .await
                        .unwrap_err()
                ),
                None => executor
                    .bind_input(&fx.record, &input, &bind, &approval_call)
                    .await
                    .unwrap_err(),
            };
            assert!(error.contains("protected runtime permissions"), "{error}");
            let file_input = serde_json::json!({"path": alias});
            let approval_call = gents_tools::runtime_context::ToolHostContext {
                approval: context.clone(),
                ..Default::default()
            }
            .call();
            let error = executor
                .bind_input(&fx.record, &file_input, &bind, &approval_call)
                .await
                .unwrap_err();
            assert!(
                error.contains("permission files cannot be shared"),
                "{error}"
            );
            assert_eq!(std::fs::read(&permission_file).unwrap(), before);
            assert!(!docs.join("out.json").exists());
            assert!(approval::pending_requests(fx.home.path())
                .unwrap()
                .is_empty());
        }
    }

    #[cfg(unix)]
    #[nuclei::test]
    async fn a_guest_cannot_follow_an_outside_link_from_a_shared_folder() {
        use approval::workspace::{self, Mode, WorkspaceKey};

        let fx = fixture(&open_and_copy_wat("operator-link", 0), BindAccess::Read);
        let work = fx.root.join("work");
        let key = WorkspaceKey::canonical("node", "requester", "agent", &work).unwrap();
        workspace::save_mode(fx.home.path(), &key, 0, Mode::Ask, None).unwrap();
        let permission_file = workspace::preferences_file(fx.home.path());
        let before = std::fs::read(&permission_file).unwrap();
        std::os::unix::fs::symlink(&permission_file, work.join("operator-link")).unwrap();
        let context = workspace::for_request(
            Some(fx.home.path()),
            "node",
            Some("requester"),
            "agent",
            Some(&work),
            None,
        )
        .unwrap();
        let tool = tool_for(&fx.home, &fx.record);
        let operator = answer(fx.home.path(), true, false).await;
        let error = in_session(&tool, &work, &work, true, context)
            .await
            .unwrap_err();
        operator.await.unwrap();
        assert!(error.contains("did not return a result"), "{error}");
        assert_eq!(std::fs::read(&permission_file).unwrap(), before);
    }

    #[nuclei::test]
    async fn workspace_consent_uses_the_original_scope_and_reads_each_new_selection() {
        use approval::workspace::{self, Mode, WorkspaceKey};

        let fx = fixture(&open_and_copy_wat("in.json", 0), BindAccess::Read);
        let work = fx.root.join("work");
        let other = fx.root.join("docs");
        let target = fx.root.join("outside/in.json");
        let key = WorkspaceKey::canonical("node", "requester", "agent", &work).unwrap();
        let full = workspace::save_mode(fx.home.path(), &key, 0, Mode::FullAccess, None).unwrap();
        let context = workspace::for_request(
            Some(fx.home.path()),
            "node",
            Some("requester"),
            "agent",
            Some(&work),
            None,
        )
        .unwrap();
        let tool = tool_for(&fx.home, &fx.record);
        async {
            let output = in_session(&tool, &target, &other, true, context.clone())
                .await
                .unwrap();
            assert_eq!(output, r#"{"read":true}"#);
            assert!(allowed::list(fx.home.path()).unwrap().is_empty());
            assert!(approval::pending_requests(fx.home.path())
                .unwrap()
                .is_empty());

            workspace::save_mode(
                fx.home.path(),
                &key,
                full.selection.revision,
                Mode::Ask,
                None,
            )
            .unwrap();
            let declined = answer(fx.home.path(), false, false).await;
            let error = in_session(&tool, &target, &other, true, context.clone())
                .await
                .unwrap_err();
            assert!(error.contains("operator declined"), "{error}");
            declined.await.unwrap();
        }
        .await;
        let ask = workspace::resolve(fx.home.path(), &key, None)
            .unwrap()
            .unwrap();
        workspace::save_mode(
            fx.home.path(),
            &key,
            ask.selection.revision,
            Mode::FullAccess,
            None,
        )
        .unwrap();
        for (agent, folder) in [("other-agent", &work), ("agent", &other)] {
            let other_context = workspace::for_request(
                Some(fx.home.path()),
                "node",
                Some("requester"),
                agent,
                Some(folder),
                None,
            )
            .unwrap();
            let error = in_session(&tool, &target, folder, false, other_context)
                .await
                .unwrap_err();
            assert!(error.contains("outside the folders"), "{error}");
        }
    }

    #[cfg(unix)]
    #[nuclei::test]
    async fn a_workspace_mode_cannot_follow_a_redirected_working_folder() {
        use approval::workspace::{self, Mode, WorkspaceKey};

        let fx = fixture(&open_and_copy_wat("in.json", 0), BindAccess::Read);
        let work = fx.root.join("work");
        let key = WorkspaceKey::canonical("node", "requester", "agent", &work).unwrap();
        workspace::save_mode(fx.home.path(), &key, 0, Mode::Ask, None).unwrap();
        let context = workspace::for_request(
            Some(fx.home.path()),
            "node",
            Some("requester"),
            "agent",
            Some(&work),
            None,
        )
        .unwrap();
        std::fs::rename(&work, fx.root.join("original-work")).unwrap();
        std::os::unix::fs::symlink(fx.root.join("docs"), &work).unwrap();
        let tool = tool_for(&fx.home, &fx.record);
        let error = in_session(&tool, &work.join("in.json"), &work, false, context)
            .await
            .unwrap_err();
        assert!(error.contains("path changed"), "{error}");
        assert!(allowed::list(fx.home.path()).unwrap().is_empty());
    }

    #[nuclei::test]
    async fn a_model_tool_reads_a_file_in_an_allowed_folder() {
        let fx = fixture(&open_and_copy_wat("in.json", 0), BindAccess::Read);
        allowed::add(fx.home.path(), &fx.root.join("docs"), BindAccess::Read).unwrap();
        let output = tool_for(&fx.home, &fx.record)
            .call(
                args(&fx.root.join("docs/in.json")),
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .unwrap();
        assert_eq!(output, r#"{"read":true}"#);
    }

    #[nuclei::test]
    async fn the_sandbox_sees_the_one_named_file_and_not_its_sibling() {
        let fx = fixture(&open_and_copy_wat("sibling.json", 0), BindAccess::Read);
        allowed::add(fx.home.path(), &fx.root.join("docs"), BindAccess::Read).unwrap();
        let tool = tool_for(&fx.home, &fx.record);
        let error = refusal(&tool, &fx.root.join("docs/in.json")).await;
        assert!(
            error.contains("did not return a result"),
            "the sibling is invisible: {error}"
        );
        let output = tool
            .call(
                args(&fx.root.join("docs/sibling.json")),
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .unwrap();
        assert_eq!(output, "{}");
    }

    #[nuclei::test]
    async fn the_working_folder_is_allowed_with_no_configuration_and_read_only() {
        let fx = fixture(&open_and_copy_wat("in.json", 0), BindAccess::Read);
        let tool = tool_for(&fx.home, &fx.record);
        let work = fx.root.join("work");
        let output = in_session(&tool, &work.join("in.json"), &work, false, None)
            .await
            .unwrap();
        assert_eq!(output, r#"{"read":true}"#);

        let writer = fixture(&create_file_wat("out.json"), BindAccess::ReadWrite);
        let tool = tool_for(&writer.home, &writer.record);
        let work = writer.root.join("work");
        let error = in_session(&tool, &work, &work, false, None)
            .await
            .unwrap_err();
        assert!(
            error.contains("gents config pack plugin dirs add"),
            "{error}"
        );
        assert!(error.contains("--access read_write"), "{error}");
        assert!(!work.join("out.json").exists());
    }

    #[nuclei::test]
    async fn a_read_write_plugin_writes_only_where_the_folder_is_read_write() {
        let fx = fixture(&create_file_wat("out.json"), BindAccess::ReadWrite);
        let tool = tool_for(&fx.home, &fx.record);
        let reader = fx.root.join("docs");
        let writer = fx.root.join("work");
        allowed::add(fx.home.path(), &reader, BindAccess::Read).unwrap();
        allowed::add(fx.home.path(), &writer, BindAccess::ReadWrite).unwrap();

        let error = refusal(&tool, &reader).await;
        assert!(error.contains("--access read_write"), "{error}");
        assert!(!reader.join("out.json").exists());

        tool.call(
            args(&writer),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(writer.join("out.json")).unwrap(),
            "{}"
        );
    }

    #[nuclei::test]
    async fn one_plugin_writes_only_on_a_call_that_sets_its_write_field() {
        let mut fx = fixture(&create_file_wat("out.json"), BindAccess::ReadWrite);
        fx.record
            .declaration
            .bind_dir
            .as_mut()
            .unwrap()
            .write_fields = vec!["output".into(), "delete".into()];
        store::write_record(fx.home.path(), &fx.record).unwrap();
        let tool = tool_for(&fx.home, &fx.record);
        let reader = fx.root.join("docs");
        let writer = fx.root.join("work");
        allowed::add(fx.home.path(), &reader, BindAccess::Read).unwrap();
        allowed::add(fx.home.path(), &writer, BindAccess::ReadWrite).unwrap();
        let envelope = gents_loop::tool::ToolCallEnvelope::default();
        let call = |path: &std::path::Path, output: bool| {
            let mut input = serde_json::json!({ "path": path });
            if output {
                input["output"] = serde_json::json!("out.json");
            }
            tool.call(input.to_string(), &envelope)
        };

        let read = format!("{:#}", call(&reader, false).await.unwrap_err());
        assert!(
            read.contains("did not return a result") && !read.contains("dirs add"),
            "a reading call binds under a read-only folder and its sandbox refuses the write: {read}"
        );
        let escalation = format!("{:#}", call(&reader, true).await.unwrap_err());
        for expected in [
            "allowed read-only",
            r#"sets "output""#,
            "--access read_write",
            r#"call again without "output""#,
        ] {
            assert!(escalation.contains(expected), "{escalation}");
        }
        assert!(!reader.join("out.json").exists());
        let both = format!(
            "{:#}",
            tool.call(
                serde_json::json!({ "path": reader, "output": "out.json", "delete": true })
                    .to_string(),
                &gents_loop::tool::ToolCallEnvelope::default()
            )
            .await
            .unwrap_err()
        );
        assert!(
            both.contains(r#"call again without "output", "delete" to only read"#),
            "a call that sets two write fields is told to drop both: {both}"
        );

        call(&writer, false).await.unwrap_err();
        assert!(
            !writer.join("out.json").exists(),
            "a reading call runs read-only even where writing is allowed"
        );
        call(&writer, true).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(writer.join("out.json")).unwrap(),
            "{}"
        );
    }

    #[nuclei::test]
    async fn paths_that_escape_or_hide_are_refused_with_the_command_that_allows_them() {
        let fx = fixture(&open_and_copy_wat("in.json", 0), BindAccess::Read);
        let tool = tool_for(&fx.home, &fx.record);
        let work = fx.root.join("work");
        let dotdot = work.join("..").join("outside").join("in.json");
        let error = in_session(&tool, &dotdot, &work, false, None)
            .await
            .unwrap_err();
        assert!(
            error.contains("gents config pack plugin dirs add"),
            "{error}"
        );
        assert!(error.contains("outside"), "{error}");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(fx.root.join("outside"), work.join("escape")).unwrap();
            let through = work.join("escape").join("in.json");
            let error = in_session(&tool, &through, &work, false, None)
                .await
                .unwrap_err();
            assert!(
                error.contains("gents config pack plugin dirs add"),
                "{error}"
            );
        }
        assert!(
            refusal(&tool, std::path::Path::new("relative/x"))
                .await
                .contains("give the full path"),
            "no working folder, so a relative path has nothing to start from"
        );
        assert!(refusal(&tool, &fx.root.join("work/missing"))
            .await
            .contains("does not exist"));

        assert!(allowed::add(fx.home.path(), fx.home.path(), BindAccess::Read).is_err());
        let error = refusal(&tool, &fx.home.path().join("plugins")).await;
        assert!(error.contains("gents home"), "{error}");
    }

    #[nuclei::test]
    async fn an_interactive_call_outside_every_folder_asks_and_allow_once_remembers_nothing() {
        let fx = fixture(&open_and_copy_wat("in.json", 0), BindAccess::Read);
        let tool = tool_for(&fx.home, &fx.record);
        let work = fx.root.join("work");
        let target = fx.root.join("outside/in.json");
        let asked = answer(fx.home.path(), true, false).await;
        let output = in_session(&tool, &target, &work, true, None).await.unwrap();
        assert_eq!(output, r#"{"read":true}"#);
        let prompt = asked.await.unwrap();
        assert_eq!(
            prompt,
            format!("Allow team/plugin to read {}?", target.display())
        );
        assert!(allowed::list(fx.home.path()).unwrap().is_empty());
    }

    #[nuclei::test]
    async fn always_allow_stores_the_folder_so_the_next_call_does_not_ask() {
        let fx = fixture(&open_and_copy_wat("in.json", 0), BindAccess::Read);
        let tool = tool_for(&fx.home, &fx.record);
        let work = fx.root.join("work");
        let asked = answer(fx.home.path(), true, true).await;
        in_session(&tool, &fx.root.join("outside/in.json"), &work, true, None)
            .await
            .unwrap();
        asked.await.unwrap();
        assert_eq!(
            allowed::list(fx.home.path()).unwrap(),
            vec![allowed::AllowedDir {
                path: fx.root.join("outside"),
                access: BindAccess::Read
            }]
        );
        let output = in_session(&tool, &fx.root.join("outside/in.json"), &work, true, None).await;
        assert_eq!(output.unwrap(), r#"{"read":true}"#);
    }

    #[nuclei::test]
    async fn a_denied_call_fails_and_stores_nothing() {
        let fx = fixture(&open_and_copy_wat("in.json", 0), BindAccess::Read);
        let tool = tool_for(&fx.home, &fx.record);
        let work = fx.root.join("work");
        let asked = answer(fx.home.path(), false, true).await;
        let error = in_session(&tool, &fx.root.join("outside/in.json"), &work, true, None)
            .await
            .unwrap_err();
        asked.await.unwrap();
        assert!(error.contains("declined"), "{error}");
        assert!(allowed::list(fx.home.path()).unwrap().is_empty());
    }

    #[nuclei::test]
    async fn a_composed_child_the_operator_denies_fails_and_stores_nothing() {
        let fx = fixture(&open_and_copy_wat("in.json", 0), BindAccess::Read);
        let tool = tool_for(&fx.home, &fx.record);
        let work = fx.root.join("work");
        let target = fx.root.join("outside/in.json");
        let asked = answer(fx.home.path(), false, true).await;
        let error = in_session(&tool, &target, &work, true, None)
            .await
            .unwrap_err();
        let prompt = nuclei::time::timeout(
            std::time::Duration::from_secs(10),
            std::future::IntoFuture::into_future(asked),
        )
        .await
        .expect("the operator was asked about the child's path")
        .unwrap();
        assert_eq!(
            prompt,
            format!("Allow team/plugin to read {}?", target.display())
        );
        assert!(error.contains("declined"), "{error}");
        assert!(approval::pending(fx.home.path()).unwrap().is_empty());
        assert!(allowed::list(fx.home.path()).unwrap().is_empty());
    }

    #[nuclei::test]
    async fn an_uncovered_bind_routes_consent_as_the_lean_model() {
        use gents_lean_vocab::families::plugin_host_calls_bind::UncoveredBind;
        for case in gents_lean_vocab::families::plugin_host_calls_bind::cases() {
            let fx = fixture(&open_and_copy_wat("in.json", 0), BindAccess::Read);
            let executor = PluginExecutor::new(Some(fx.home.path().to_owned()));
            let input = serde_json::json!({ "path": fx.root.join("outside/in.json") });
            let work = fx.root.join("work");
            let operator = if case.input.interactive {
                Some(answer(fx.home.path(), case.input.operator_allows, false).await)
            } else {
                None
            };
            let context = BindContext {
                workdir: Some(&work),
                own_folder: None,
                session_id: None,
                interactive: case.input.interactive,
            };
            let result = executor
                .bind_input(
                    &fx.record,
                    &input,
                    &context,
                    &gents_loop::tool::ToolCallEnvelope::default(),
                )
                .await;
            let prompt = match operator {
                Some(operator) => nuclei::time::timeout(
                    std::time::Duration::from_secs(10),
                    std::future::IntoFuture::into_future(operator),
                )
                .await
                .ok()
                .map(Result::unwrap),
                None => None,
            };
            let error = result.as_ref().err().cloned().unwrap_or_default();
            case.check(UncoveredBind {
                asked: prompt.is_some() || !approval::pending(fx.home.path()).unwrap().is_empty(),
                bound: result.is_ok_and(|bound| bound.is_some()),
                declined_note: error.contains("the operator declined it"),
                allow_hint: error.contains("gents config pack plugin dirs add"),
            });
        }
    }

    #[nuclei::test]
    async fn a_dispatched_call_on_a_spawned_task_files_a_question_the_decision_unblocks() {
        let fx = fixture(&open_and_copy_wat("in.json", 0), BindAccess::Read);
        let tool = Arc::new(tool_for(&fx.home, &fx.record));
        let work = fx.root.join("work");
        let target = fx.root.join("outside/in.json");
        let home = fx.home.path().to_owned();
        let spawned_token = nuclei::sync::CancellationToken::new();
        let envelope = session_call(
            &work,
            &spawned_token,
            gents_tools::runtime_context::ToolHostContext {
                interactive: true,
                ..Default::default()
            },
        );
        let operator = approval::testing::Operator::answer(&home, approval::Answer::Once)
            .await
            .unwrap();
        let call_args = args(&target);
        let call = nuclei::spawn(async move {
            gents_loop::tool_call_lifecycle::runtime::call_tool_managed(
                tool.as_ref(),
                call_args,
                &envelope,
            )
            .await
        });
        let (outcome, prompt) = nuclei::join!(call, operator);
        assert!(prompt.unwrap().contains(&target.display().to_string()));
        assert!(
            matches!(&outcome, gents_loop::tool_call_lifecycle::ToolOutcome::Completed(text) if text == r#"{"read":true}"#),
            "{outcome:?}"
        );
    }

    #[nuclei::test]
    async fn the_tool_root_is_the_working_folder_only_when_the_session_has_none_of_its_own() {
        let fx = fixture(&open_and_copy_wat("in.json", 0), BindAccess::Read);
        let executor = PluginExecutor::new(Some(fx.home.path().to_owned()));
        let input = serde_json::json!({ "path": fx.root.join("work/in.json") });
        let work = fx.root.join("work");
        let call = executor
            .call_data_bound(
                &fx.record,
                input.clone(),
                crate::plugin::executor::ToolInvocation {
                    tool_root: Some(&work),
                    own_folder: None,
                    tool_calls: false,
                    context: &gents_loop::tool::ToolCallEnvelope::default(),
                },
            )
            .await
            .unwrap();
        assert_eq!(call.outcome.output, serde_json::json!({ "read": true }));
        let error = executor
            .call_data_bound(
                &fx.record,
                input,
                crate::plugin::executor::ToolInvocation {
                    tool_root: None,
                    own_folder: None,
                    tool_calls: false,
                    context: &gents_loop::tool::ToolCallEnvelope::default(),
                },
            )
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("gents config pack plugin dirs add"),
            "{error:#}"
        );
    }

    #[nuclei::test]
    async fn a_declared_original_field_carries_the_real_path_of_a_single_file() {
        let (home, mut record) = installed_plugin(ECHO_WAT, Some(BindAccess::Read));
        record.declaration.bind_dir.as_mut().unwrap().original_field = Some("path_original".into());
        store::write_record(home.path(), &record).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::write(root.join("a.txt"), "a").unwrap();
        let executor = PluginExecutor::new(Some(home.path().to_owned()));
        let input = serde_json::json!({
            "path": root.join("a.txt"),
            "path_original": "/spoofed",
        });
        let call = executor
            .call_data_bound(
                &record,
                input,
                crate::plugin::executor::ToolInvocation {
                    tool_root: Some(&root),
                    own_folder: None,
                    tool_calls: false,
                    context: &gents_loop::tool::ToolCallEnvelope::default(),
                },
            )
            .await
            .unwrap();
        let seen = &call.outcome.output;
        assert_eq!(seen["path_original"], root.join("a.txt").to_str().unwrap());
        let linked = seen["path"].as_str().unwrap();
        assert!(
            linked.ends_with("/a.txt") && !linked.starts_with(root.to_str().unwrap()),
            "{linked}"
        );

        let folder = serde_json::json!({ "path": root });
        let call = executor
            .call_data_bound(
                &record,
                folder,
                crate::plugin::executor::ToolInvocation {
                    tool_root: Some(&root),
                    own_folder: None,
                    tool_calls: false,
                    context: &gents_loop::tool::ToolCallEnvelope::default(),
                },
            )
            .await
            .unwrap();
        assert_eq!(
            call.outcome.output["path"],
            call.outcome.output["path_original"]
        );
    }
}

#[nuclei::test]
async fn generated_plugin_invocation_retry_revalidates_current_installation() {
    for case in gents_lean_vocab::families::plugin_resources_invocations::cases() {
        let (home, original) = installed_plugin(ECHO_WAT, Some(gents_pack::pack::BindAccess::Read));
        let mut executor = PluginExecutor::new(Some(home.path().to_owned()));
        executor
            .call(
                &original,
                serde_json::json!({"attempt":"first"}),
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .unwrap();
        if case.input.restart {
            executor = PluginExecutor::new(Some(home.path().to_owned()));
        }
        let mut current = original.clone();
        match &case.input.current {
            None => {
                store::remove_record(home.path(), &original.namespace, &original.name).unwrap();
            }
            Some(snapshot) => {
                match snapshot.digest.as_str() {
                    "artifact" => {}
                    "replacement" => current.digest = format!("sha256:{}", "0".repeat(64)),
                    other => panic!("unknown modeled artifact {other}"),
                }
                match snapshot.grant.as_str() {
                    "sealed" => {}
                    "changed" => current.granted = Some(gents_pack::plugin::Manifold::sealed()),
                    other => panic!("unknown modeled grant {other}"),
                }
                match snapshot.declaration.as_str() {
                    "original" => {}
                    "changed" => current.declaration.description.push_str(" updated"),
                    other => panic!("unknown modeled declaration {other}"),
                }
                match snapshot.binding.as_str() {
                    "original" => {}
                    "changed" => current.instructions = Some("updated instructions".into()),
                    other => panic!("unknown modeled binding {other}"),
                }
                store::write_record(home.path(), &current).unwrap();
            }
        }
        let reusable = case.input.current.is_some() && executor.cached_admission_matches(&current);
        let input = serde_json::json!({"attempt":"retry"});
        let result = if case.input.bound {
            let directory = tempfile::tempdir().unwrap();
            let bound = gents_pack::plugin::BoundDir::new(directory.path(), None).unwrap();
            executor
                .call_bound(
                    &original,
                    input.clone(),
                    bound,
                    &gents_loop::tool::ToolCallEnvelope::default(),
                )
                .await
        } else {
            executor
                .call(
                    &original,
                    input.clone(),
                    &gents_loop::tool::ToolCallEnvelope::default(),
                )
                .await
        };
        if let Ok(call) = &result {
            assert_eq!(call.outcome.output["attempt"], input["attempt"]);
        }
        case.check(
            gents_lean_vocab::families::plugin_resources_invocations::InvocationOutput {
                admitted: result.is_ok(),
                reusable,
            },
        );
    }
}

#[nuclei::test]
async fn execution_receipt_hashes_canonical_values_and_keeps_tool_output_native() {
    use gents_protocol::plugin::{PluginExecutionVerdict, PluginFilesystemGrant};
    use sha2::{Digest, Sha256};
    let (home, record) = installed_echo();
    let executor = Arc::new(PluginExecutor::new(Some(home.path().to_owned())));
    let input = serde_json::json!({"z":2,"a":1});
    let (call, receipt) = executor
        .call_data_bound_with_receipt(
            &record,
            input.clone(),
            crate::plugin::executor::ToolInvocation {
                tool_root: None,
                own_folder: None,
                tool_calls: false,
                context: &gents_loop::tool::ToolCallEnvelope::default(),
            },
        )
        .await;
    assert_eq!(call.unwrap().outcome.output, input);
    let digest = format!("sha256:{:x}", Sha256::digest(br#"{"a":1,"z":2}"#));
    assert_eq!(receipt.input_digest, digest);
    assert_eq!(receipt.output_digest.as_deref(), Some(digest.as_str()));
    assert_eq!(receipt.artifact_digest, record.digest);
    assert_eq!(receipt.verdict, PluginExecutionVerdict::Success);
    let authority = receipt.authority.unwrap();
    assert_eq!(authority.filesystem, PluginFilesystemGrant::None);
    assert_eq!(authority.host_http, None);
    assert!(!authority.host_model);
    assert!(!authority.host_tools);
    assert!(receipt.limits.unwrap().memory_bytes > 0);

    let tool = PluginTool::resolve(executor, &tool_ref(None), None).unwrap();
    let dispatched = tool
        .call_with_receipt(
            input.to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await;
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&dispatched.result.unwrap()).unwrap(),
        input
    );
    assert_eq!(
        dispatched.plugin_receipt.unwrap().output_digest,
        Some(digest)
    );
}

#[nuclei::test]
async fn execution_receipts_distinguish_refusal_bad_output_and_guest_trap() {
    use gents_protocol::plugin::PluginExecutionVerdict;
    for (wat, verdict) in [
        (
            gents_pack::plugin::test_fixtures::constant_output_wat(b"invalid JSON"),
            PluginExecutionVerdict::BadOutput,
        ),
        (
            r#"(module (memory (export "memory") 1) (func (export "_start") unreachable))"#.into(),
            PluginExecutionVerdict::Failed,
        ),
    ] {
        let (home, record) = installed_plugin(&wat, None);
        let executor = PluginExecutor::new(Some(home.path().to_owned()));
        let (_, receipt) = executor
            .call_data_bound_with_receipt(
                &record,
                serde_json::json!({}),
                crate::plugin::executor::ToolInvocation {
                    tool_root: None,
                    own_folder: None,
                    tool_calls: false,
                    context: &gents_loop::tool::ToolCallEnvelope::default(),
                },
            )
            .await;
        assert_eq!(receipt.verdict, verdict);
        assert!(receipt.authority.is_some());
        assert!(receipt.limits.is_some());
        assert_eq!(receipt.output_digest, None);
        store::remove_record(home.path(), &record.namespace, &record.name).unwrap();
        let (result, receipt) = executor
            .call_data_bound_with_receipt(
                &record,
                serde_json::json!({}),
                crate::plugin::executor::ToolInvocation {
                    tool_root: None,
                    own_folder: None,
                    tool_calls: false,
                    context: &gents_loop::tool::ToolCallEnvelope::default(),
                },
            )
            .await;
        assert!(result.is_err());
        assert_eq!(receipt.verdict, PluginExecutionVerdict::AdmissionRefused);
        assert_eq!(receipt.authority, None);
        assert_eq!(receipt.limits, None);
        assert_eq!(receipt.output_digest, None);
    }
}

#[nuclei::test]
async fn corrupted_store_bytes_are_refused_and_never_cached() {
    let (home, record) = installed_echo();
    let hex = record.digest.strip_prefix("sha256:").unwrap();
    let mut bytes = store::read_bytes(home.path(), hex).unwrap();
    bytes.push(0);
    let path = home
        .path()
        .join("plugins")
        .join("store")
        .join(format!("{hex}.afb"));
    assert!(path.is_file(), "{}", path.display());
    std::fs::write(&path, &bytes).unwrap();
    let executor = PluginExecutor::new(Some(home.path().to_owned()));
    let error = executor
        .call(
            &record,
            serde_json::json!({}),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("do not match their digest"),
        "{error:#}"
    );
    assert_eq!(executor.admitted_len(), 0);
}

#[nuclei::test]
async fn bound_receipt_names_the_declared_field_not_the_host_path() {
    use gents_protocol::plugin::{PluginFilesystemGrant, PluginFilesystemScope};
    let (home, record) = installed_plugin(ECHO_WAT, Some(gents_pack::pack::BindAccess::Read));
    let directory = tempfile::tempdir().unwrap();
    let bound = gents_pack::plugin::BoundDir::new(directory.path(), None).unwrap();
    let call = PluginExecutor::new(Some(home.path().to_owned()))
        .call_bound(
            &record,
            serde_json::json!({}),
            bound,
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap();
    let authority = call.receipt.authority.unwrap();
    assert_eq!(
        authority.filesystem,
        PluginFilesystemGrant::ReadOnly(PluginFilesystemScope::BoundInput {
            field: "path".into()
        })
    );
    let encoded = serde_json::to_string(&authority).unwrap();
    let host = directory.path().canonicalize().unwrap();
    assert!(!encoded.contains(host.to_str().unwrap()), "{encoded}");
}

mod data_calls {
    use std::collections::BTreeMap;

    use gents_protocol::job::{DataQueryResponse, PluginDataDeclaration, RoundResult};
    use serde_json::{json, Value};

    use super::*;
    use crate::plugin::data::DataCaller;
    use gents_pack::plugin::PluginVerdict;
    use gents_store::config_client::ConfigAccess;

    const NODE: &str = "did:key:z6Mknode";
    const AGENT: &str = "did:key:z6Mkagent";

    async fn node_with(rows: &[(&str, &str)]) -> Arc<defra_node::Node> {
        let node = Arc::new(
            gents_store::test_support::node_builder()
                .build()
                .await
                .unwrap(),
        );
        node.add_collection("type Note { owner: String body: String }")
            .await
            .unwrap();
        for (owner, body) in rows {
            ConfigAccess::transact_local_write(&node, None, "data_calls_test", |txn| {
                let mutation = format!(
                    "mutation {{ add_Note(input: {{ owner: \"{owner}\", body: \"{body}\" }}) {{ _docID }} }}"
                );
                Box::pin(async move { txn.execute(&mutation).await })
            })
            .await
            .unwrap();
        }
        node
    }

    fn declaration(ops: &[&str]) -> PluginDataDeclaration {
        PluginDataDeclaration {
            collections: vec!["Note".into()],
            ops: ops.iter().map(|op| (*op).to_owned()).collect(),
            stamped: BTreeMap::new(),
        }
    }

    fn query(id: &str, query: Value) -> Value {
        let mut query = query;
        let object = query.as_object_mut().unwrap();
        object.entry("collection").or_insert(json!("Note"));
        object.entry("filter").or_insert(json!({}));
        object.entry("fields").or_insert(json!(["body"]));
        json!({"id": id, "query": query})
    }

    /// Runs a plugin that asks for `requests` once and echoes the answers.
    async fn ask(
        data: Option<PluginDataDeclaration>,
        node: &Arc<defra_node::Node>,
        requests: Value,
    ) -> crate::plugin::executor::PluginCall {
        let canned = json!({"data_calls": {"requests": requests, "state": {"page": 1}}});
        let (home, mut record) = installed_plugin(
            &asking_plugin_wat("data_calls", "data_results", &canned, false),
            None,
        );
        record.declaration.data = data;
        store::write_record(home.path(), &record).unwrap();
        PluginExecutor::new(Some(home.path().to_owned()))
            .call_with_data(
                &record,
                json!({}),
                DataCaller::for_agent(node.clone(), NODE, AGENT).unwrap(),
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .unwrap()
    }

    fn results_of(
        call: &crate::plugin::executor::PluginCall,
    ) -> BTreeMap<String, RoundResult<DataQueryResponse>> {
        assert_eq!(
            call.outcome.verdict,
            PluginVerdict::Success,
            "{}",
            call.outcome.diagnostics
        );
        serde_json::from_value(call.outcome.output["data_results"].clone()).unwrap()
    }

    fn bodies(answer: &RoundResult<DataQueryResponse>) -> Vec<String> {
        match answer {
            RoundResult::Result { result } => result
                .rows
                .iter()
                .map(|row| row["body"].as_str().unwrap().to_owned())
                .collect(),
            RoundResult::Error { error } => panic!("refused: {error}"),
        }
    }

    fn refusal(answer: &RoundResult<DataQueryResponse>) -> &str {
        match answer {
            RoundResult::Error { error } => error,
            RoundResult::Result { .. } => panic!("expected a refusal"),
        }
    }

    #[nuclei::test]
    async fn data_calls_query_substitutes_caller_did() {
        let node = node_with(&[(AGENT, "mine"), ("did:key:z6Mkother", "theirs")]).await;
        let call = ask(
            Some(declaration(&["query"])),
            &node,
            json!([query(
                "q",
                json!({"filter": {"owner": {"_eq": "$caller.did"}}, "limit": 10})
            )]),
        )
        .await;
        assert_eq!(bodies(&results_of(&call)["q"]), ["mine"]);
        assert_eq!(call.outcome.output["state"], json!({"page": 1}));
    }

    #[nuclei::test]
    async fn operator_data_call_uses_selected_node_and_declared_grant() {
        let node = node_with(&[(NODE, "mine"), ("did:key:z6Mkother", "theirs")]).await;
        let requests = json!([query(
            "q",
            json!({"filter": {"owner": {"_eq": "$caller.did"}}, "limit": 10})
        )]);
        let canned = json!({"data_calls": {"requests": requests, "state": {}}});
        let (home, mut record) = installed_plugin(
            &asking_plugin_wat("data_calls", "data_results", &canned, false),
            None,
        );
        record.declaration.data = Some(declaration(&["query"]));
        store::write_record(home.path(), &record).unwrap();
        let caller = DataCaller::operator(
            ConfigAccess::local_as(node, identity::Did::new(NODE.to_owned()).unwrap()),
            "did:key:z6Mkruntime",
        )
        .unwrap();
        let call = PluginExecutor::new(Some(home.path().to_owned()))
            .call_with_data(
                &record,
                json!({}),
                caller,
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .unwrap();
        assert_eq!(bodies(&results_of(&call)["q"]), ["mine"]);
    }

    #[nuclei::test]
    async fn data_calls_query_outside_the_grant_is_refused() {
        let node = node_with(&[(NODE, "mine")]).await;
        let call = ask(
            Some(declaration(&["query"])),
            &node,
            json!([
                query("other", json!({"collection": "Other", "limit": 1})),
                query("runtime", json!({"collection": "AgentRequest", "limit": 1})),
            ]),
        )
        .await;
        let answers = results_of(&call);
        let help = r#"config {"argv":["help","source","plugin"]}"#;
        let other = refusal(&answers["other"]);
        assert!(
            other.contains("data.collections") && other.contains(help),
            "{other}"
        );
        let runtime = refusal(&answers["runtime"]);
        assert!(
            runtime.contains("data.collections") && runtime.contains(help),
            "{runtime}"
        );

        let call = ask(
            Some(declaration(&["insert"])),
            &node,
            json!([query("q", json!({"limit": 1}))]),
        )
        .await;
        let query_results = results_of(&call);
        let missing_query = refusal(&query_results["q"]);
        assert!(
            missing_query.contains("data.ops") && missing_query.contains(help),
            "{missing_query}"
        );
    }

    #[nuclei::test]
    async fn data_calls_query_with_a_bad_field_name_is_refused() {
        let node = node_with(&[(NODE, "mine")]).await;
        let call = ask(
            Some(declaration(&["query"])),
            &node,
            json!([
                query("field", json!({"fields": ["body } { owner"], "limit": 1})),
                query(
                    "filter",
                    json!({"filter": {"body } x": {"_eq": "a"}}, "limit": 1})
                ),
                query("unknown", json!({"fields": ["nope"], "limit": 1})),
            ]),
        )
        .await;
        let answers = results_of(&call);
        for id in ["field", "filter", "unknown"] {
            refusal(&answers[id]);
        }
    }

    #[nuclei::test]
    async fn data_calls_query_returns_rows_after_offset() {
        let node = node_with(&[(NODE, "a"), (NODE, "b"), (NODE, "c")]).await;
        let ordered = |id: &str, extra: Value| {
            let mut request = json!({"order": {"body": "ASC"}});
            request
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            query(id, request)
        };
        let call = ask(
            Some(declaration(&["query"])),
            &node,
            json!([
                ordered("window", json!({"offset": 1, "limit": 2})),
                ordered("wide", json!({"offset": 1, "limit": 256})),
                ordered("start", json!({"limit": 2})),
            ]),
        )
        .await;
        let answers = results_of(&call);
        assert_eq!(bodies(&answers["window"]), ["b", "c"]);
        assert_eq!(bodies(&answers["wide"]), ["b", "c"]);
        assert_eq!(bodies(&answers["start"]), ["a", "b"]);
    }

    #[nuclei::test]
    async fn offered_host_services_shape_the_guest_input_as_the_lean_model() {
        use afterburner_core::manifold::NetAccess;
        use gents_lean_vocab::families::plugin_host_calls_prepared::{GuestField, PreparedOutput};
        use sha2::{Digest, Sha256};
        let node = node_with(&[]).await;
        let caller_input = json!({
            "state": "caller",
            "http_results": {"forged": true},
            "data_results": {"forged": true},
            "value": 1
        });
        for case in gents_lean_vocab::families::plugin_host_calls_prepared::cases::<String>() {
            let i = &case.input;
            let (home, mut record) = installed_echo();
            let mut granted = gents_pack::plugin::Manifold::sealed();
            granted.net = match i.net.as_str() {
                "sealed" => NetAccess::None,
                "no_hosts" => NetAccess::OutboundHttp(Some(Vec::new())),
                "hosts" => NetAccess::OutboundHttp(Some(vec!["api.example.com".to_owned()])),
                other => panic!("unmodelled network grant {other}"),
            };
            granted.http_timeout_ms = i.http_timeout_ms;
            record.declaration.manifold = Some(serde_json::to_value(&granted).unwrap());
            record.granted = Some(granted);
            record.declaration.data = i.data_declared.then(|| declaration(&["query"]));
            store::write_record(home.path(), &record).unwrap();
            let executor = PluginExecutor::new(Some(home.path().to_owned()));
            let call = if i.data_caller {
                let caller = DataCaller::for_agent(node.clone(), NODE, AGENT).unwrap();
                executor
                    .call_with_data(
                        &record,
                        caller_input.clone(),
                        caller,
                        &gents_loop::tool::ToolCallEnvelope::default(),
                    )
                    .await
            } else {
                executor
                    .call(
                        &record,
                        caller_input.clone(),
                        &gents_loop::tool::ToolCallEnvelope::default(),
                    )
                    .await
            }
            .unwrap();
            let canonical =
                gents_session::workspace::canonical_json_string(&call.outcome.output).unwrap();
            assert_eq!(
                call.receipt.input_digest,
                format!("sha256:{:x}", Sha256::digest(canonical.as_bytes())),
                "{:?}",
                case.input
            );
            let mut guest: Vec<GuestField> = call
                .outcome
                .output
                .as_object()
                .unwrap()
                .iter()
                .map(|(key, value)| GuestField {
                    key: key.clone(),
                    host_set: match caller_input.get(key) {
                        Some(original) if original == value => false,
                        None if *value == json!(true) => true,
                        _ => panic!(
                            "{:?}: {key} = {value} is neither the caller's value nor a host flag",
                            case.input
                        ),
                    },
                })
                .collect();
            guest.sort_by(|a, b| a.key.cmp(&b.key));
            case.check(PreparedOutput {
                guest,
                host_http_timeout_ms: call
                    .receipt
                    .authority
                    .unwrap()
                    .host_http
                    .map(|http| http.timeout_ms.unwrap()),
            });
        }
    }

    #[nuclei::test]
    async fn data_call_with_an_unknown_key_is_a_bad_output() {
        let node = node_with(&[(NODE, "mine")]).await;
        let mut request = query("a", json!({"limit": 1}));
        request["extra"] = json!(true);
        let call = ask(Some(declaration(&["query"])), &node, json!([request])).await;
        assert_eq!(call.outcome.verdict, PluginVerdict::BadOutput);
        assert!(
            call.outcome.diagnostics.contains("DataCall"),
            "{}",
            call.outcome.diagnostics
        );
    }
}

mod tool_writes {
    use std::collections::BTreeMap;

    use gents_protocol::job::{PluginDataDeclaration, StampedField};
    use serde_json::{json, Value};

    use super::*;
    use crate::call::lifecycle::admission_fixture::{
        published_admission, PublishedAdmissionOptions,
    };
    use gents_store::config_client::ConfigAccess;

    const NODE: &str = "did:key:z6Mknode";

    fn grant(
        collections: &[&str],
        stamped: &[(&str, StampedField)],
        fields: &[(&str, &[&str])],
    ) -> (PluginDataDeclaration, BTreeMap<String, Vec<String>>) {
        (
            PluginDataDeclaration {
                collections: collections.iter().map(|c| (*c).to_owned()).collect(),
                ops: vec!["insert".to_owned()],
                stamped: stamped
                    .iter()
                    .map(|(field, stamp)| ((*field).to_owned(), *stamp))
                    .collect(),
            },
            fields
                .iter()
                .map(|(collection, names)| {
                    (
                        (*collection).to_owned(),
                        names.iter().map(|n| (*n).to_owned()).collect(),
                    )
                })
                .collect(),
        )
    }

    fn insert(collection: &str, body: &str) -> Value {
        json!({"op": "insert", "collection": collection, "fields": {"body": body}})
    }

    struct Finished {
        node: Arc<defra_node::Node>,
        path: std::path::PathBuf,
        tool_row: Value,
        result: Result<String, String>,
    }

    impl Finished {
        async fn bodies(&self, collection: &str) -> Vec<String> {
            let rows = ConfigAccess::local(self.node.clone())
                .execute(&format!("{{ {collection} {{ body }} }}"))
                .await
                .unwrap();
            rows["data"][collection]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row["body"].as_str().unwrap().to_owned())
                .collect()
        }

        async fn finish(self) {
            self.node.shutdown().await.expect("node shutdown");
            std::fs::remove_dir_all(self.path).unwrap();
        }
    }

    /// Runs the echo plugin, which returns `output` as its result, as the model
    /// tool of one admitted tool call, then terminalizes that call with the
    /// result the tool returned.
    async fn run(
        name: &str,
        data: Option<(PluginDataDeclaration, BTreeMap<String, Vec<String>>)>,
        output: Value,
    ) -> Finished {
        run_with_terminal(name, data, output, false).await
    }

    /// `transient_terminal` makes the first terminal transaction fail with a
    /// conflict the transaction owner replays.
    async fn run_with_terminal(
        name: &str,
        data: Option<(PluginDataDeclaration, BTreeMap<String, Vec<String>>)>,
        output: Value,
        transient_terminal: bool,
    ) -> Finished {
        let admission = published_admission(PublishedAdmissionOptions {
            name: name.to_owned(),
            ..Default::default()
        })
        .await
        .expect("publish canonical native tool admission");
        let (node, path, mut call) = (admission.node, admission.path, admission.tool);
        node.add_collection(
            "type Stamped { body: String job_row_doc_id: String } type Plain { body: String }",
        )
        .await
        .unwrap();
        let (home, mut record) = installed_echo();
        if let Some((declaration, fields)) = data {
            record.declaration.data = Some(declaration);
            record.data_collection_fields = fields;
        }
        store::write_record(home.path(), &record).unwrap();
        let executor = Arc::new(PluginExecutor::new(Some(home.path().to_owned())));
        let node_did = node.node_identity_did().unwrap();
        // Plugin writes commit in the admitted call's own terminal transaction,
        // so the data actor must be that call's Agent, not a fresh binding.
        let agent_did = call.actor().as_str().to_owned();
        let tool = PluginTool::resolve(executor, &tool_ref(Some(&record.digest)), None)
            .unwrap()
            .with_agent_data(node.clone(), node_did, Some(agent_did.as_str()))
            .unwrap();
        let doc_id = call.doc_id().unwrap().to_owned();
        let registry = gents_loop::live_output::LiveToolOutputRegistry::default();
        let writer = registry.writer_for(doc_id.clone()).await;
        writer
            .record_deferred_writes(gents_loop::live_output::DeferredToolWrites::new(
                "independent host observation",
            ))
            .await
            .unwrap();
        let scope_call = gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry {
            identity: Some(
                gents_loop::tool_call_lifecycle::runtime::ToolRequestIdentity::new(
                    None,
                    Some(NODE.into()),
                    None,
                    None,
                ),
            ),
            live_output: Some(writer),
            session_id: Some(format!("session-{name}")),
            ..gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(
                None,
                nuclei::sync::CancellationToken::new(),
            )
        }
        .call();

        let dispatched = tool
            .call_with_receipt(output.to_string(), &scope_call)
            .await;
        if let Some(writes) = dispatched.deferred_writes {
            registry
                .writer_for(doc_id.clone())
                .await
                .record_deferred_writes(writes)
                .await
                .unwrap();
        }
        let result = dispatched.result.map_err(|error| error.to_string());
        let pending = registry.deferred_writes(&doc_id).await.unwrap();
        assert_eq!(
            pending.downcast_ref::<&'static str>(),
            Some(&"independent host observation"),
        );
        call.stage_deferred_writes(Some(pending));
        if transient_terminal {
            crate::call::lifecycle::delivery::fail_next_terminal_for_test(&doc_id);
        }
        match &result {
            Ok(text) => call.complete(text).await.unwrap(),
            Err(text) => call
                .fail(
                    text,
                    gents_loop::tool_call_lifecycle::FailureClass::ToolReturnedError,
                )
                .await
                .unwrap(),
        }
        assert!(
            !transient_terminal
                || !crate::call::lifecycle::delivery::terminal_failure_pending_for_test(&doc_id),
            "the first terminal transaction must have failed before the replay"
        );
        // AgentToolCall rows are owned by the Agent; the node identity cannot read them.
        let tool_row = call
            .access()
            .unwrap()
            .execute(&format!(
                r#"{{ AgentToolCall(docID: "{doc_id}") {{ lifecycle_state }} }}"#
            ))
            .await
            .unwrap()["data"]["AgentToolCall"][0]
            .clone();
        Finished {
            node,
            path,
            tool_row,
            result,
        }
    }

    #[nuclei::test]
    async fn data_plugin_tool_writes_commit_with_its_tool_row() {
        let data = grant(&["Plain"], &[], &[("Plain", &["body"])]);
        let done = run(
            "tool-writes-commit",
            Some(data),
            json!({"response": "ok", "writes": [insert("Plain", "x")]}),
        )
        .await;
        assert_eq!(done.tool_row["lifecycle_state"], "completed");
        assert_eq!(done.bodies("Plain").await, ["x"]);
        let text = done.result.as_ref().unwrap();
        assert!(text.contains("\"response\":\"ok\""), "{text}");
        assert!(
            !text.contains("\"writes\""),
            "the model sees the output, not the writes: {text}"
        );
        done.finish().await;
    }

    #[nuclei::test]
    async fn replayed_terminal_commits_the_writes_that_travel_with_the_call_once() {
        let data = grant(&["Plain"], &[], &[("Plain", &["body"])]);
        let done = run_with_terminal(
            "tool-writes-replay",
            Some(data),
            json!({"response": "ok", "writes": [insert("Plain", "x")]}),
            true,
        )
        .await;
        assert_eq!(done.tool_row["lifecycle_state"], "completed");
        assert_eq!(done.bodies("Plain").await, ["x"]);
        done.finish().await;
    }

    #[nuclei::test]
    async fn refused_plugin_tool_write_fails_the_tool_and_commits_no_document() {
        let data = grant(&["Plain"], &[], &[("Plain", &["body"])]);
        let done = run(
            "tool-writes-refused",
            Some(data),
            json!({"writes": [insert("Plain", "x"), insert("Elsewhere", "y")]}),
        )
        .await;
        assert_eq!(done.tool_row["lifecycle_state"], "failed");
        assert!(done.bodies("Plain").await.is_empty());
        done.finish().await;
    }

    #[nuclei::test]
    async fn non_job_stamp_context_refuses_job_only_stamps() {
        let data = grant(
            &["Stamped"],
            &[("job_row_doc_id", StampedField::JobRowDocId)],
            &[("Stamped", &["body", "job_row_doc_id"])],
        );
        let done = run(
            "tool-writes-job-stamp",
            Some(data),
            json!({"writes": [insert("Stamped", "x")]}),
        )
        .await;
        assert_eq!(done.tool_row["lifecycle_state"], "failed");
        assert!(done.bodies("Stamped").await.is_empty());
        done.finish().await;
    }

    #[nuclei::test]
    async fn plugin_without_data_is_unaffected() {
        let output = json!({"writes": [insert("Plain", "x")]});
        let done = run("tool-writes-no-data", None, output.clone()).await;
        assert_eq!(done.tool_row["lifecycle_state"], "completed");
        assert!(done.bodies("Plain").await.is_empty());
        let text: Value = serde_json::from_str(done.result.as_ref().unwrap()).unwrap();
        assert_eq!(text["writes"], output["writes"]);
        done.finish().await;
    }

    #[nuclei::test]
    async fn stamp_scoped_to_written_collection() {
        let data = || {
            grant(
                &["Stamped", "Plain"],
                &[("job_row_doc_id", StampedField::JobRowDocId)],
                &[
                    ("Stamped", &["body", "job_row_doc_id"]),
                    ("Plain", &["body"]),
                ],
            )
        };
        let plain = run(
            "tool-writes-scope-plain",
            Some(data()),
            json!({"writes": [insert("Plain", "x")]}),
        )
        .await;
        assert_eq!(plain.tool_row["lifecycle_state"], "completed");
        assert_eq!(plain.bodies("Plain").await, ["x"]);
        plain.finish().await;
        let stamped = run(
            "tool-writes-scope-stamped",
            Some(data()),
            json!({"writes": [insert("Stamped", "x")]}),
        )
        .await;
        assert_eq!(stamped.tool_row["lifecycle_state"], "failed");
        stamped.finish().await;
    }
}

mod job_calls {
    use std::collections::BTreeMap;

    use gents_protocol::job::{
        ChildOutputResponse, JobResultResponse, JobState, PluginJobDeclaration, RoundResult,
    };
    use serde_json::{json, Value};

    use super::*;
    use crate::background::job::driver::{settle_plugin_job, Settlement};
    use crate::background::job::input::tests::open;
    use crate::background::status::ProcessControlScope;
    use crate::call::lifecycle::admission_fixture::{
        fixture_job_pin, published_admission, PublishedAdmission, PublishedAdmissionOptions,
    };
    use crate::plugin::data::StampContext;
    use crate::plugin::executor::PluginCall;
    use crate::plugin::job_calls::JobCaller;
    use gents_pack::plugin::PluginVerdict;
    use gents_protocol::job::keys::{job_session_id, job_spawn_key};
    use gents_protocol::tool_call::AwaitMode;

    fn tool_output() -> StampContext {
        StampContext::ToolOutput {
            caller_did: "did:test:test".into(),
            session_id: "session".into(),
            request_doc_id: "request".into(),
            tool_call_doc_id: "tool".into(),
        }
    }

    fn scope(session_id: &str) -> ProcessControlScope {
        ProcessControlScope {
            request_id: "caller".into(),
            session_id: session_id.into(),
            node_did: "did:test:test".into(),
            requester_did: None,
        }
    }

    /// Runs a plugin of `team/plugin` that asks for `requests` once and echoes
    /// the answers.
    async fn run(requests: Value, declared: bool, caller: JobCaller) -> PluginCall {
        let canned = json!({"job_calls": {"requests": requests}});
        let (home, mut record) = installed_plugin(
            &asking_plugin_wat("job_calls", "job_results", &canned, false),
            None,
        );
        record.declaration.job = PluginJobDeclaration(declared);
        // The call's wall-clock budget spans the host's database reads that
        // serve each round; these tests exercise the answers, not that cut,
        // so the declared budget is the host ceiling, past any run
        // (`WallClockBound` `"unreached"`).
        record.declaration.limits = Some(gents_pack::pack::PluginLimits {
            wall_clock_secs: Some(gents_protocol::plugin::MAX_DECLARED_WALL_CLOCK_SECS),
            ..Default::default()
        });
        record.granted =
            store::grant_on_install(home.path(), &record.namespace, &record.declaration, true)
                .unwrap();
        store::write_record(home.path(), &record).unwrap();
        PluginExecutor::new(Some(home.path().to_owned()))
            .call_with_jobs(
                &record,
                json!({}),
                caller,
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .unwrap()
    }

    fn answers<T>(call: &PluginCall) -> BTreeMap<String, RoundResult<T>>
    where
        T: serde::de::DeserializeOwned,
    {
        assert_eq!(
            call.outcome.verdict,
            PluginVerdict::Success,
            "{}",
            call.outcome.diagnostics
        );
        serde_json::from_value(call.outcome.output["job_results"].clone()).unwrap()
    }

    fn child_output(id: &str, slots: &[&str], offset: u64, limit: u64) -> Value {
        json!({"id": id, "child_output": {"slots": slots, "offset": offset, "limit": limit}})
    }

    fn result_request(id: &str, row_doc_id: &str, offset: u64, limit: u64) -> Value {
        json!({"id": id, "result": {"row_doc_id": row_doc_id, "offset": offset, "limit": limit}})
    }

    async fn completed_child(admission: &PublishedAdmission, text: &str) -> String {
        use crate::call::lifecycle::admission_fixture::complete_child_managed_verified;
        use gents_protocol::request_lifecycle::{SessionMessageCause, SessionMessageTarget};

        let tool = &admission.tool;
        let access = tool.access().unwrap();
        let agent_did = tool.actor().as_str();
        let chain = tool.doc_id().unwrap().to_owned();
        let cause = SessionMessageCause {
            caller_node_did: admission.node_did.clone(),
            caller_agent_did: agent_did.to_owned(),
            caller_session_id: tool.session_id().to_owned(),
            caller_requester_did: tool.requester_did().map(str::to_owned),
            caller_request_id: tool.request_id().to_owned(),
            caller_request_doc_id: tool.request_doc_id().unwrap().to_owned(),
            caller_hop: 0,
            tool_call_id: tool.tool_call_id().to_owned(),
            tool_call_doc_id: chain.clone(),
            correlation: None,
        };
        let session = job_session_id(&chain, "slot-a", 0);
        let target = SessionMessageTarget {
            node_did: admission.node_did.clone(),
            agent_did: agent_did.to_owned(),
            session_id: session.clone(),
        };
        let request_id = uuid::Uuid::new_v4().to_string();
        let create = gents_session::request::lifecycle::materialize::build_session_message_request(
            &cause,
            &target,
            gents_session::request::lifecycle::materialize::SessionMessageRequest {
                content: "child work",
                title: Some("child"),
                request_id: &request_id,
                retry_key: Some(job_spawn_key(&chain, "slot-a", 0)),
                hop: 1,
                input: gents_protocol::request_input::RequestInput {
                    session_creation: Some(
                        gents_protocol::request_input::SessionCreationIntent::PluginJob,
                    ),
                    ..Default::default()
                },
            },
            &access.managed_agent_signer().unwrap(),
        )
        .await
        .unwrap();
        let mut wrong_pin = create.clone();
        wrong_pin.retry_key = Some(job_spawn_key("wrong-root", "slot-a", 0));
        let wrong_plan =
            gents_session::session::message::Plan::request(session.clone(), 1, wrong_pin);
        let rejected = access
            .transact_write("test.job_calls.wrong_pin", |txn| {
                let (cause, plan) = (&cause, &wrong_plan);
                Box::pin(async move {
                    gents_session::session::message::stage_planned_write_in_txn(
                        txn,
                        &gents_session::session::message::NoSessionMessageGoals,
                        cause,
                        plan,
                    )
                    .await?;
                    Ok::<_, anyhow::Error>(())
                })
            })
            .await;
        let escaped = gents_store::graphql::escape_graphql_string(&session);
        let absent = access.execute(&format!(
            r#"{{ AgentSession(filter: {{ session_id: {{ _eq: "{escaped}" }} }}) {{ _docID }} AgentRequest(filter: {{ session_id: {{ _eq: "{escaped}" }} }}) {{ _docID }} }}"#
        )).await.unwrap();
        assert!(absent["data"]["AgentSession"]
            .as_array()
            .unwrap()
            .is_empty());
        assert!(absent["data"]["AgentRequest"]
            .as_array()
            .unwrap()
            .is_empty());

        let plan = gents_session::session::message::Plan::request(session.clone(), 1, create);
        let staged_before_abort = std::sync::atomic::AtomicBool::new(false);
        let rolled_back: anyhow::Result<()> = access
            .transact_write("test.job_calls.rollback", |txn| {
                let (cause, plan, staged) = (&cause, &plan, &staged_before_abort);
                Box::pin(async move {
                    gents_session::session::message::stage_planned_write_in_txn(
                        txn,
                        &gents_session::session::message::NoSessionMessageGoals,
                        cause,
                        plan,
                    )
                    .await?;
                    staged.store(true, std::sync::atomic::Ordering::SeqCst);
                    anyhow::bail!("abort the opening transaction")
                })
            })
            .await;
        assert!(
            staged_before_abort.load(std::sync::atomic::Ordering::SeqCst),
            "{rolled_back:?}"
        );
        let absent = access.execute(&format!(
            r#"{{ AgentSession(filter: {{ session_id: {{ _eq: "{escaped}" }} }}) {{ _docID }} AgentRequest(filter: {{ session_id: {{ _eq: "{escaped}" }} }}) {{ _docID }} }}"#
        )).await.unwrap();
        assert!(absent["data"]["AgentSession"]
            .as_array()
            .unwrap()
            .is_empty());
        assert!(absent["data"]["AgentRequest"]
            .as_array()
            .unwrap()
            .is_empty());
        let committed = access
            .transact_write("test.job_calls.child", |txn| {
                let (cause, plan) = (&cause, &plan);
                Box::pin(async move {
                    gents_session::session::message::stage_planned_write_in_txn(
                        txn,
                        &gents_session::session::message::NoSessionMessageGoals,
                        cause,
                        plan,
                    )
                    .await?;
                    Ok::<_, anyhow::Error>(())
                })
            })
            .await;
        for case in gents_lean_vocab::families::contracts_plugin_job_opening::cases::<String>() {
            let commits = match case.input.name.as_str() {
                "valid" => committed.is_ok(),
                "wrong_pin" => rejected.is_ok(),
                "failed_transaction" => rolled_back.is_ok(),
                other => panic!("unknown modeled plugin-job opening attempt {other}"),
            };
            case.check(
                gents_lean_vocab::families::contracts_plugin_job_opening::PluginJobOpeningOutput {
                    commits,
                },
            );
        }
        committed.unwrap();

        let origin = gents_session::session::origin::verified_creation_origin(
            &access,
            &gents_protocol::session::SessionScope {
                node_did: admission.node_did.clone(),
                session_id: session,
                requester_did: Some(agent_did.to_owned()),
            },
        )
        .await
        .unwrap()
        .expect("the child has a verified creation receipt");
        assert_eq!(
            origin.cause,
            gents_protocol::session::SessionCreationCause::PluginJob
        );
        let starter = origin
            .starter
            .expect("the receipt identifies the actual parent");
        assert_eq!(starter.scope.session_id, tool.session_id());
        assert_eq!(starter.cause_request_doc_id, tool.request_doc_id().unwrap());

        let response = admission.client.execute(&format!(
            r#"{{ Agent(filter: {{ agent_did: {{ _eq: "{}" }} }}, limit: 2) {{ agent_did creation_nonce }} }}"#,
            gents_store::graphql::escape_graphql_string(agent_did)
        )).await.unwrap();
        let [row] = response["data"]["Agent"].as_array().unwrap().as_slice() else {
            panic!("expected one held Agent binding");
        };
        let binding = gents_protocol::agent_identity::AgentIdentityBinding {
            agent_did: row["agent_did"].as_str().unwrap().to_owned(),
            creation_nonce: row["creation_nonce"].as_str().unwrap().to_owned(),
        };
        let agent =
            gents_store::identity::resolve_agent_identity(admission.runtime.as_ref(), &binding)
                .unwrap();
        complete_child_managed_verified(
            &admission.node,
            &request_id,
            text,
            agent.as_ref(),
            admission.runtime.clone(),
        )
        .await;
        chain
    }

    /// A background job row pinned to `plugin_ref`.
    async fn job_row(name: &str, plugin_ref: &str) -> PublishedAdmission {
        let mut admission = published_admission(PublishedAdmissionOptions {
            name: name.to_owned(),
            real_identity: true,
            await_mode: AwaitMode::Background,
            job_pin: true,
            ..Default::default()
        })
        .await
        .unwrap();
        assert!(admission
            .tool
            .publish_background_receipt("started")
            .await
            .unwrap());
        let mutation = format!(
            r#"mutation($pin: JSON) {{ update_AgentToolCall(filter: {{ _docID: {{ _eq: "{}" }} }}, input: {{ job_pin: $pin, has_job_pin: true }}) {{ _docID }} }}"#,
            admission.tool.doc_id().unwrap()
        );
        let pin = json!({"pin": gents_protocol::job::JobPin {
            plugin_ref: plugin_ref.to_owned(),
            chain_root_doc_id: admission.tool.doc_id().unwrap().to_owned(),
            ..fixture_job_pin()
        }});
        admission
            .tool
            .access()
            .unwrap()
            .transact_write("test.job_calls.pin", |txn| {
                let (mutation, pin) = (&mutation, &pin);
                Box::pin(async move { txn.execute_with_variables(mutation, pin).await })
            })
            .await
            .unwrap();
        admission
    }

    async fn settle(admission: &mut PublishedAdmission, text: &str) {
        settle_plugin_job(&mut admission.tool, Settlement::Result(json!(text)))
            .await
            .unwrap();
    }

    async fn finish(admission: PublishedAdmission) {
        admission.node.shutdown().await.expect("node shutdown");
        let _ = std::fs::remove_dir_all(admission.path);
    }

    fn tool_output_for(admission: &PublishedAdmission) -> StampContext {
        StampContext::ToolOutput {
            caller_did: admission.tool.actor().as_str().to_owned(),
            session_id: admission.tool.session_id().to_owned(),
            request_doc_id: admission.tool.request_doc_id().unwrap().to_owned(),
            tool_call_doc_id: admission.tool.doc_id().unwrap().to_owned(),
        }
    }

    fn row_scope(admission: &PublishedAdmission) -> ProcessControlScope {
        ProcessControlScope {
            request_id: "caller".into(),
            session_id: admission.tool.session_id().into(),
            node_did: admission.tool.node_did().into(),
            requester_did: admission.tool.requester_did().map(str::to_owned),
        }
    }

    fn page_of(call: &PluginCall) -> JobResultResponse {
        match answers::<JobResultResponse>(call).remove("r").unwrap() {
            RoundResult::Result { result } => result,
            RoundResult::Error { error } => panic!("refused: {error}"),
        }
    }

    fn refusal(call: &PluginCall) -> String {
        match answers::<JobResultResponse>(call).remove("r").unwrap() {
            RoundResult::Error { error } => error,
            RoundResult::Result { .. } => panic!("expected a refusal"),
        }
    }

    #[nuclei::test]
    async fn job_calls_child_output_pages_terminal_text_capped_at_result_bytes() {
        let admission = job_row("job-calls-child-pages", "team/plugin").await;
        let chain = completed_child(&admission, "twelve bytes").await;
        let caller = JobCaller::new(
            admission.node.clone(),
            row_scope(&admission),
            tool_output_for(&admission),
        )
        .with_agent_access(admission.tool.access().unwrap())
        .with_children(vec![chain], 5);
        let call = run(
            json!([
                child_output("head", &["slot-a"], 0, 100),
                child_output("middle", &["slot-a"], 5, 100),
                child_output("tail", &["slot-a"], 10, 100),
                child_output("short", &["slot-a"], 0, 3),
                child_output("missing", &["nope"], 0, 100),
            ]),
            true,
            caller,
        )
        .await;
        let answers = answers::<ChildOutputResponse>(&call);
        let slot = |id: &str| match &answers[id] {
            RoundResult::Result { result } => result.slots["slot-a"].clone(),
            RoundResult::Error { error } => panic!("refused: {error}"),
        };
        assert_eq!(
            (slot("head").text, slot("head").truncated),
            ("twelv".into(), true)
        );
        assert_eq!(
            (slot("middle").text, slot("middle").truncated),
            ("e byt".into(), true)
        );
        assert_eq!(
            (slot("tail").text, slot("tail").truncated),
            ("es".into(), false)
        );
        assert_eq!(
            (slot("short").text, slot("short").truncated),
            ("twe".into(), true)
        );
        assert!(
            matches!(&answers["missing"], RoundResult::Error { error } if error.contains("nope"))
        );
        finish(admission).await;
    }

    #[nuclei::test]
    async fn job_calls_result_pages_a_result_over_4000_bytes_byte_identically() {
        let text = "0123456789abcdef".repeat(563);
        assert!(text.len() > 4000);
        let mut admission = job_row("job-calls-result-pages", "team/plugin").await;
        settle(&mut admission, &text).await;
        let row = admission.tool.doc_id().unwrap().to_owned();
        let mut paged = String::new();
        loop {
            let caller = JobCaller::new(
                admission.node.clone(),
                row_scope(&admission),
                tool_output_for(&admission),
            )
            .with_agent_access(admission.tool.access().unwrap());
            let offset = paged.len() as u64;
            let call = run(
                json!([result_request("r", &row, offset, 4000)]),
                true,
                caller,
            )
            .await;
            let page = page_of(&call);
            assert_eq!(page.row_doc_id, row);
            assert_eq!(page.state, JobState::Completed);
            assert_eq!((page.offset, page.total_bytes), (offset, text.len() as u64));
            assert!(page.result.len() <= 4000);
            paged.push_str(&page.result);
            if !page.truncated {
                break;
            }
        }
        assert_eq!(paged, text);
        finish(admission).await;
    }

    #[nuclei::test]
    async fn job_calls_result_refuses_a_row_outside_scope_or_of_another_plugin() {
        let mut ours = job_row("job-calls-result-ours", "team/plugin").await;
        settle(&mut ours, "done").await;
        let row = ours.tool.doc_id().unwrap().to_owned();
        let missing_access =
            JobCaller::new(ours.node.clone(), row_scope(&ours), tool_output_for(&ours));
        let call = run(
            json!([result_request("r", &row, 0, 100)]),
            true,
            missing_access,
        )
        .await;
        assert!(refusal(&call).contains("scope"), "{}", refusal(&call));
        let missing_access =
            JobCaller::new(ours.node.clone(), row_scope(&ours), tool_output_for(&ours));
        let call = run(
            json!([child_output("c", &["slot-a"], 0, 100)]),
            true,
            missing_access,
        )
        .await;
        assert!(matches!(
            &answers::<ChildOutputResponse>(&call)["c"],
            RoundResult::Error { error } if error.contains("scope")
        ));
        let mut outside_scope = row_scope(&ours);
        outside_scope.session_id = "another-session".into();
        let outsider = JobCaller::new(ours.node.clone(), outside_scope, tool_output_for(&ours))
            .with_agent_access(ours.tool.access().unwrap());
        let call = run(json!([result_request("r", &row, 0, 100)]), true, outsider).await;
        assert!(refusal(&call).contains("scope"), "{}", refusal(&call));
        let missing = JobCaller::new(ours.node.clone(), row_scope(&ours), tool_output_for(&ours))
            .with_agent_access(ours.tool.access().unwrap());
        let call = run(
            json!([result_request("r", "no-such-row", 0, 100)]),
            true,
            missing,
        )
        .await;
        assert!(refusal(&call).contains("scope"), "{}", refusal(&call));
        let mut node_stamp = tool_output_for(&ours);
        if let StampContext::ToolOutput { caller_did, .. } = &mut node_stamp {
            *caller_did = ours.node_did.clone();
        }
        let node_caller = JobCaller::new(ours.node.clone(), row_scope(&ours), node_stamp)
            .with_agent_access(ours.tool.access().unwrap());
        let call = run(
            json!([result_request("r", &row, 0, 100)]),
            true,
            node_caller,
        )
        .await;
        assert!(refusal(&call).contains("scope"), "{}", refusal(&call));
        finish(ours).await;

        let mut theirs = job_row("job-calls-result-theirs", "other/plugin").await;
        settle(&mut theirs, "done").await;
        let row = theirs.tool.doc_id().unwrap().to_owned();
        let caller = JobCaller::new(
            theirs.node.clone(),
            row_scope(&theirs),
            tool_output_for(&theirs),
        )
        .with_agent_access(theirs.tool.access().unwrap());
        let call = run(json!([result_request("r", &row, 0, 100)]), true, caller).await;
        assert!(
            refusal(&call).contains("another plugin"),
            "{}",
            refusal(&call)
        );
        finish(theirs).await;
    }

    #[nuclei::test]
    async fn job_calls_result_on_a_running_row_is_not_terminal_with_the_next_call() {
        let admission = job_row("job-calls-result-running", "team/plugin").await;
        let row = admission.tool.doc_id().unwrap().to_owned();
        let caller = JobCaller::new(
            admission.node.clone(),
            row_scope(&admission),
            tool_output_for(&admission),
        )
        .with_agent_access(admission.tool.access().unwrap());
        let call = run(json!([result_request("r", &row, 0, 100)]), true, caller).await;
        let error = refusal(&call);
        assert!(error.starts_with("not_terminal"), "{error}");
        assert!(error.contains("status"), "{error}");
        finish(admission).await;
    }

    #[nuclei::test]
    async fn callback_invocation_is_not_offered_job_calls_result() {
        let node = open().await;
        let callback = StampContext::Callback {
            caller_did: "did:test:test".into(),
        };
        let requests = json!([result_request("r", "row", 0, 100)]);
        let call = run(
            requests.clone(),
            true,
            JobCaller::new(node.clone(), scope("session"), callback),
        )
        .await;
        assert_eq!(call.outcome.verdict, PluginVerdict::Success);
        assert!(call.outcome.output.get("job_calls").is_none());
        assert!(call.outcome.output.get("job_results").is_none());

        let call = run(
            requests,
            false,
            JobCaller::new(node.clone(), scope("session"), tool_output()),
        )
        .await;
        assert!(call.outcome.output.get("job_calls").is_none());
        node.shutdown().await.expect("node shutdown");
    }

    #[nuclei::test]
    async fn job_calls_answers_are_keyed_by_id_in_job_results() {
        let mut admission = job_row("job-calls-keyed", "team/plugin").await;
        let chain = completed_child(&admission, "child text").await;
        settle(&mut admission, "stored").await;
        let row = admission.tool.doc_id().unwrap().to_owned();
        let caller = JobCaller::new(
            admission.node.clone(),
            row_scope(&admission),
            tool_output_for(&admission),
        )
        .with_agent_access(admission.tool.access().unwrap())
        .with_children(vec![chain], 64);
        let call = run(
            json!([
                child_output("c", &["slot-a"], 0, 100),
                result_request("r", &row, 0, 100)
            ]),
            true,
            caller,
        )
        .await;
        assert_eq!(call.outcome.verdict, PluginVerdict::Success);
        let output = &call.outcome.output["job_results"];
        assert_eq!(
            output.as_object().unwrap().keys().collect::<Vec<_>>(),
            ["c", "r"]
        );
        let RoundResult::Result { result } =
            serde_json::from_value::<RoundResult<ChildOutputResponse>>(output["c"].clone())
                .unwrap()
        else {
            panic!("child_output refused: {output}");
        };
        assert_eq!(result.slots.len(), 1);
        assert_eq!(result.slots["slot-a"].text, "child text");
        assert!(output["c"]["result"]["slots"]["slot-a"]
            .get("truncated")
            .is_none());
        let RoundResult::Result { result } =
            serde_json::from_value::<RoundResult<JobResultResponse>>(output["r"].clone()).unwrap()
        else {
            panic!("result refused: {output}");
        };
        assert_eq!(result.result, "stored");

        let caller = JobCaller::new(
            admission.node.clone(),
            row_scope(&admission),
            tool_output_for(&admission),
        )
        .with_agent_access(admission.tool.access().unwrap());
        let mut unknown = result_request("r", &row, 0, 1);
        unknown["extra"] = json!(true);
        let call = run(json!([unknown]), true, caller).await;
        assert_eq!(call.outcome.verdict, PluginVerdict::BadOutput);
        assert!(
            call.outcome.diagnostics.contains("JobCall"),
            "{}",
            call.outcome.diagnostics
        );
        finish(admission).await;
    }
}

#[test]
fn a_busy_store_resolves_to_its_typed_cause_never_to_not_installed() {
    let (home, _) = installed_echo();
    let executor = PluginExecutor::new(Some(home.path().to_owned()));
    let guard = store::try_lock_store(home.path()).unwrap();
    let busy = executor.resolve("team/plugin", None).unwrap_err();
    assert!(busy.is_busy());
    let erased = anyhow::Error::new(busy).context("building plugin tool");
    assert!(store::PublishedPluginReadError::error_chain_is_busy(
        erased.as_ref()
    ));
    assert_eq!(
        format!("{erased:#}"),
        "building plugin tool: resolving plugin team/plugin: plugin store is busy; retry this pack operation"
    );
    drop(guard);
    assert!(executor.resolve("team/plugin", None).is_ok());
    let missing = executor.resolve("team/missing", None).unwrap_err();
    assert!(!missing.is_busy());
    assert!(!store::PublishedPluginReadError::error_chain_is_busy(
        &missing
    ));
    assert!(
        gents_protocol::error_chain::ErrorChain(&missing)
            .to_string()
            .starts_with("plugin team/missing is not installed: "),
        "{}",
        gents_protocol::error_chain::ErrorChain(&missing)
    );
}

#[nuclei::test]
async fn a_plugin_tool_refused_by_a_busy_store_names_the_cause_once() {
    let (home, _) = installed_echo();
    let executor = Arc::new(PluginExecutor::new(Some(home.path().to_owned())));
    let tool = PluginTool::resolve(executor, &tool_ref(None), None).unwrap();
    let _guard = store::try_lock_store(home.path()).unwrap();
    let dispatched = tool
        .call_with_receipt("{}".into(), &gents_loop::tool::ToolCallEnvelope::default())
        .await;
    let error = dispatched.result.unwrap_err();
    let gents_loop::tool::ToolError::ToolCallError(message) = &error else {
        panic!("expected a plugin tool error: {error}");
    };
    assert_eq!(
        message.to_string(),
        "resolving plugin team/plugin: plugin store is busy; retry this pack operation"
    );
    assert!(dispatched.plugin_receipt.is_some());
}

#[nuclei::test]
async fn a_failed_plugin_attempt_names_its_cause_once() {
    let (home, mut record) = installed_echo();
    record.granted = None;
    record.declaration.limits = Some(gents_pack::pack::PluginLimits {
        max_output_mib: Some(2),
        ..Default::default()
    });
    store::write_record(home.path(), &record).unwrap();
    let executor = Arc::new(PluginExecutor::new(Some(home.path().to_owned())));
    let tool = PluginTool::resolve(executor, &tool_ref(None), None).unwrap();
    let dispatched = tool
        .call_with_receipt("{}".into(), &gents_loop::tool::ToolCallEnvelope::default())
        .await;
    let error = dispatched.result.unwrap_err();
    let gents_loop::tool::ToolError::ToolCallError(message) = &error else {
        panic!("expected a plugin tool error: {error}");
    };
    assert_eq!(
        message.to_string(),
        "executing plugin team/plugin: plugin resource limits have no recorded consent; reinstall with --grant-authority"
    );
    let receipt = dispatched.plugin_receipt.unwrap();
    assert_eq!(receipt.coordinate, "team/plugin");
    assert_eq!(
        receipt.verdict,
        gents_protocol::plugin::PluginExecutionVerdict::AdmissionRefused
    );
}

#[test]
fn an_executor_never_reads_or_recreates_a_home_replaced_after_it_was_built() {
    let (home, _) = installed_echo();
    let executor = PluginExecutor::new(Some(home.path().to_owned()));
    assert!(executor.resolve("team/plugin", None).is_ok());
    let retired = tempfile::tempdir().unwrap();
    std::fs::rename(home.path(), retired.path().join("home")).unwrap();
    std::fs::create_dir(home.path()).unwrap();
    store::bootstrap_store(home.path()).unwrap();
    let error = executor.resolve("team/plugin", None).unwrap_err();
    assert_eq!(error.store_absent(), Some(store::StoreAbsent::Replaced));
    std::fs::remove_dir_all(home.path()).unwrap();
    let error = executor.resolve("team/plugin", None).unwrap_err();
    assert!(error.store_absent().is_some(), "{error:?}");
    assert!(!home.path().exists());
    std::fs::create_dir(home.path()).unwrap();
}
