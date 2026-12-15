//! The menu bar icon and its menu: the local node's state and what can be
//! done with it from there, how many things wait on the person and how many
//! sessions are working, and the way into the app. The node's state comes
//! from the node service's own updates; the counts come from the main view
//! (`hooks/menuBarMark.ts`), on macOS only.
use std::sync::{Mutex, PoisonError};

use gents_desktop_bridge::contract::{
    MANAGED_SERVER_TRAY_START_EVENT, MANAGED_SERVER_TRAY_STOP_EVENT, MANAGED_SERVER_UPDATED_EVENT,
};
use gents_desktop_bridge::types::ManagedServerState;
use serde::Deserialize;
use tauri::image::Image;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Emitter, Listener, Manager, Runtime};

use super::{open_in_main, show_main_window, TrayRuntimeState};

const TRAY_ID: &str = "gents-managed-server";

// The app menu's handler hears these too, so they are kept apart by prefix.
const NODE_ACTION: &str = "tray-node-action";
const NODE_SETTINGS: &str = "tray-node-settings";
const WAITING: &str = "tray-waiting";
const NEW_SESSION: &str = "tray-new-session";
const OPEN: &str = "tray-open";
const SETTINGS: &str = "tray-settings";
const QUIT: &str = "tray-quit";

const SETTINGS_LABEL: &str = "Local node settings…";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Counts {
    waiting: u32,
    working: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NodeAction {
    Start,
    Stop,
    TryAgain,
    SetUp,
}

/// What choosing a node action does: a request to the main view, or a place
/// opened in it.
#[derive(Debug, PartialEq, Eq)]
enum Chosen {
    Send(&'static str),
    Open(&'static str),
}

impl NodeAction {
    fn chosen(self) -> Chosen {
        match self {
            NodeAction::Start | NodeAction::TryAgain => {
                Chosen::Send(MANAGED_SERVER_TRAY_START_EVENT)
            }
            NodeAction::Stop => Chosen::Send(MANAGED_SERVER_TRAY_STOP_EVENT),
            NodeAction::SetUp => Chosen::Open("/local-node/setup"),
        }
    }

    fn label(self) -> &'static str {
        match self {
            NodeAction::Start => "Start local node",
            NodeAction::Stop => "Stop local node",
            NodeAction::TryAgain => "Try again",
            NodeAction::SetUp => "Set up local node…",
        }
    }
}

/// `show` lists the optional rows after the status line in field order.
#[derive(Debug, PartialEq, Eq)]
struct MenuView {
    status: String,
    action: Option<NodeAction>,
    /// a running node's configuration is read, whoever started it
    settings: bool,
    /// the icon's tooltip: the status line once the node has reported
    tooltip: String,
    /// there exactly while the icon is marked
    waiting: Option<String>,
}

/// The rows for the node's last known state (none before the first update)
/// and the main view's counts. A node that is starting, or was started
/// outside Gents, has no action here.
fn menu_model(node: Option<ManagedServerState>, counts: Counts) -> MenuView {
    use NodeAction::{SetUp, Start, Stop, TryAgain};
    let (status, action) = match node {
        Some(ManagedServerState::Running) => (
            match counts.working {
                0 => "Local node running".to_owned(),
                1 => "Local node running · 1 session working".to_owned(),
                working => format!("Local node running · {working} sessions working"),
            },
            Some(Stop),
        ),
        Some(ManagedServerState::Starting) => ("Local node starting…".to_owned(), None),
        Some(ManagedServerState::Stopped) => ("Local node stopped".to_owned(), Some(Start)),
        Some(ManagedServerState::Failed) => {
            ("Local node failed to start".to_owned(), Some(TryAgain))
        }
        Some(ManagedServerState::Disabled) => ("Local node not set up".to_owned(), Some(SetUp)),
        Some(ManagedServerState::External) => (
            "Local node running · started outside Gents".to_owned(),
            None,
        ),
        None => ("Checking local node…".to_owned(), None),
    };
    let waiting = match counts.waiting {
        0 => None,
        1 => Some("1 thing needs you".to_owned()),
        waiting => Some(format!("{waiting} things need you")),
    };
    let tooltip = match node {
        Some(_) => status.clone(),
        None => "Gents".to_owned(),
    };
    let settings = matches!(
        node,
        Some(ManagedServerState::Running | ManagedServerState::External)
    );
    MenuView {
        status,
        action,
        settings,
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
    status: MenuItem<R>,
    action: MenuItem<R>,
    settings: MenuItem<R>,
    waiting: MenuItem<R>,
    shown: Mutex<Shown>,
    // What the action row offers as listed, which a click acts on: the
    // node's state can move on before the menu is shown again.
    listed_action: Mutex<Option<NodeAction>>,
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

    /// Lists `item` at `at` with `text`, or takes it out without one; whether
    /// it is listed afterwards.
    fn list(&self, item: &MenuItem<R>, text: Option<&str>, at: usize) -> tauri::Result<bool> {
        let listed = self.menu.get(item.id()).is_some();
        match text {
            Some(text) => {
                item.set_text(text)?;
                if !listed {
                    self.menu.insert(item, at)?;
                }
                Ok(true)
            }
            None if listed => self.menu.remove(item).map(|()| false),
            None => Ok(false),
        }
    }

    // On the main thread only, so one pass reads which optional rows are
    // listed and inserts or removes them with nothing in between.
    fn show(&self, app: &AppHandle<R>) -> tauri::Result<MenuView> {
        let shown = self.shown();
        let view = menu_model(shown.node, shown.counts);
        self.status.set_text(&view.status)?;
        let mut at = 1;
        at += usize::from(self.list(&self.action, view.action.map(NodeAction::label), at)?);
        *self
            .listed_action
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = view.action;
        let settings = view.settings.then_some(SETTINGS_LABEL);
        at += usize::from(self.list(&self.settings, settings, at)?);
        self.list(&self.waiting, view.waiting.as_deref(), at)?;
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
    let status = MenuItem::new(app, &view.status, false, None::<&str>)?;
    let action = MenuItem::with_id(app, NODE_ACTION, "", true, None::<&str>)?;
    let node_settings = MenuItem::with_id(app, NODE_SETTINGS, SETTINGS_LABEL, true, None::<&str>)?;
    let waiting = MenuItem::with_id(app, WAITING, "", true, None::<&str>)?;
    let new_session =
        MenuItem::with_id(app, NEW_SESSION, "New session", true, Some("CmdOrCtrl+N"))?;
    let open = MenuItem::with_id(app, OPEN, "Open Gents", true, None::<&str>)?;
    let settings = MenuItem::with_id(app, SETTINGS, "Settings…", true, Some("CmdOrCtrl+,"))?;
    let quit = MenuItem::with_id(app, QUIT, "Quit Gents", true, Some("CmdOrCtrl+Q"))?;
    let menu = Menu::new(app)?;
    if local_node {
        menu.append_items(&[&status, &PredefinedMenuItem::separator(app)?])?;
    }
    menu.append_items(&[
        &new_session,
        &open,
        &settings,
        &PredefinedMenuItem::separator(app)?,
        &quit,
    ])?;
    app.manage(TrayMenu {
        menu: menu.clone(),
        status,
        action,
        settings: node_settings,
        waiting,
        shown: Mutex::new(Shown::default()),
        listed_action: Mutex::new(None),
    });
    let tray = TrayIconBuilder::with_id(TRAY_ID)
        .menu(&menu)
        .tooltip(&view.tooltip)
        .icon(icon(app)?)
        .icon_as_template(cfg!(target_os = "macos"))
        .on_menu_event(|app, event| match event.id.as_ref() {
            NODE_ACTION => act_on_node(app),
            NODE_SETTINGS => open_place(app, "/local-node/settings"),
            WAITING => open_place(app, "/mailbox"),
            NEW_SESSION => open_place(app, "/sessions/new"),
            OPEN => show_main_window(app),
            SETTINGS => open_place(app, "/settings"),
            QUIT => app.exit(0),
            _ => {}
        })
        .build(app)?;
    // Hidden before the run loop first draws it, so a hidden icon never flashes.
    #[cfg(target_os = "macos")]
    let shown = app.state::<super::menu_bar::MenuBarSetting>().shown();
    #[cfg(not(target_os = "macos"))]
    let shown = true;
    tray.set_visible(shown)?;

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

fn act_on_node<R>(app: &AppHandle<R>)
where
    R: Runtime,
{
    let listed = *app
        .state::<TrayMenu<R>>()
        .listed_action
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    match listed.map(NodeAction::chosen) {
        Some(Chosen::Send(event)) => {
            if let Err(error) = app.emit_to("main", event, ()) {
                tracing::warn!(%error, "node action not sent to the main view");
            }
        }
        Some(Chosen::Open(path)) => open_place(app, path),
        None => {}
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

/// Whether the icon is sure to be there to open the app: it was created, and
/// the system shows it.
pub(super) fn icon_reachable<R>(app: &tauri::App<R>) -> bool
where
    R: Runtime,
{
    app.state::<TrayRuntimeState>().active && icon_shown(app)
}

/// On macOS the icon shows while the person keeps it.
#[cfg(target_os = "macos")]
fn icon_shown<R>(app: &tauri::App<R>) -> bool
where
    R: Runtime,
{
    app.state::<super::menu_bar::MenuBarSetting>().shown()
}

/// Windows always shows the icon; not every Linux desktop does.
#[cfg(not(target_os = "macos"))]
fn icon_shown<R>(_app: &tauri::App<R>) -> bool
where
    R: Runtime,
{
    cfg!(windows)
}

/// Shows or hides the menu bar icon. A hidden icon keeps its menu and mark
/// up to date, so it comes back as it would have been.
#[cfg(target_os = "macos")]
pub(super) fn show_icon<R>(app: &AppHandle<R>, shown: bool) -> Result<(), String>
where
    R: Runtime,
{
    app.tray_by_id(TRAY_ID)
        .ok_or("the menu bar icon is missing")?
        .set_visible(shown)
        .map_err(|error| error.to_string())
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

    const fn counts(waiting: u32, working: u32) -> Counts {
        Counts { waiting, working }
    }

    fn rows(node: Option<ManagedServerState>, working: u32) -> (String, Option<&'static str>) {
        let view = menu_model(node, counts(0, working));
        (view.status, view.action.map(NodeAction::label))
    }

    fn row(status: &str, action: Option<&'static str>) -> (String, Option<&'static str>) {
        (status.to_owned(), action)
    }

    #[test]
    fn a_running_node_counts_the_sessions_working_and_can_be_stopped() {
        let running = Some(ManagedServerState::Running);
        assert_eq!(
            rows(running, 3),
            row(
                "Local node running · 3 sessions working",
                Some("Stop local node")
            )
        );
        assert_eq!(
            rows(running, 1),
            row(
                "Local node running · 1 session working",
                Some("Stop local node")
            )
        );
        assert_eq!(
            rows(running, 0),
            row("Local node running", Some("Stop local node"))
        );
    }

    #[test]
    fn a_starting_node_has_no_action() {
        assert_eq!(
            rows(Some(ManagedServerState::Starting), 2),
            row("Local node starting…", None)
        );
    }

    #[test]
    fn a_stopped_node_can_be_started() {
        assert_eq!(
            rows(Some(ManagedServerState::Stopped), 0),
            row("Local node stopped", Some("Start local node"))
        );
    }

    #[test]
    fn a_failed_start_can_be_tried_again() {
        assert_eq!(
            rows(Some(ManagedServerState::Failed), 0),
            row("Local node failed to start", Some("Try again"))
        );
    }

    #[test]
    fn each_action_does_what_its_row_says() {
        assert_eq!(
            NodeAction::Start.chosen(),
            Chosen::Send(MANAGED_SERVER_TRAY_START_EVENT)
        );
        assert_eq!(
            NodeAction::TryAgain.chosen(),
            Chosen::Send(MANAGED_SERVER_TRAY_START_EVENT)
        );
        assert_eq!(
            NodeAction::Stop.chosen(),
            Chosen::Send(MANAGED_SERVER_TRAY_STOP_EVENT)
        );
        assert_eq!(
            NodeAction::SetUp.chosen(),
            Chosen::Open("/local-node/setup")
        );
    }

    #[test]
    fn a_node_not_set_up_is_set_up() {
        assert_eq!(
            rows(Some(ManagedServerState::Disabled), 0),
            row("Local node not set up", Some("Set up local node…"))
        );
    }

    #[test]
    fn a_node_started_outside_gents_has_no_action() {
        assert_eq!(
            rows(Some(ManagedServerState::External), 2),
            row("Local node running · started outside Gents", None)
        );
    }

    #[test]
    fn before_the_first_update_the_node_is_being_checked() {
        assert_eq!(rows(None, 2), row("Checking local node…", None));
    }

    #[test]
    fn the_optional_rows_come_and_go_independently() {
        let view = |node, waiting| menu_model(node, counts(waiting, 0));
        let both = view(Some(ManagedServerState::Stopped), 7);
        assert_eq!(
            (both.action, both.waiting.as_deref()),
            (Some(NodeAction::Start), Some("7 things need you"))
        );
        let neither = view(Some(ManagedServerState::Starting), 0);
        assert_eq!((neither.action, neither.waiting), (None, None));
        let waiting_alone = view(None, 1);
        assert_eq!(
            (waiting_alone.action, waiting_alone.waiting.as_deref()),
            (None, Some("1 thing needs you"))
        );
        let all = view(Some(ManagedServerState::Running), 2);
        assert_eq!(
            (all.action, all.settings, all.waiting.as_deref()),
            (Some(NodeAction::Stop), true, Some("2 things need you"))
        );
        let settings_alone = view(Some(ManagedServerState::External), 0);
        assert_eq!(
            (
                settings_alone.action,
                settings_alone.settings,
                settings_alone.waiting
            ),
            (None, true, None)
        );
    }

    #[test]
    fn the_settings_row_is_there_while_the_node_runs() {
        let settings = |node| menu_model(node, counts(0, 0)).settings;
        assert!(settings(Some(ManagedServerState::Running)));
        assert!(settings(Some(ManagedServerState::External)));
        for node in [
            None,
            Some(ManagedServerState::Starting),
            Some(ManagedServerState::Stopped),
            Some(ManagedServerState::Failed),
            Some(ManagedServerState::Disabled),
        ] {
            assert!(!settings(node), "{node:?}");
        }
    }

    #[test]
    fn the_tooltip_is_the_status_line_once_the_node_reports() {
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
