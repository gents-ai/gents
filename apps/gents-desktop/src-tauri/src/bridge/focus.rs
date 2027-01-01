//! Which of the app's windows the person is looking at.
#[cfg(target_os = "macos")]
use std::sync::Mutex;

use tauri::{AppHandle, Manager, Runtime, WebviewWindow};

/// The view of the app (the main view or another, never a plugin's own
/// window) that had focus last: where a clicked notification opens, and
/// what a repeat launch, the Dock and Open Gents bring forward. Only macOS
/// reports the focus events it is remembered from to the shell.
#[cfg(target_os = "macos")]
#[derive(Default)]
pub(super) struct LastView(Mutex<Option<String>>);

#[cfg(target_os = "macos")]
pub(super) fn setup<R>(app: &tauri::App<R>)
where
    R: Runtime,
{
    app.manage(LastView::default());
}

/// Remembers `label` once it has focus, when it is a view of the app.
#[cfg(target_os = "macos")]
pub(super) fn focused<R>(app: &AppHandle<R>, label: &str)
where
    R: Runtime,
{
    if super::plugin_window::is_page_window(label) {
        return;
    }
    if let Some(last) = app.try_state::<LastView>() {
        *last
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(label.to_owned());
    }
}

/// The view the person used last, if it is still there.
#[cfg(target_os = "macos")]
pub(super) fn last_view<R>(app: &AppHandle<R>) -> Option<String>
where
    R: Runtime,
{
    app.try_state::<LastView>()?
        .0
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// Where a clicked notification opens. A plugin's own window opens its own
/// notices. Anything else opens in the view the person used last while it
/// is open (the main view not while it is closed out of sight), otherwise
/// in the main view while it is shown, otherwise in another open view, the
/// lowest numbered; the main view comes back only when no other view is
/// open, and without it the posting window opens it. `open` holds every
/// open window's label.
#[cfg(any(target_os = "macos", test))]
pub(super) fn click_target<'a>(
    posting: &'a str,
    last: Option<&'a str>,
    open: &[&'a str],
    main_hidden: bool,
) -> &'a str {
    if super::plugin_window::is_page_window(posting) {
        return posting;
    }
    let shown = |label: &&str| {
        open.contains(label)
            && !super::plugin_window::is_page_window(label)
            && !(*label == "main" && main_hidden)
    };
    if let Some(last) = last.filter(shown) {
        return last;
    }
    if shown(&"main") {
        return "main";
    }
    let number = |label: &str| {
        label
            .strip_prefix("gents-view-")
            .and_then(|n| n.parse::<u64>().ok())
            .unwrap_or(u64::MAX)
    };
    let mut others: Vec<&str> = open
        .iter()
        .copied()
        .filter(|label| *label != "main" && shown(label))
        .collect();
    others.sort_unstable_by_key(|label| (number(label), *label));
    match others.first() {
        Some(other) => other,
        None if open.contains(&"main") => "main",
        None => posting,
    }
}

/// The view a repeat launch, the Dock icon and Open Gents bring forward, as
/// `ClientShell.ViewForward.comesForward` decides: the main view while the
/// person closed it out of sight, otherwise the view used last while it is
/// open, otherwise the main view. `open` holds every open window's label.
#[cfg(any(target_os = "macos", test))]
pub(super) fn launch_view<'a>(last: Option<&'a str>, open: &[&str], main_closed: bool) -> &'a str {
    let last_open =
        last.filter(|label| open.contains(label) && !super::plugin_window::is_page_window(label));
    match last_open {
        Some(last) if !main_closed => last,
        _ => "main",
    }
}

/// The app's window that has focus; none while another app is in front or
/// every window of this one is hidden.
pub(super) fn focused_window<R>(app: &AppHandle<R>) -> Option<WebviewWindow<R>>
where
    R: Runtime,
{
    app.webview_windows()
        .into_values()
        .find(|window| window.is_focused().unwrap_or(false))
}

/// Whether the window labelled `focused` shows the notice in place of the
/// system. A plugin's own window shows one page, never the app's fleet, so
/// it counts only for `pages`: a plugin's notices, which the window in
/// front shows itself.
fn shows_in_front(focused: Option<&str>, pages: bool) -> bool {
    focused.is_some_and(|label| pages || !super::plugin_window::is_page_window(label))
}

/// Whether a window of the app that would show the notice itself has focus.
/// The window that tells a notification asks before it tells: a person
/// looking at such a window is not told through the system.
#[tauri::command]
pub fn desktop_app_in_front<R>(app: AppHandle<R>, pages: bool) -> bool
where
    R: Runtime,
{
    shows_in_front(focused_window(&app).as_ref().map(|w| w.label()), pages)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plugin_s_own_window_in_front_hides_only_plugins_notices() {
        for view in ["main", "gents-view-3"] {
            assert!(shows_in_front(Some(view), false));
            assert!(shows_in_front(Some(view), true));
        }
        let page = super::super::plugin_window::LABEL_PREFIX.to_owned() + "626f617264";
        assert!(!shows_in_front(Some(&page), false));
        assert!(shows_in_front(Some(&page), true));
        assert!(!shows_in_front(None, false));
        assert!(!shows_in_front(None, true));
    }

    #[test]
    fn a_click_opens_in_the_view_used_last_and_brings_main_back_only_alone() {
        let page = super::super::plugin_window::LABEL_PREFIX.to_owned() + "626f617264";
        let open = [
            "main",
            "gents-view-10",
            "gents-view-2",
            "gents-view-1x",
            page.as_str(),
        ];
        assert_eq!(
            click_target("main", Some("gents-view-10"), &open, true),
            "gents-view-10"
        );
        assert_eq!(click_target("main", Some("main"), &open, false), "main");
        /* the last view gone or a plugin's own: the main view while shown */
        assert_eq!(
            click_target("main", Some("gents-view-9"), &open, false),
            "main"
        );
        assert_eq!(
            click_target("main", Some(page.as_str()), &open, false),
            "main"
        );
        /* main closed out of sight: the lowest numbered other view */
        assert_eq!(
            click_target("main", Some("main"), &open, true),
            "gents-view-2"
        );
        assert_eq!(click_target("main", None, &open, true), "gents-view-2");
        /* main closed with Cmd-W while a new window is open, whichever
        had focus last */
        let two = ["main", "gents-view-1"];
        assert_eq!(
            click_target("main", Some("main"), &two, true),
            "gents-view-1"
        );
        assert_eq!(
            click_target("main", Some("gents-view-1"), &two, true),
            "gents-view-1"
        );
        /* main comes back only alone */
        assert_eq!(
            click_target("main", Some(page.as_str()), &["main", page.as_str()], true),
            "main"
        );
        assert_eq!(click_target("main", None, &["main"], true), "main");
        /* without the main view */
        assert_eq!(
            click_target("gents-view-3", None, &["gents-view-3"], true),
            "gents-view-3"
        );
        assert_eq!(
            click_target("gents-view-3", None, &[], true),
            "gents-view-3"
        );
        /* a plugin's own window opens its own notices */
        assert_eq!(
            click_target(page.as_str(), Some("gents-view-2"), &open, false),
            page.as_str()
        );
    }

    #[test]
    fn a_launch_brings_forward_the_view_the_model_names() {
        let page = super::super::plugin_window::LABEL_PREFIX.to_owned() + "626f617264";
        let open = ["main", "gents-view-2", page.as_str()];
        for case in
            gents_lean_vocab::families::client_shell_view_forward_comes_forward::cases::<String>()
        {
            /* each way the view used last can be open, or not open as a view */
            let lasts: &[Option<&str>] = if case.input.last_open {
                &[Some("gents-view-2")]
            } else {
                &[None, Some("gents-view-9"), Some(page.as_str())]
            };
            for &last in lasts {
                let view = launch_view(last, &open, case.input.main_closed);
                case.check(if Some(view) == last { "last" } else { view }.to_owned());
            }
        }
    }

    /* the main view used last is both views the model chooses between */
    #[test]
    fn a_launch_after_the_main_view_was_used_last_brings_it() {
        let open = ["main", "gents-view-2"];
        for main_closed in [false, true] {
            assert_eq!(launch_view(Some("main"), &open, main_closed), "main");
        }
    }

    #[test]
    fn only_the_windows_that_tell_notifications_ask_whether_the_app_is_in_front() {
        let permission = include_str!("../../permissions/app-in-front.toml");
        assert!(permission.contains("\"desktop_app_in_front\""));
        let path = format!(
            "{}/capabilities/app-in-front.json",
            gents_store::test_support::manifest_dir().display()
        );
        let capability: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert_eq!(
            capability["windows"],
            serde_json::json!(["main", "gents-plugin-*"])
        );
        assert_eq!(
            capability["permissions"],
            serde_json::json!(["app-in-front"])
        );
    }
}
