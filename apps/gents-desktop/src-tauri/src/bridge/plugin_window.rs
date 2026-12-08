//! A UX plugin's page in a window of its own. The window loads the app
//! with a start address the UI reads, and gets only the `plugin-window`
//! capability: the client's snapshot, start and reconnect, the node list,
//! the page's own plugin reads and calls, a place it opens in the main view,
//! and the notifications its plugin raises while this window speaks for it.
//! It can neither quit the app nor shut its client down, and closing it
//! closes only that window.
use std::fmt::Write;

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, Runtime, WebviewUrl, WebviewWindowBuilder, WindowEvent};

mod placement;

use placement::{placement_of, remember, screens, Placement, Places};

pub(super) fn setup<R>(app: &tauri::App<R>)
where
    R: Runtime,
{
    app.manage(Places::default());
}

pub(super) const LABEL_PREFIX: &str = "gents-plugin-";
const MAX_ID: usize = 256;
const MAX_NODE: usize = 512;
const MAX_TITLE: usize = 120;

/// Sent to the main view when a plugin's own window opens or closes, so the
/// page there stands aside while the window shows it.
pub const PLUGIN_WINDOW_EVENT: &str = "desktop://plugin-window";

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct PluginWindowChange<'a> {
    plugin_id: &'a str,
    open: bool,
}

/// Sent to the main view with the place a plugin's page, in its own window,
/// asked to go to: that window shows the page and nothing else.
pub const PLUGIN_NAVIGATE_EVENT: &str = "desktop://plugin-navigate";
const MAX_PLACE: usize = 2048;

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
struct PluginNavigation<'a> {
    path: &'a str,
}

/// Whether `label` is a plugin's own window.
pub(super) fn is_page_window(label: &str) -> bool {
    label.starts_with(LABEL_PREFIX)
}

fn checked_place(from: &str, path: &str) -> Result<(), String> {
    if !is_page_window(from) {
        return Err("only a plugin's own window sends a place to the main view".into());
    }
    if !path.starts_with('/') || path.len() > MAX_PLACE {
        return Err("a place in the app is a path of at most 2048 bytes".into());
    }
    Ok(())
}

/// Opens a place in the main view, for a plugin's page in a window of its
/// own, and brings the main view forward. The path only names a place; the
/// main view reads it as it reads any of its own.
#[tauri::command]
pub fn desktop_plugin_window_navigate<R>(
    window: tauri::WebviewWindow<R>,
    path: String,
) -> Result<(), String>
where
    R: Runtime,
{
    checked_place(window.label(), &path)?;
    let app = window.app_handle();
    if app.get_webview_window("main").is_none() {
        return Err("the main view is closed".into());
    }
    super::show_main_window(app);
    app.emit_to(
        "main",
        PLUGIN_NAVIGATE_EVENT,
        PluginNavigation { path: &path },
    )
    .map_err(|error| error.to_string())
}

/// A plugin's question is answered in the main view. While a plugin's own
/// window has focus the person would not see it, so the main view asks to
/// come forward; it stays where it is otherwise. Whether it came forward.
#[tauri::command]
pub fn desktop_plugin_prompt_to_main<R>(window: tauri::WebviewWindow<R>) -> Result<bool, String>
where
    R: Runtime,
{
    if window.label() != "main" {
        return Err("only the main view comes forward for a plugin's question".into());
    }
    let app = window.app_handle();
    let page_focused = app
        .webview_windows()
        .iter()
        .any(|(label, page)| is_page_window(label) && page.is_focused().unwrap_or(false));
    if page_focused {
        super::show_main_window(app);
    }
    Ok(page_focused)
}

fn tell_main<R>(app: &AppHandle<R>, plugin_id: &str, open: bool)
where
    R: Runtime,
{
    let change = PluginWindowChange { plugin_id, open };
    if let Err(error) = app.emit_to("main", PLUGIN_WINDOW_EVENT, change) {
        tracing::warn!(%error, plugin = %plugin_id, open, "could not tell the main view about a plugin window");
    }
}

/// Window labels allow only `a-zA-Z0-9-/:_`, and the capability's window
/// glob must match every label, so the id is spelled in hex: one window per
/// plugin, with no two ids sharing a label.
pub(super) fn label_for(plugin_id: &str) -> String {
    let mut label = String::from(LABEL_PREFIX);
    for byte in plugin_id.bytes() {
        let _ = write!(label, "{byte:02x}");
    }
    label
}

/// What the UI reads to open on the page: `view=plugin`, the plugin and
/// the node its data calls go to.
pub(super) fn start_path(plugin_id: &str, node_did: Option<&str>) -> String {
    let mut url = tauri::Url::parse("tauri://localhost/index.html").expect("static start url");
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("view", "plugin");
        query.append_pair("plugin", plugin_id);
        if let Some(node) = node_did {
            query.append_pair("node", node);
        }
    }
    format!("index.html?{}", url.query().unwrap_or_default())
}

fn checked(plugin_id: &str, node_did: Option<&str>, title: Option<&str>) -> Result<(), String> {
    if plugin_id.is_empty() || plugin_id.len() > MAX_ID {
        return Err("a plugin window needs the plugin's id".into());
    }
    if node_did.is_some_and(|node| node.is_empty() || node.len() > MAX_NODE) {
        return Err("the node for a plugin window is not a node id".into());
    }
    if title.is_some_and(|title| title.len() > MAX_TITLE) {
        return Err("the plugin window's title is too long".into());
    }
    Ok(())
}

// Async: building a window inside a synchronous command deadlocks on Windows.
#[tauri::command]
pub async fn desktop_open_plugin_window<R>(
    app: AppHandle<R>,
    plugin_id: String,
    node_did: Option<String>,
    title: Option<String>,
) -> Result<(), String>
where
    R: Runtime,
{
    checked(&plugin_id, node_did.as_deref(), title.as_deref())?;
    let place = placement_of(&app, &plugin_id).await;
    open(
        &app,
        &plugin_id,
        node_did.as_deref(),
        title.as_deref(),
        place,
    )
    .map_err(|error| {
        tracing::warn!(%error, plugin = %plugin_id, "could not open plugin window");
        error.to_string()
    })
}

fn open<R>(
    app: &AppHandle<R>,
    plugin_id: &str,
    node_did: Option<&str>,
    title: Option<&str>,
    place: Option<Placement>,
) -> tauri::Result<()>
where
    R: Runtime,
{
    let label = label_for(plugin_id);
    if let Some(window) = app.get_webview_window(&label) {
        window.unminimize()?;
        window.show()?;
        return window.set_focus();
    }
    let mut config = app
        .config()
        .app
        .windows
        .first()
        .cloned()
        .unwrap_or_default();
    config.label = label;
    config.url = WebviewUrl::App(start_path(plugin_id, node_did).into());
    config.title = title.unwrap_or("Gents").to_owned();
    config.width = 1100.0;
    config.height = 800.0;
    config.min_width = Some(480.0);
    config.min_height = Some(400.0);
    // The page has no window bar of its own: the system draws the title
    // and the controls, on every platform.
    config.decorations = true;
    config.hidden_title = false;
    config.tabbing_identifier = None;
    config.create = false;
    config.visible = false;
    if let Some(place) = place {
        config.width = place.width;
        config.height = place.height;
        if place.on_screen(&screens(app)) {
            config.x = Some(place.x);
            config.y = Some(place.y);
        }
    }
    let window = gents_desktop_bridge::navigation::restrict_window(
        WebviewWindowBuilder::from_config(app, &config)?,
    )
    .build()?;
    let handle = app.clone();
    let id = plugin_id.to_owned();
    let placed = window.clone();
    window.on_window_event(move |event| match event {
        WindowEvent::CloseRequested { .. } => {
            if let Some(place) = Placement::of(&placed) {
                remember(&handle, id.clone(), place);
            }
        }
        WindowEvent::Destroyed => tell_main(&handle, &id, false),
        _ => {}
    });
    tell_main(app, plugin_id, true);
    show_untabbed(&window)
}

#[cfg(target_os = "macos")]
fn show_untabbed<R>(window: &tauri::WebviewWindow<R>) -> tauri::Result<()>
where
    R: Runtime,
{
    use objc2_app_kit::{NSWindow, NSWindowTabbingMode};
    let target = window.clone();
    window.run_on_main_thread(move || {
        if let Ok(pointer) = target.ns_window() {
            // SAFETY: Tauri keeps the window's NSWindow alive while the
            // window exists, and this runs on the main thread.
            let native = unsafe { &*pointer.cast::<NSWindow>() };
            native.setTabbingMode(NSWindowTabbingMode::Disallowed);
        }
        if let Err(error) = target.show().and_then(|()| target.set_focus()) {
            tracing::warn!(%error, "could not show a plugin window");
        }
    })
}

#[cfg(not(target_os = "macos"))]
fn show_untabbed<R>(window: &tauri::WebviewWindow<R>) -> tauri::Result<()>
where
    R: Runtime,
{
    window.show()?;
    window.set_focus()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_plugin_gets_its_own_label_inside_the_capability_glob() {
        let a = label_for("acme/board/page");
        let b = label_for("acme/board-page");
        assert_ne!(a, b);
        for label in [&a, &b] {
            assert!(label.starts_with(LABEL_PREFIX));
            assert!(label[LABEL_PREFIX.len()..]
                .chars()
                .all(|c| c.is_ascii_hexdigit()));
        }
        assert_eq!(label_for("a/b"), "gents-plugin-612f62");
        assert!(is_page_window(&a));
        assert!(!is_page_window("main"));
        assert!(!is_page_window("gents-view-1"));
    }

    #[test]
    fn a_window_change_reaches_the_main_view_in_its_shape() {
        assert_eq!(
            serde_json::to_value(PluginWindowChange {
                plugin_id: "acme/board",
                open: true,
            })
            .unwrap(),
            serde_json::json!({ "pluginId": "acme/board", "open": true })
        );
    }

    #[test]
    fn start_path_carries_the_plugin_and_node_encoded() {
        assert_eq!(
            start_path("acme/board & co", Some("did:key:z6Mk")),
            "index.html?view=plugin&plugin=acme%2Fboard+%26+co&node=did%3Akey%3Az6Mk"
        );
        assert_eq!(start_path("x", None), "index.html?view=plugin&plugin=x");
    }

    #[test]
    fn only_a_plugin_window_sends_a_bounded_place_to_the_main_view() {
        let page = label_for("acme/board");
        assert!(checked_place(&page, "/sessions/s1").is_ok());
        assert!(checked_place("main", "/sessions/s1").is_err());
        assert!(checked_place("gents-view-2", "/sessions/s1").is_err());
        assert!(checked_place(&page, "sessions").is_err());
        assert!(checked_place(&page, "").is_err());
        assert!(checked_place(&page, &format!("/{}", "x".repeat(MAX_PLACE))).is_err());
        assert_eq!(
            serde_json::to_value(PluginNavigation { path: "/packs" }).unwrap(),
            serde_json::json!({ "path": "/packs" })
        );
    }

    #[test]
    fn requests_are_bounded() {
        assert!(checked("", None, None).is_err());
        assert!(checked(&"x".repeat(MAX_ID + 1), None, None).is_err());
        assert!(checked("x", Some(""), None).is_err());
        assert!(checked("x", None, Some(&"t".repeat(MAX_TITLE + 1))).is_err());
        assert!(checked("x", Some("did:key:z"), Some("Board")).is_ok());
    }

    #[test]
    fn plugin_windows_get_only_the_page_surface() {
        let capability: serde_json::Value =
            serde_json::from_str(include_str!("../../capabilities/plugin-window.json")).unwrap();
        assert_eq!(capability["windows"], serde_json::json!(["gents-plugin-*"]));
        let granted: Vec<&str> = capability["permissions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p.as_str().unwrap())
            .collect();
        for needed in [
            "gents-desktop-bridge:core",
            "gents-desktop-bridge:allow-desktop-client-start",
            "gents-desktop-bridge:allow-desktop-set-selected-node",
            "gents-desktop-bridge:allow-desktop-node-reconnect",
            "gents-desktop-bridge:ux-plugins-read",
            "gents-desktop-bridge:ux-plugins-call",
            "notification:default",
        ] {
            assert!(granted.contains(&needed), "{needed}");
        }
        let notifications: serde_json::Value =
            serde_json::from_str(include_str!("../../capabilities/notifications.json")).unwrap();
        assert!(notifications["windows"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("gents-plugin-*")));
        for withheld in [
            /* the bridge's default and its client lifecycle carry quitting
            the app and shutting the client down, which stay with the app's
            own views */
            "gents-desktop-bridge:default",
            "gents-desktop-bridge:client-lifecycle",
            "gents-desktop-bridge:allow-desktop-app-quit",
            "gents-desktop-bridge:allow-desktop-client-shutdown",
            "gents-desktop-bridge:full",
            "gents-desktop-bridge:runtime-admin",
            "gents-desktop-bridge:config-write",
            "gents-desktop-bridge:chat-write",
            "gents-desktop-bridge:packs-admin",
            "gents-desktop-bridge:allowed-dirs-admin",
            "gents-desktop-bridge:fleet-admin",
        ] {
            assert!(!granted.contains(&withheld), "{withheld}");
        }
        for other in ["default", "desktop-runtime-admin", "native-windows"] {
            let path = format!("{}/capabilities/{other}.json", env!("CARGO_MANIFEST_DIR"));
            let wider: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
            assert!(!wider["windows"]
                .as_array()
                .unwrap()
                .iter()
                .any(|window| window.as_str().unwrap().starts_with("gents-plugin")));
        }
        let config: serde_json::Value =
            serde_json::from_str(include_str!("../../tauri.conf.json")).unwrap();
        assert!(config["app"]["security"]["capabilities"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("plugin-window")));
    }

    #[test]
    fn a_place_goes_to_the_main_view_and_a_question_brings_it_forward() {
        let permission = include_str!("../../permissions/plugin-window.toml");
        for command in [
            "desktop_plugin_window_navigate",
            "desktop_plugin_prompt_to_main",
        ] {
            assert!(permission.contains(&format!("\"{command}\"")), "{command}");
        }
        let grants = |file: &str| -> Vec<String> {
            let path = format!("{}/capabilities/{file}.json", env!("CARGO_MANIFEST_DIR"));
            let capability: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
            capability["permissions"]
                .as_array()
                .unwrap()
                .iter()
                /* a permission with a scope is an object naming it */
                .filter_map(|p| p.as_str().or_else(|| p["identifier"].as_str()))
                .map(str::to_owned)
                .collect()
        };
        let page = grants("plugin-window");
        let main = grants("default");
        assert!(page.contains(&"plugin-window-navigate".to_owned()));
        assert!(!page.contains(&"plugin-prompt-to-main".to_owned()));
        assert!(main.contains(&"plugin-prompt-to-main".to_owned()));
        assert!(!main.contains(&"plugin-window-navigate".to_owned()));
    }

    /* the app has permissions of its own, so a command none of them allows
    is refused at runtime ("not allowed. Command not found") */
    #[test]
    fn the_main_view_may_open_a_plugin_window() {
        let permission = include_str!("../../permissions/plugin-window.toml");
        assert!(permission.contains("identifier = \"open-plugin-window\""));
        assert!(permission.contains("\"desktop_open_plugin_window\""));
        let main: serde_json::Value =
            serde_json::from_str(include_str!("../../capabilities/default.json")).unwrap();
        assert!(main["windows"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("main")));
        assert!(main["permissions"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("open-plugin-window")));
    }

    #[test]
    fn views_may_read_and_set_telemetry_while_only_main_reports_app_opened() {
        let capability = |file: &str| -> (Vec<String>, Vec<String>) {
            let path = format!("{}/capabilities/{file}.json", env!("CARGO_MANIFEST_DIR"));
            let json: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
            let windows = json["windows"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|window| window.as_str())
                .map(str::to_owned)
                .collect();
            let permissions = json["permissions"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|permission| {
                    permission
                        .as_str()
                        .or_else(|| permission.get("identifier").and_then(|id| id.as_str()))
                })
                .map(str::to_owned)
                .collect();
            (windows, permissions)
        };

        let (default_windows, default_permissions) = capability("default");
        assert_eq!(default_windows, vec!["main", "gents-view-*"]);
        assert!(default_permissions.contains(&"product-telemetry".to_owned()));
        assert!(!default_permissions.contains(&"product-telemetry-app-opened".to_owned()));

        let (telemetry_windows, telemetry_permissions) = capability("product-telemetry");
        assert_eq!(telemetry_windows, vec!["main"]);
        assert_eq!(telemetry_permissions, vec!["product-telemetry-app-opened"]);

        let (_, plugin_permissions) = capability("plugin-window");
        assert!(!plugin_permissions.contains(&"product-telemetry".to_owned()));
        assert!(!plugin_permissions.contains(&"product-telemetry-app-opened".to_owned()));

        let permission = include_str!("../../permissions/product-telemetry.toml");
        let preference = permission
            .split("identifier = \"product-telemetry\"")
            .nth(1)
            .unwrap()
            .split("[[permission]]")
            .next()
            .unwrap();
        assert!(preference.contains("\"product_telemetry_status\""));
        assert!(preference.contains("\"product_telemetry_set_enabled\""));
        assert!(!preference.contains("\"product_telemetry_app_opened\""));
    }
}
