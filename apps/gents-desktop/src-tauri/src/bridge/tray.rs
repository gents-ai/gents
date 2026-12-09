//! The menu bar icon and its menu: the local node, switched on and off from
//! there, how many things wait on the person and how many sessions are
//! working, and the way into the app. The node's state comes from the node
//! service's own updates; the counts come from the main view
//! (`hooks/menuBarMark.ts`), on macOS only.
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, PoisonError};

use gents_desktop_bridge::contract::{
    MANAGED_SERVER_TRAY_START_EVENT, MANAGED_SERVER_TRAY_STOP_EVENT, MANAGED_SERVER_UPDATED_EVENT,
};
use gents_desktop_bridge::types::ManagedServerState;
use serde::Deserialize;
use tauri::image::Image;
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Emitter, Listener, Manager, Runtime};

use super::{open_in_main, show_main_window, TrayRuntimeState};

const TRAY_ID: &str = "gents-managed-server";

// The app menu's handler hears these too, so they are kept apart by prefix.
const NODE: &str = "tray-node";
const WAITING: &str = "tray-waiting";
const NEW_SESSION: &str = "tray-new-session";
const OPEN: &str = "tray-open";
const SETTINGS: &str = "tray-settings";
const QUIT: &str = "tray-quit";

/// Where the switch and the status line sit; the waiting row follows them.
const WAITING_AT: usize = 2;

/// What the main view counts: the things that wait on the person and the
/// sessions that are working.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Counts {
    waiting: u32,
    working: u32,
}

/// What the Local node switch does when chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NodeSwitch {
    Start,
    Stop,
    /// opens setting up a node on this machine in the main view
    SetUp,
}

/// The menu's changing rows.
#[derive(Debug, PartialEq, Eq)]
struct MenuView {
    /// the Local node switch: its label, whether it is on, and what choosing
    /// it does; it is held while it does nothing
    node_label: &'static str,
    node_on: bool,
    node_switch: Option<NodeSwitch>,
    status: String,
    /// the icon's tooltip: the status line once the node has reported
    tooltip: String,
    /// the row into the Mailbox, there exactly while the icon is marked
    waiting: Option<String>,
}

/// The rows for the node's last known state (none before the first update)
/// and the main view's counts. A node that is starting, or was started
/// outside Gents, is not switched from here; one not set up is set up.
fn menu_model(node: Option<ManagedServerState>, counts: Counts) -> MenuView {
    use NodeSwitch::{SetUp, Start, Stop};
    let (node_on, node_switch, state) = match node {
        Some(ManagedServerState::Running) => (true, Some(Stop), "Local node running"),
        Some(ManagedServerState::Starting) => (true, None, "Local node starting"),
        Some(ManagedServerState::External) => {
            (true, None, "Local node running (started outside Gents)")
        }
        Some(ManagedServerState::Stopped) => (false, Some(Start), "Local node stopped"),
        Some(ManagedServerState::Disabled) => (false, Some(SetUp), "Local node not set up"),
        Some(ManagedServerState::Failed) => (false, Some(Start), "Local node failed"),
        None => (false, None, "Local node status unavailable"),
    };
    let status = match counts.working {
        0 => state.to_owned(),
        1 => format!("{state} · 1 session working"),
        working => format!("{state} · {working} sessions working"),
    };
    let waiting = match counts.waiting {
        0 => None,
        1 => Some("1 thing needs you".to_owned()),
        waiting => Some(format!("{waiting} things need you")),
    };
    let node_label = match node {
        Some(ManagedServerState::Disabled) => "Set up local node…",
        _ => "Local node",
    };
    let tooltip = match node {
        Some(_) => status.clone(),
        None => "Gents".to_owned(),
    };
    MenuView {
        node_label,
        node_on,
        node_switch,
        status,
        tooltip,
        waiting,
    }
}

#[derive(Clone, Copy, Default)]
struct Shown {
    node: Option<ManagedServerState>,
    counts: Counts,
}

struct TrayMenu<R>
where
    R: Runtime,
{
    menu: Menu<R>,
    node: CheckMenuItem<R>,
    status: MenuItem<R>,
    waiting: MenuItem<R>,
    shown: Mutex<Shown>,
}

impl<R> TrayMenu<R>
where
    R: Runtime,
{
    fn shown(&self) -> Shown {
        *self.shown.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn update(&self, change: impl FnOnce(&mut Shown)) {
        change(&mut self.shown.lock().unwrap_or_else(PoisonError::into_inner));
    }

    // On the main thread only, so one pass reads whether the waiting row is
    // listed and inserts or removes it with nothing in between.
    fn show(&self, app: &AppHandle<R>) -> tauri::Result<MenuView> {
        let shown = self.shown();
        let view = menu_model(shown.node, shown.counts);
        self.node.set_text(view.node_label)?;
        self.node.set_checked(view.node_on)?;
        self.node.set_enabled(view.node_switch.is_some())?;
        self.status.set_text(&view.status)?;
        let listed = self.menu.get(WAITING).is_some();
        match &view.waiting {
            Some(text) => {
                self.waiting.set_text(text)?;
                if !listed {
                    self.menu.insert(&self.waiting, WAITING_AT)?;
                }
            }
            None if listed => self.menu.remove(&self.waiting)?,
            None => {}
        }
        if let Some(tray) = app.tray_by_id(TRAY_ID) {
            tray.set_tooltip(Some(&view.tooltip))?;
        }
        Ok(view)
    }
}

fn show_on_main_thread<R>(app: &AppHandle<R>)
where
    R: Runtime,
{
    let handle = app.clone();
    let shown = app.run_on_main_thread(move || {
        if let Err(error) = handle.state::<TrayMenu<R>>().show(&handle) {
            tracing::warn!(%error, "menu bar menu not updated");
        }
    });
    if let Err(error) = shown {
        tracing::warn!(%error, "menu bar menu not updated");
    }
}

#[cfg(target_os = "macos")]
fn icon(_app: &tauri::App) -> Result<Image<'static>, Box<dyn std::error::Error>> {
    Ok(Image::from_bytes(super::attention::icon_for(false))?)
}

#[cfg(not(target_os = "macos"))]
fn icon(app: &tauri::App) -> Result<Image<'_>, Box<dyn std::error::Error>> {
    Ok(app
        .default_window_icon()
        .cloned()
        .ok_or("missing application icon")?)
}

#[derive(Deserialize)]
struct NodeUpdate {
    state: ManagedServerState,
}

pub(super) fn setup(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    let local_node = cfg!(any(target_os = "macos", target_os = "linux"));
    let view = menu_model(None, Counts::default());
    let node = CheckMenuItem::with_id(
        app,
        NODE,
        view.node_label,
        view.node_switch.is_some(),
        view.node_on,
        None::<&str>,
    )?;
    let status = MenuItem::new(app, &view.status, false, None::<&str>)?;
    let waiting = MenuItem::with_id(app, WAITING, "", true, None::<&str>)?;
    let new_session =
        MenuItem::with_id(app, NEW_SESSION, "New session", true, Some("CmdOrCtrl+N"))?;
    let open = MenuItem::with_id(app, OPEN, "Open Gents", true, None::<&str>)?;
    let settings = MenuItem::with_id(app, SETTINGS, "Settings…", true, Some("CmdOrCtrl+,"))?;
    let quit = MenuItem::with_id(app, QUIT, "Quit Gents", true, Some("CmdOrCtrl+Q"))?;
    let menu = Menu::new(app)?;
    if local_node {
        menu.append_items(&[&node, &status, &PredefinedMenuItem::separator(app)?])?;
    }
    menu.append_items(&[
        &new_session,
        &open,
        &settings,
        &PredefinedMenuItem::separator(app)?,
        &quit,
    ])?;
    app.manage(TrayRuntimeState {
        active: Arc::new(AtomicBool::new(true)),
        main_hidden_by_close: AtomicBool::new(false),
    });
    app.manage(TrayMenu {
        menu: menu.clone(),
        node,
        status,
        waiting,
        shown: Mutex::new(Shown::default()),
    });
    let tray = TrayIconBuilder::with_id(TRAY_ID)
        .menu(&menu)
        .tooltip(&view.tooltip)
        .icon(icon(app)?)
        .icon_as_template(cfg!(target_os = "macos"))
        .on_menu_event(|app, event| match event.id.as_ref() {
            NODE => switch_node(app),
            WAITING => open_place(app, "/mailbox"),
            NEW_SESSION => open_place(app, "/sessions/new"),
            OPEN => show_main_window(app),
            SETTINGS => open_place(app, "/settings"),
            QUIT => app.exit(0),
            _ => {}
        })
        .build(app)?;
    tray.set_visible(true)?;

    if local_node {
        let handle = app.handle().clone();
        app.listen(MANAGED_SERVER_UPDATED_EVENT, move |event| {
            let node = serde_json::from_str::<NodeUpdate>(event.payload())
                .ok()
                .map(|update| update.state);
            handle
                .state::<TrayMenu<tauri::Wry>>()
                .update(|shown| shown.node = node);
            show_on_main_thread(&handle);
        });
    }
    Ok(())
}

/// The switch asks the main view to start or stop the node, as the node's
/// state last read; the check then stays as that state until the node
/// service reports the change.
fn switch_node<R>(app: &AppHandle<R>)
where
    R: Runtime,
{
    let menu = app.state::<TrayMenu<R>>();
    let shown = menu.shown();
    let view = menu_model(shown.node, shown.counts);
    let event = match view.node_switch {
        Some(NodeSwitch::Start) => Some(MANAGED_SERVER_TRAY_START_EVENT),
        Some(NodeSwitch::Stop) => Some(MANAGED_SERVER_TRAY_STOP_EVENT),
        Some(NodeSwitch::SetUp) => {
            open_place(app, "/local-node/setup");
            None
        }
        None => None,
    };
    if let Some(event) = event {
        if let Err(error) = app.emit_to("main", event, ()) {
            tracing::warn!(%error, "node switch not sent to the main view");
        }
    }
    if let Err(error) = menu.show(app) {
        tracing::warn!(%error, "menu bar menu not updated");
    }
}

fn open_place<R>(app: &AppHandle<R>, path: &str)
where
    R: Runtime,
{
    if let Err(error) = open_in_main(app, path) {
        tracing::warn!(%error, path, "menu bar place not opened");
    }
}

// Synchronous, so it runs on the main thread with the menu's other changes.
#[cfg(target_os = "macos")]
#[tauri::command]
pub fn desktop_set_menu_bar_status<R>(
    app: AppHandle<R>,
    waiting: u32,
    working: u32,
) -> Result<(), String>
where
    R: Runtime,
{
    let menu = app
        .try_state::<TrayMenu<R>>()
        .ok_or("the menu bar menu is missing")?;
    let was_marked = menu.shown().counts.waiting > 0;
    menu.update(|shown| shown.counts = Counts { waiting, working });
    let view = menu.show(&app).map_err(|error| error.to_string())?;
    if view.waiting.is_some() == was_marked {
        return Ok(());
    }
    let tray = app
        .tray_by_id(TRAY_ID)
        .ok_or("the menu bar icon is missing")?;
    super::attention::mark(&tray, view.waiting.is_some()).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATES: [Option<ManagedServerState>; 7] = [
        None,
        Some(ManagedServerState::Disabled),
        Some(ManagedServerState::Starting),
        Some(ManagedServerState::Running),
        Some(ManagedServerState::External),
        Some(ManagedServerState::Stopped),
        Some(ManagedServerState::Failed),
    ];

    const fn counts(waiting: u32, working: u32) -> Counts {
        Counts { waiting, working }
    }

    #[test]
    fn the_status_line_names_the_node_and_the_sessions_working() {
        let line = |node, working| menu_model(Some(node), counts(0, working)).status;
        assert_eq!(
            line(ManagedServerState::Running, 3),
            "Local node running · 3 sessions working"
        );
        assert_eq!(
            line(ManagedServerState::Running, 1),
            "Local node running · 1 session working"
        );
        assert_eq!(line(ManagedServerState::Running, 0), "Local node running");
        assert_eq!(line(ManagedServerState::Starting, 0), "Local node starting");
        assert_eq!(line(ManagedServerState::Stopped, 0), "Local node stopped");
        assert_eq!(
            line(ManagedServerState::Disabled, 0),
            "Local node not set up"
        );
        assert_eq!(
            line(ManagedServerState::External, 2),
            "Local node running (started outside Gents) · 2 sessions working"
        );
        assert_eq!(line(ManagedServerState::Failed, 0), "Local node failed");
        assert_eq!(
            menu_model(None, counts(0, 0)).status,
            "Local node status unavailable"
        );
    }

    #[test]
    fn the_waiting_row_is_there_exactly_while_something_waits() {
        for node in STATES {
            for working in [0, 2] {
                assert_eq!(menu_model(node, counts(0, working)).waiting, None);
                assert_eq!(
                    menu_model(node, counts(1, working)).waiting.as_deref(),
                    Some("1 thing needs you")
                );
                assert_eq!(
                    menu_model(node, counts(7, working)).waiting.as_deref(),
                    Some("7 things need you")
                );
            }
        }
    }

    #[test]
    fn the_switch_shows_the_node_and_is_held_while_it_is_not_ours_to_switch() {
        let switch = |node| {
            let view = menu_model(node, counts(2, 1));
            (view.node_on, view.node_switch)
        };
        use NodeSwitch::{SetUp, Start, Stop};
        assert_eq!(
            switch(Some(ManagedServerState::Running)),
            (true, Some(Stop))
        );
        assert_eq!(switch(Some(ManagedServerState::Starting)), (true, None));
        assert_eq!(switch(Some(ManagedServerState::External)), (true, None));
        assert_eq!(
            switch(Some(ManagedServerState::Stopped)),
            (false, Some(Start))
        );
        assert_eq!(
            switch(Some(ManagedServerState::Failed)),
            (false, Some(Start))
        );
        assert_eq!(
            switch(Some(ManagedServerState::Disabled)),
            (false, Some(SetUp))
        );
        assert_eq!(switch(None), (false, None));
    }

    #[test]
    fn a_node_not_set_up_is_switched_on_through_setup() {
        let view = menu_model(Some(ManagedServerState::Disabled), counts(0, 0));
        assert_eq!(view.node_label, "Set up local node…");
        assert_eq!(
            (view.node_on, view.node_switch),
            (false, Some(NodeSwitch::SetUp))
        );
        for node in STATES
            .into_iter()
            .filter(|node| *node != Some(ManagedServerState::Disabled))
        {
            assert_eq!(menu_model(node, counts(0, 0)).node_label, "Local node");
        }
    }

    #[test]
    fn the_tooltip_is_the_app_until_the_node_reports() {
        assert_eq!(menu_model(None, counts(3, 2)).tooltip, "Gents");
        assert_eq!(
            menu_model(Some(ManagedServerState::Running), counts(0, 2)).tooltip,
            "Local node running · 2 sessions working"
        );
    }

    #[test]
    fn the_node_state_is_read_from_the_node_service_update() {
        let update: NodeUpdate =
            serde_json::from_str(r#"{"state":"external","autoStart":true,"nodeName":"n"}"#)
                .unwrap();
        assert_eq!(update.state, ManagedServerState::External);
    }
}
