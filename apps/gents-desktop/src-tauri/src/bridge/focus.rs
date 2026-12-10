//! Which of the app's windows the person is looking at.
use tauri::{AppHandle, Manager, Runtime, WebviewWindow};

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
    fn only_the_windows_that_tell_notifications_ask_whether_the_app_is_in_front() {
        let permission = include_str!("../../permissions/app-in-front.toml");
        assert!(permission.contains("\"desktop_app_in_front\""));
        let path = format!(
            "{}/capabilities/app-in-front.json",
            env!("CARGO_MANIFEST_DIR")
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
