use super::*;
use crate::config::{BootstrapPolicy, BridgeConfig, HomePolicy};
use crate::state::resolve_policy;
use serde_json::{json, Value};
use tauri::{ipc::InvokeBody, webview::InvokeRequest, WebviewWindow};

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

fn mock_app(root: &std::path::Path) -> tauri::App<tauri::test::MockRuntime> {
    let config = BridgeConfig {
        home: HomePolicy::FixedRoot(root.join("desktop")),
        bootstrap: BootstrapPolicy::PairedRemoteOnly,
        ..Default::default()
    };
    tauri::test::mock_builder()
        .manage(DesktopAppState::new(resolve_policy(&config, None).unwrap()))
        .invoke_handler(tauri::generate_handler![
            desktop_workspace_permissions,
            desktop_workspace_permissions_save,
            desktop_workspace_permissions_forget_commands,
        ])
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap()
}

fn scope(folder: &std::path::Path) -> Value {
    json!({
        "nodeDid": "did:key:node",
        "agentDid": "engineer",
        "workspacePath": folder.to_str().unwrap(),
    })
}

fn message(refusal: Value) -> String {
    refusal["message"]
        .as_str()
        .unwrap_or_else(|| panic!("refusal without a message: {refusal}"))
        .to_owned()
}

fn chat_scope(folder: &std::path::Path, session: &str) -> Value {
    let mut scope = scope(folder);
    scope["sessionId"] = json!(session);
    scope
}

fn stamped(folder: &std::path::Path, scope: Value) -> Value {
    json!({
        "scope": scope,
        "expectedRevision": "0",
        "expectedWorkspacePath": folder.to_str().unwrap(),
    })
}

fn save(folder: &std::path::Path, scope: Value) -> Value {
    let mut save = stamped(folder, scope);
    save["expectedInherited"] = json!(false);
    save["mode"] = json!("fullAccess");
    save
}

const SAVE: &str = "desktop_workspace_permissions_save";
const FORGET: &str = "desktop_workspace_permissions_forget_commands";

/// A read takes a folder with or without a chat; a write takes a chat and
/// what was read for it. Each refuses before a client runs.
#[test]
fn every_command_takes_its_request_and_needs_a_running_client() {
    let temporary = tempfile::tempdir().unwrap();
    let folder = temporary.path();
    let app = mock_app(folder);
    let window = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
        .build()
        .unwrap();
    let chat = chat_scope(folder, "chat");
    for (command, request) in [
        ("desktop_workspace_permissions", scope(folder)),
        ("desktop_workspace_permissions", chat.clone()),
        (SAVE, save(folder, chat.clone())),
        (FORGET, stamped(folder, chat)),
    ] {
        let refusal = invoke(&window, command, json!({ "request": request })).unwrap_err();
        assert_eq!(
            message(refusal),
            "desktop client is not running",
            "{command}"
        );
    }
}

/// The folder default is not these commands' to change: a write that names
/// no chat is refused by the command itself, whatever the view sends.
#[test]
fn a_write_without_a_chat_is_refused() {
    let temporary = tempfile::tempdir().unwrap();
    let folder = temporary.path();
    let app = mock_app(folder);
    let window = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
        .build()
        .unwrap();
    for (command, request) in [
        (SAVE, save(folder, scope(folder))),
        (FORGET, stamped(folder, scope(folder))),
    ] {
        let refusal = invoke(&window, command, json!({ "request": request })).unwrap_err();
        assert!(
            refusal.to_string().contains("sessionId"),
            "{command}: unexpected refusal {refusal}"
        );
    }
    for (command, request) in [
        (SAVE, save(folder, chat_scope(folder, " "))),
        (FORGET, stamped(folder, chat_scope(folder, ""))),
    ] {
        let refusal = invoke(&window, command, json!({ "request": request })).unwrap_err();
        assert_eq!(
            message(refusal),
            "Start the chat before choosing its permissions.",
            "{command}"
        );
    }
}

/// A save says whether it read the chat's own entry or the default it
/// follows; one that leaves it out is refused.
#[test]
fn a_save_that_does_not_say_which_entry_it_read_is_refused() {
    let temporary = tempfile::tempdir().unwrap();
    let folder = temporary.path();
    let app = mock_app(folder);
    let window = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
        .build()
        .unwrap();
    let mut request = save(folder, chat_scope(folder, "chat"));
    request.as_object_mut().unwrap().remove("expectedInherited");
    let refusal = invoke(&window, SAVE, json!({ "request": request })).unwrap_err();
    assert!(
        refusal.to_string().contains("expectedInherited"),
        "unexpected refusal {refusal}"
    );
}

#[test]
fn a_request_with_a_field_the_contract_does_not_name_is_refused() {
    let temporary = tempfile::tempdir().unwrap();
    let app = mock_app(temporary.path());
    let window = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
        .build()
        .unwrap();
    let mut request = scope(temporary.path());
    request["requesterDid"] = json!("did:key:someone-else");
    let refusal = invoke(
        &window,
        "desktop_workspace_permissions",
        json!({ "request": request }),
    )
    .unwrap_err();
    assert!(
        refusal.to_string().contains("requesterDid"),
        "unexpected refusal {refusal}"
    );
}
