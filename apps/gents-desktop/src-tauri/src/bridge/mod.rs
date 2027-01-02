#[cfg(target_os = "macos")]
mod attention;
#[cfg(target_os = "macos")]
mod browser;
#[cfg(desktop)]
mod focus;
#[cfg(target_os = "macos")]
mod keep_awake;
#[cfg(desktop)]
mod links;
#[cfg(target_os = "macos")]
mod menu_bar;
#[cfg(target_os = "macos")]
mod notifications;
#[cfg(desktop)]
mod plugin_window;
mod product_telemetry;
#[cfg(desktop)]
mod reveal;
#[cfg(desktop)]
mod run_on_startup;
#[cfg(target_os = "macos")]
mod swipe;
#[cfg(target_os = "macos")]
mod system_clock;
#[cfg(target_os = "macos")]
mod terminal;
#[cfg(desktop)]
mod tray;
#[cfg(desktop)]
mod window_close;
#[cfg(target_os = "macos")]
mod windows;

#[cfg(all(feature = "native-e2e", debug_assertions))]
use gents_desktop_bridge::tauri_commands::e2e::NativeE2eLaunch;
#[cfg(any(
    all(feature = "native-e2e", debug_assertions, desktop),
    all(desktop, any(target_os = "macos", target_os = "linux"))
))]
use gents_desktop_bridge::NodeHomePolicy;
use gents_desktop_bridge::{
    init, init_tracing as install_tracing, install_runtime, prefer_host_tools, AppMeta,
    BootstrapPolicy, BridgeConfig, HomePolicy, ManagedServerPolicy, SnapshotGrants, TracingConfig,
};
#[cfg(desktop)]
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::Manager;

/// The app's Tauri context. It expands once per crate, since it embeds the
/// macOS Info.plist under a fixed symbol.
pub(crate) fn context() -> tauri::Context<tauri::Wry> {
    tauri::generate_context!()
}

#[cfg(all(desktop, feature = "custom-protocol"))]
pub(crate) fn preview_builder() -> tauri::Builder<tauri::Wry> {
    tauri::Builder::default().invoke_handler(tauri::generate_handler![crate::preview::preview])
}

pub fn run() {
    install_tracing(TracingConfig {
        filter: None,
        console: std::env::args_os()
            .skip(1)
            .any(|argument| argument == "--console-log"),
    });
    // Before anything spawns a helper: a packaged launch puts its own copies
    // of the host's tools first on PATH, and an older bundled `xdg-open` can
    // open no browser at all while still reporting success.
    prefer_host_tools();
    install_runtime();
    #[cfg(target_os = "ios")]
    crate::backup_exclusion::exclude_app_data();

    #[cfg(all(feature = "native-e2e", debug_assertions))]
    let native_e2e = native_e2e_launch();
    #[cfg(all(feature = "native-e2e", debug_assertions, target_os = "macos"))]
    let webview_store_id = native_e2e.as_ref().map(|launch| {
        launch
            .webview_store_id
            .clone()
            .expect("a macOS --native-e2e launch names its isolated webviewStoreId")
    });
    #[cfg(all(
        not(all(feature = "native-e2e", debug_assertions)),
        target_os = "macos"
    ))]
    let webview_store_id: Option<String> = None;

    let context = context();
    #[cfg(all(feature = "native-e2e", debug_assertions, desktop))]
    let context = native_local_e2e_context(context, native_e2e.as_ref());
    let mut context = context;
    let initial_windows: Vec<_> = context
        .config()
        .app
        .windows
        .iter()
        .filter(|window| window.create)
        .cloned()
        .collect();
    // Automatic creation bypasses the native new-window handler. Keep every
    // platform's configured initial windows, but build them through that owner.
    for window in &mut context.config_mut().app.windows {
        window.create = false;
    }

    let builder = tauri::Builder::default();
    #[cfg(any(target_os = "android", target_os = "ios"))]
    let builder = builder.plugin(tauri_plugin_opener::init());
    #[cfg(desktop)]
    let builder = builder
        .plugin(single_instance())
        .plugin(tauri_plugin_deep_link::init());
    #[cfg(desktop)]
    let builder = match run_on_startup::plugin(&context) {
        Some(plugin) => builder.plugin(plugin),
        None => builder,
    };
    #[cfg(desktop)]
    let launched_at_login = run_on_startup::launched_at_login(std::env::args_os().skip(1));
    #[cfg(target_os = "macos")]
    let builder = builder.plugin(browser_store_lock(webview_store_id));
    let bridge_config = platform_bridge_config();
    #[cfg(all(feature = "native-e2e", debug_assertions, desktop))]
    let bridge_config = native_local_e2e_config(bridge_config, native_e2e.as_ref());
    let builder = builder
        .setup(move |app| {
            #[cfg(all(feature = "native-e2e", debug_assertions))]
            if let Some(launch) = native_e2e {
                app.manage(launch);
            }
            let telemetry_path = app
                .path()
                .app_config_dir()?
                .join("product-telemetry-consent");
            app.manage(product_telemetry::ProductTelemetry::new(telemetry_path));
            #[cfg(target_os = "macos")]
            app.manage(menu_bar::MenuBarSetting::new(
                app.path().app_config_dir()?.join("show-in-menu-bar"),
            ));
            #[cfg(target_os = "macos")]
            app.manage(keep_awake::KeepAwake::default());
            #[cfg(target_os = "macos")]
            app.manage(terminal::Terminals::new(
                app.path().app_config_dir()?.join("terminal-allowed"),
            ));
            #[cfg(target_os = "macos")]
            notifications::setup(app);
            #[cfg(desktop)]
            let main_opens = {
                create_tray(app, tray::setup);
                window_close::opens_window_at_login(launched_at_login, tray::icon_reachable(app))
            };
            #[cfg(not(desktop))]
            let main_opens = true;
            for config in &initial_windows {
                let builder = gents_desktop_bridge::navigation::restrict_window(
                    tauri::WebviewWindowBuilder::from_config(app.handle(), config)?,
                );
                if main_opens || config.label != "main" {
                    builder.build()?;
                } else {
                    builder.visible(false).build()?;
                }
            }
            // The app is made frontmost on launch whatever it shows; with no
            // window to show, it steps back to where the person was.
            #[cfg(target_os = "macos")]
            if !main_opens {
                if let Err(error) = app.hide() {
                    tracing::warn!(%error, "app left in front at a login launch");
                }
            }
            #[cfg(desktop)]
            {
                run_on_startup::refresh(app.handle());
                #[cfg(target_os = "macos")]
                focus::setup(app);
                links::setup(app)?;
                plugin_window::setup(app);
                #[cfg(target_os = "macos")]
                windows::setup(app)?;
                #[cfg(target_os = "macos")]
                swipe::setup(app.handle().clone());
            }
            Ok(())
        })
        .plugin(tauri_plugin_fs::init())
        .plugin(init(bridge_config))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init());
    #[cfg(mobile)]
    let builder = builder.plugin(tauri_plugin_barcode_scanner::init());
    #[cfg(target_os = "macos")]
    let builder = builder.invoke_handler(tauri::generate_handler![
        windows::desktop_window_setup_complete,
        swipe::swipe_scroll_edges,
        links::desktop_take_links,
        plugin_window::desktop_open_plugin_window,
        plugin_window::desktop_plugin_window_navigate,
        plugin_window::desktop_plugin_prompt_to_main,
        notifications::desktop_notification_permission,
        notifications::desktop_request_notifications,
        notifications::desktop_open_notification_settings,
        notifications::desktop_post_notification,
        notifications::desktop_withdraw_notifications,
        reveal::desktop_reveal_in_folder,
        tray::desktop_set_menu_bar_status,
        menu_bar::desktop_menu_bar_shown,
        menu_bar::desktop_set_menu_bar_shown,
        keep_awake::desktop_keep_awake,
        system_clock::desktop_24_hour_clock,
        focus::desktop_app_in_front,
        browser::browser_open,
        browser::browser_select,
        browser::browser_place,
        browser::browser_hide,
        browser::browser_go,
        browser::browser_close_tab,
        browser::browser_close,
        terminal::terminal_allow,
        terminal::terminal_disallow,
        terminal::terminal_open,
        terminal::terminal_now,
        terminal::terminal_input,
        terminal::terminal_drawn,
        terminal::terminal_resize,
        terminal::terminal_close,
        terminal::terminal_reset,
        product_telemetry::product_telemetry_app_opened,
        product_telemetry::product_telemetry_status,
        product_telemetry::product_telemetry_set_enabled,
        run_on_startup::desktop_run_on_startup,
        run_on_startup::desktop_set_run_on_startup,
        desktop_show_main,
        desktop_open_url
    ]);
    #[cfg(all(desktop, not(target_os = "macos")))]
    let builder = builder.invoke_handler(tauri::generate_handler![
        links::desktop_take_links,
        plugin_window::desktop_open_plugin_window,
        plugin_window::desktop_plugin_window_navigate,
        plugin_window::desktop_plugin_prompt_to_main,
        focus::desktop_app_in_front,
        reveal::desktop_reveal_in_folder,
        run_on_startup::desktop_run_on_startup,
        run_on_startup::desktop_set_run_on_startup,
        desktop_show_main,
        desktop_open_url,
        product_telemetry::product_telemetry_app_opened,
        product_telemetry::product_telemetry_status,
        product_telemetry::product_telemetry_set_enabled
    ]);
    #[cfg(not(desktop))]
    let builder = builder.invoke_handler(tauri::generate_handler![
        desktop_show_main,
        desktop_open_url,
        product_telemetry::product_telemetry_app_opened,
        product_telemetry::product_telemetry_status,
        product_telemetry::product_telemetry_set_enabled
    ]);
    #[cfg(target_os = "macos")]
    let builder = builder.on_web_content_process_terminate(|view| {
        if view.label() == "main" {
            keep_awake::let_go(view.app_handle());
        }
    });
    #[cfg(desktop)]
    let builder = builder.on_window_event(|window, event| {
        #[cfg(target_os = "macos")]
        if matches!(event, tauri::WindowEvent::Destroyed) && window.label() == "main" {
            keep_awake::let_go(window.app_handle());
        }
        #[cfg(target_os = "macos")]
        if matches!(event, tauri::WindowEvent::Focused(true)) {
            focus::focused(window.app_handle(), window.label());
        }
        if matches!(event, tauri::WindowEvent::Focused(true))
            && window.label() == "main"
            && matches!(window.is_visible(), Ok(true))
        {
            if let Some(state) = window.app_handle().try_state::<TrayRuntimeState>() {
                state.main_hidden_by_close.store(false, Ordering::SeqCst);
            }
        }
        if let tauri::WindowEvent::CloseRequested { api, .. } = event {
            let active = window
                .app_handle()
                .try_state::<TrayRuntimeState>()
                .is_some_and(|state| state.active);
            let app = window.app_handle();
            let main = app.get_webview_window("main");
            let other_views = app
                .webview_windows()
                .keys()
                .any(|label| label != "main" && label != window.label());
            let main_hidden = main
                .as_ref()
                .is_some_and(|view| main_closed_out_of_sight(app, view));
            let action = window_close::close_action(
                cfg!(target_os = "macos"),
                window.label() == "main",
                plugin_window::is_page_window(window.label()),
                active,
                other_views,
                main_hidden,
            );
            tracing::debug!(
                label = window.label(),
                active,
                other_views,
                main_hidden,
                ?action,
                "desktop window close requested"
            );
            match action {
                window_close::CloseAction::Hide => {
                    api.prevent_close();
                    #[cfg(target_os = "macos")]
                    if let Some(view) = window.app_handle().get_webview_window(window.label()) {
                        let _ = windows::detach(&view);
                    }
                    if window.hide().is_ok() && window.label() == "main" {
                        if let Some(state) = app.try_state::<TrayRuntimeState>() {
                            state.main_hidden_by_close.store(true, Ordering::SeqCst);
                        }
                    }
                }
                window_close::CloseAction::CloseWithHiddenMain => {
                    if let Some(main) = main {
                        if let Err(error) = main.destroy() {
                            tracing::warn!(%error, "could not close hidden main view");
                        }
                    }
                }
                window_close::CloseAction::Close => {}
            }
        }
    });
    builder
        .build(context)
        .expect("error while building tauri application")
        .run(|app, event| {
            #[cfg(target_os = "macos")]
            if matches!(event, tauri::RunEvent::Exit) {
                terminal::end_all(app);
            }
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Reopen {
                has_visible_windows,
                ..
            } = event
            {
                let main_closed = main_closed(app);
                if window_close::reopen_brings_a_view(has_visible_windows, main_closed) {
                    bring_last_view(app, main_closed);
                }
            }
            #[cfg(not(target_os = "macos"))]
            let _ = (app, event);
        });
}

/// Decodes a native-e2e build's `--native-e2e <json>` launch argument; a
/// malformed one stops the launch rather than opening user data.
#[cfg(all(feature = "native-e2e", debug_assertions))]
fn native_e2e_launch() -> Option<NativeE2eLaunch> {
    launch_argument("--native-e2e").map(|raw| {
        let raw = raw
            .into_string()
            .expect("--native-e2e is a UTF-8 JSON value");
        NativeE2eLaunch::parse(&raw).expect("valid --native-e2e launch configuration")
    })
}

#[cfg(all(feature = "native-e2e", debug_assertions, desktop))]
fn native_local_e2e_context(
    mut context: tauri::Context<tauri::Wry>,
    launch: Option<&NativeE2eLaunch>,
) -> tauri::Context<tauri::Wry> {
    if let Some(launch) = launch.filter(|launch| launch.local.is_some()) {
        let identifier =
            crate::browser_data::isolated_store_identifier(launch.webview_store_id.as_deref())
                .expect("valid isolated WebView store identifier")
                .expect("native E2E requires an isolated WebView store");
        for window in &mut context.config_mut().app.windows {
            window.data_store_identifier = Some(identifier);
        }
    }
    context
}

/// Held for the process lifetime from before any webview opens the shared
/// WebKit store, so no reset clears it under this desktop.
#[cfg(target_os = "macos")]
fn browser_store_lock<R>(webview_store_id: Option<String>) -> tauri::plugin::TauriPlugin<R>
where
    R: tauri::Runtime,
{
    tauri::plugin::Builder::new("gents-browser-store")
        .setup(move |app, _api| {
            app.manage(crate::browser_data::lock_store(
                webview_store_id.as_deref(),
            )?);
            Ok(())
        })
        .build()
}

#[cfg(desktop)]
fn single_instance<R>() -> tauri::plugin::TauriPlugin<R>
where
    R: tauri::Runtime,
{
    tauri_plugin_single_instance::init(|app, args, _cwd| {
        // The login entry starting an app already open asks for no window.
        if !run_on_startup::launched_at_login(args) {
            show_last_view(app);
        }
    })
}

/// The value after `flag` on the launch command line.
fn launch_argument(flag: &str) -> Option<std::ffi::OsString> {
    std::env::args_os()
        .skip(1)
        .skip_while(|arg| arg != flag)
        .nth(1)
}

/// `--desktop-home <PATH>` keeps the desktop client state in PATH instead of
/// the platform's application data folder.
fn launch_home_policy() -> HomePolicy {
    launch_argument("--desktop-home").map_or(HomePolicy::Default, |root| {
        HomePolicy::FixedRoot(root.into())
    })
}

fn platform_bridge_config() -> BridgeConfig {
    BridgeConfig {
        home: launch_home_policy(),
        bootstrap: platform_bootstrap_policy(),
        app_meta: AppMeta {
            app_name: "Gents".into(),
            app_version: env!("CARGO_PKG_VERSION").into(),
        },
        snapshot_grants: SnapshotGrants::all(),
        managed_server: platform_managed_server_policy(),
        client_host: cfg!(all(desktop, any(unix, windows))),
        store_key_custody: gents_store::local::store_key::StoreKeyCustodyChoice::default(),
        service_executable: launch_argument("--gents-bin").map(Into::into),
        registry: launch_argument("--registry").and_then(|value| value.into_string().ok()),
    }
}

#[cfg(all(feature = "native-e2e", debug_assertions, desktop))]
fn native_local_e2e_config(config: BridgeConfig, launch: Option<&NativeE2eLaunch>) -> BridgeConfig {
    let Some(local) = launch.and_then(|launch| launch.local.as_ref()) else {
        return config;
    };
    BridgeConfig {
        bootstrap: BootstrapPolicy::LocalRuntimeAllowed {
            node_home: NodeHomePolicy::Fixed(local.node_home.clone()),
        },
        store_key_custody: if local.file_store_keys {
            gents_store::local::store_key::StoreKeyCustodyChoice::File
        } else {
            config.store_key_custody
        },
        ..config
    }
}

#[cfg(all(desktop, any(target_os = "macos", target_os = "linux")))]
fn platform_bootstrap_policy() -> BootstrapPolicy {
    BootstrapPolicy::LocalRuntimeAllowed {
        node_home: NodeHomePolicy::Default,
    }
}

#[cfg(any(
    mobile,
    all(desktop, not(any(target_os = "macos", target_os = "linux")))
))]
fn platform_bootstrap_policy() -> BootstrapPolicy {
    BootstrapPolicy::PairedRemoteOnly
}

#[cfg(all(desktop, any(target_os = "macos", target_os = "linux")))]
fn platform_managed_server_policy() -> ManagedServerPolicy {
    ManagedServerPolicy::Allowed
}

#[cfg(any(
    mobile,
    all(desktop, not(any(target_os = "macos", target_os = "linux")))
))]
fn platform_managed_server_policy() -> ManagedServerPolicy {
    ManagedServerPolicy::Disabled
}

#[cfg(all(test, desktop))]
mod tests {
    use super::*;

    #[test]
    fn a_place_for_the_main_view_is_sent_as_its_path() {
        assert_eq!(
            serde_json::to_value(MainNavigation { path: "/packs" }).unwrap(),
            serde_json::json!({ "path": "/packs" })
        );
    }

    #[test]
    fn the_main_view_is_hidden_only_while_the_tray_icon_was_created() {
        let app_after = |setup: fn() -> Result<(), Box<dyn std::error::Error>>| {
            let mut app = tauri::test::mock_builder()
                .build(tauri::test::mock_context(tauri::test::noop_assets()))
                .unwrap();
            #[cfg(target_os = "macos")]
            app.manage(menu_bar::MenuBarSetting::new(
                std::path::Path::new("/dev/null").join("show-in-menu-bar"),
            ));
            create_tray(&mut app, |_| setup());
            app
        };
        let close_main = |app: &tauri::App<tauri::test::MockRuntime>, mac| {
            let active = app.state::<TrayRuntimeState>().active;
            window_close::close_action(mac, true, false, active, false, false)
        };

        let created = app_after(|| Ok(()));
        let failed = app_after(|| Err("the icon could not be written".into()));
        for mac in [true, false] {
            assert_eq!(close_main(&created, mac), window_close::CloseAction::Hide);
            assert_eq!(close_main(&failed, mac), window_close::CloseAction::Close);
        }
        assert_eq!(
            tray::icon_reachable(&created),
            cfg!(any(target_os = "macos", windows))
        );
        assert!(!tray::icon_reachable(&failed));
    }

    #[test]
    fn native_tabs_reserve_chrome_outside_the_webview() {
        let config: serde_json::Value =
            serde_json::from_str(include_str!("../../tauri.conf.json")).unwrap();
        let main = &config["app"]["windows"][0];
        // In Tauri, Transparent disables FullSizeContentView, unlike Overlay
        // (and even Visible). AppKit then owns the content viewport on resize,
        // tab attach/detach, and fullscreen transitions.
        assert_eq!(main["titleBarStyle"], "Transparent");
        assert!(main.get("trafficLightPosition").is_none());
    }

    #[test]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn supported_desktop_build_explicitly_owns_local_runtime_authority() {
        let config = platform_bridge_config();
        assert!(matches!(
            config.bootstrap,
            BootstrapPolicy::LocalRuntimeAllowed { .. }
        ));
        assert_eq!(config.managed_server, ManagedServerPolicy::Allowed);
    }

    #[test]
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    fn unsupported_desktop_build_is_remote_only() {
        let config = platform_bridge_config();
        assert!(matches!(
            config.bootstrap,
            BootstrapPolicy::PairedRemoteOnly
        ));
        assert_eq!(config.managed_server, ManagedServerPolicy::Disabled);
    }
}

#[cfg(desktop)]
struct TrayRuntimeState {
    // Whether the icon was created: a window hidden without it has no way back.
    active: bool,
    // Native non-selected tabs can also report invisible; only a deliberate
    // close makes the original view eligible for last-sibling cleanup.
    main_hidden_by_close: AtomicBool,
}

/// Keeps whether `setup` created the icon. The app runs without one; whether
/// a window may start or be closed out of sight is decided from what is kept.
#[cfg(desktop)]
fn create_tray<R>(
    app: &mut tauri::App<R>,
    setup: impl FnOnce(&mut tauri::App<R>) -> Result<(), Box<dyn std::error::Error>>,
) where
    R: tauri::Runtime,
{
    let created = setup(app);
    if let Err(error) = &created {
        tracing::warn!(
            %error,
            runtime_dir = ?app.path().runtime_dir().ok(),
            "tray icon unavailable; the main window will not be hidden"
        );
    }
    app.manage(TrayRuntimeState {
        active: created.is_ok(),
        main_hidden_by_close: AtomicBool::new(false),
    });
}

#[cfg(desktop)]
fn main_closed_out_of_sight<R>(app: &tauri::AppHandle<R>, main: &tauri::WebviewWindow<R>) -> bool
where
    R: tauri::Runtime,
{
    matches!(main.is_visible(), Ok(false))
        && app
            .try_state::<TrayRuntimeState>()
            .is_some_and(|state| state.main_hidden_by_close.load(Ordering::SeqCst))
}

#[cfg(desktop)]
fn show_main_window<R>(app: &tauri::AppHandle<R>)
where
    R: tauri::Runtime,
{
    if let Some(window) = app.get_webview_window("main") {
        // A login launch hides the whole app, which a window alone does not
        // bring back.
        #[cfg(target_os = "macos")]
        let _ = app.show();
        let _ = window.unminimize();
        if window.show().is_ok() {
            if let Some(state) = app.try_state::<TrayRuntimeState>() {
                state.main_hidden_by_close.store(false, Ordering::SeqCst);
            }
        }
        let _ = window.set_focus();
    }
}

/// Brings the view labelled `label` forward: the main view as every way back
/// to it does, any other view unminimised.
#[cfg(target_os = "macos")]
fn show_view<R>(app: &tauri::AppHandle<R>, label: &str)
where
    R: tauri::Runtime,
{
    if label == "main" {
        show_main_window(app);
    } else if let Some(window) = app.get_webview_window(label) {
        let _ = app.show();
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    } else {
        tracing::debug!(label, "no window left to bring forward");
    }
}

/// Whether the person closed the main view out of sight.
#[cfg(target_os = "macos")]
fn main_closed<R>(app: &tauri::AppHandle<R>) -> bool
where
    R: tauri::Runtime,
{
    app.get_webview_window("main")
        .is_some_and(|main| main_closed_out_of_sight(app, &main))
}

/// Brings forward the view `focus::launch_view` names, given whether the
/// person closed the main view.
#[cfg(target_os = "macos")]
fn bring_last_view<R>(app: &tauri::AppHandle<R>, main_closed: bool)
where
    R: tauri::Runtime,
{
    let windows = app.webview_windows();
    let open: Vec<&str> = windows.keys().map(String::as_str).collect();
    let last = focus::last_view(app);
    show_view(app, focus::launch_view(last.as_deref(), &open, main_closed));
}

/// Brings the app forward where the person left it, for the ways that ask
/// for the app itself: a repeat launch, the Dock icon and Open Gents. Only
/// macOS remembers the view used last; elsewhere the main view comes.
#[cfg(desktop)]
fn show_last_view<R>(app: &tauri::AppHandle<R>)
where
    R: tauri::Runtime,
{
    #[cfg(target_os = "macos")]
    bring_last_view(app, main_closed(app));
    #[cfg(not(target_os = "macos"))]
    show_main_window(app);
}

/// Opens an external URL via the native mobile opener on iOS/Android and via
/// the desktop bridge browser launcher on desktop targets.
#[tauri::command]
async fn desktop_open_url<R>(app: tauri::AppHandle<R>, url: String) -> Result<(), String>
where
    R: tauri::Runtime,
{
    let url = url.trim();
    if !gents_desktop_bridge::host_browser::is_openable(url) {
        return Err("Only web and mail links can be opened.".to_owned());
    }
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        use tauri_plugin_opener::OpenerExt;
        return app
            .opener()
            .open_url(url, None::<&str>)
            .map_err(|error| error.to_string());
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let _ = app;
        gents_desktop_bridge::host_browser::open_url(url)
            .await
            .map_err(|error| error.to_string())
    }
}

/// Brings the main view forward for the view itself, as the shell's own ways
/// back to it do: the window alone cannot unhide an app the system hid whole
/// (a quiet login launch, Hide Gents). A phone app's one view has nowhere
/// to come forward from.
#[tauri::command]
fn desktop_show_main<R>(app: tauri::AppHandle<R>)
where
    R: tauri::Runtime,
{
    #[cfg(desktop)]
    show_main_window(&app);
    #[cfg(not(desktop))]
    let _ = app;
}

/// Sent to the main view with a place in the app to open, from a plugin's
/// page in a window of its own or from the menu bar menu.
#[cfg(desktop)]
const MAIN_NAVIGATE_EVENT: &str = "desktop://main-navigate";

#[cfg(desktop)]
#[derive(Clone, Debug, serde::Serialize, PartialEq, Eq)]
struct MainNavigation<'a> {
    path: &'a str,
}

/// Opens a place in the main view and brings it forward. The path only names
/// a place; the main view reads it as it reads any of its own.
#[cfg(desktop)]
fn open_in_main<R>(app: &tauri::AppHandle<R>, path: &str) -> Result<(), String>
where
    R: tauri::Runtime,
{
    use tauri::Emitter;
    if app.get_webview_window("main").is_none() {
        return Err("the main view is closed".into());
    }
    show_main_window(app);
    app.emit_to("main", MAIN_NAVIGATE_EVENT, MainNavigation { path })
        .map_err(|error| error.to_string())
}
