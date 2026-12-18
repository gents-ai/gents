use super::*;
use crate::config::{BootstrapPolicy, BridgeConfig, HomePolicy, NodeHomePolicy};
use crate::state::resolve_policy;
use serde_json::{json, Value};
use tauri::{ipc::InvokeBody, webview::InvokeRequest, Manager};

fn invoke(
    window: &WebviewWindow<tauri::test::MockRuntime>,
    command: &str,
    arguments: Value,
) -> Result<Value, Value> {
    tauri::test::get_ipc_response(
        window,
        InvokeRequest {
            cmd: command.into(),
            callback: tauri::ipc::CallbackFn(0),
            error: tauri::ipc::CallbackFn(1),
            url: if cfg!(any(windows, target_os = "android")) {
                "http://tauri.localhost"
            } else {
                "tauri://localhost"
            }
            .parse()
            .unwrap(),
            body: InvokeBody::Json(arguments),
            headers: Default::default(),
            invoke_key: tauri::test::INVOKE_KEY.into(),
        },
    )
    .map(|response| response.deserialize().unwrap())
}

fn mock_app(
    root: &std::path::Path,
    bootstrap: BootstrapPolicy,
) -> tauri::App<tauri::test::MockRuntime> {
    let config = BridgeConfig {
        home: HomePolicy::FixedRoot(root.join("desktop")),
        bootstrap,
        ..Default::default()
    };
    tauri::test::mock_builder()
        .manage(DesktopAppState::new(resolve_policy(&config, None).unwrap()))
        .invoke_handler(tauri::generate_handler![
            desktop_allowed_dirs_add,
            desktop_plugin_approval_subscribe,
            desktop_plugin_approval_unsubscribe,
            desktop_plugin_approvals_pending,
            desktop_plugin_approval_decide,
        ])
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap()
}

fn mock_window(
    app: &tauri::App<tauri::test::MockRuntime>,
    label: &str,
) -> WebviewWindow<tauri::test::MockRuntime> {
    tauri::WebviewWindowBuilder::new(app, label, Default::default())
        .build()
        .unwrap()
}

#[test]
fn folder_command_refuses_broad_and_runtime_aliases_before_persisting() {
    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path().join("node");
    let work = temporary.path().join("work");
    std::fs::create_dir_all(home.join("private")).unwrap();
    std::fs::create_dir(&work).unwrap();
    let app = mock_app(
        temporary.path(),
        BootstrapPolicy::LocalRuntimeAllowed {
            node_home: NodeHomePolicy::Fixed(home.clone()),
        },
    );
    let window = mock_window(&app, "main");
    let mut refused = vec![
        home.clone(),
        home.join("private"),
        temporary.path().to_owned(),
    ];
    if let Some(user_home) = allowed::user_home() {
        refused.push(user_home);
    }
    if let Some(root) = home.ancestors().last() {
        refused.push(root.to_owned());
    }
    #[cfg(unix)]
    {
        let alias = temporary.path().join("runtime-alias");
        std::os::unix::fs::symlink(&home, &alias).unwrap();
        refused.push(alias);
    }
    for path in refused {
        assert!(
            invoke(
                &window,
                "desktop_allowed_dirs_add",
                json!({
                    "path": path, "access": "read_write"
                })
            )
            .is_err(),
            "{}",
            path.display()
        );
        assert!(allowed::list(&home).unwrap().is_empty());
    }
    invoke(
        &window,
        "desktop_allowed_dirs_add",
        json!({"path": work, "access": "read"}),
    )
    .unwrap();
    let entries = allowed::list(&home).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].path, work.canonicalize().unwrap());
    assert_eq!(
        entries[0].access,
        gents_protocol::operations::pack::BindAccess::Read
    );
}

#[test]
fn prompt_commands_are_scoped_to_live_native_windows_and_mount_tokens() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("node");
    let app = mock_app(
        temp.path(),
        BootstrapPolicy::LocalRuntimeAllowed {
            node_home: NodeHomePolicy::Fixed(home.clone()),
        },
    );
    let main = mock_window(&app, "main");
    let second = mock_window(&app, "second");
    let state = app.state::<DesktopAppState>();
    state.register_window("main");
    state.register_window("second");
    let active = state
        .bridge
        .lock()
        .unwrap()
        .approvals_prompt_subscriptions
        .changes();
    let mark = approval::queue_dir(&home).join(".listening");

    assert_eq!(
        invoke(&main, "desktop_plugin_approvals_pending", json!({})).unwrap(),
        json!({"requests": []})
    );
    assert!(!mark.exists());
    for token in ["old", "new"] {
        invoke(
            &main,
            "desktop_plugin_approval_subscribe",
            json!({"token": token}),
        )
        .unwrap();
    }
    invoke(
        &main,
        "desktop_plugin_approval_unsubscribe",
        json!({"token": "old"}),
    )
    .unwrap();
    invoke(
        &second,
        "desktop_plugin_approval_unsubscribe",
        json!({"token": "new"}),
    )
    .unwrap();
    assert!(active.is_active());
    invoke(&main, "desktop_plugin_approvals_pending", json!({})).unwrap();
    assert!(
        !mark.exists(),
        "a read cannot advertise before native watch attachment"
    );
    main.hide().unwrap();
    state.window_event("main", &tauri::WindowEvent::Focused(false));
    assert!(active.is_active());
    state.window_event("main", &tauri::WindowEvent::Destroyed);
    assert!(!active.is_active());
    invoke(
        &main,
        "desktop_plugin_approval_subscribe",
        json!({"token": "late"}),
    )
    .unwrap();
    assert!(
        !active.is_active(),
        "late IPC cannot recreate a destroyed prompt owner"
    );
}

#[test]
fn a_failed_subscription_does_not_advertise_a_listener() {
    let temp = tempfile::tempdir().unwrap();
    let app = mock_app(temp.path(), BootstrapPolicy::PairedRemoteOnly);
    let window = mock_window(&app, "main");
    let state = app.state::<DesktopAppState>();
    state.register_window("main");
    let active = state
        .bridge
        .lock()
        .unwrap()
        .approvals_prompt_subscriptions
        .changes();
    assert!(invoke(
        &window,
        "desktop_plugin_approval_subscribe",
        json!({"token": "failed"})
    )
    .is_err());
    assert!(!active.is_active());
}

#[test]
fn an_unsubscribed_window_cannot_answer_an_approval() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("node");
    let app = mock_app(
        temp.path(),
        BootstrapPolicy::LocalRuntimeAllowed {
            node_home: NodeHomePolicy::Fixed(home),
        },
    );
    let main = mock_window(&app, "main");
    let other = mock_window(&app, "other");
    let state = app.state::<DesktopAppState>();
    state.register_window("main");
    state.register_window("other");
    invoke(
        &main,
        "desktop_plugin_approval_subscribe",
        json!({"token": "prompt"}),
    )
    .unwrap();
    let decide = json!({"id": "approval-1", "decision": "deny"});

    let refused = invoke(&other, "desktop_plugin_approval_decide", decide.clone())
        .expect_err("an unsubscribed window is refused");
    assert_eq!(refused["code"], "permissionDenied", "{refused}");

    let answered = invoke(&main, "desktop_plugin_approval_decide", decide);
    assert!(
        answered
            .as_ref()
            .err()
            .is_none_or(|error| error["code"] != "permissionDenied"),
        "the subscribed window passes the gate: {answered:?}"
    );
}
