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

/// Whether some window of the app has focus. The window that tells a
/// notification asks before it tells: a person looking at the app, in
/// whichever window, is not told through the system.
#[tauri::command]
pub fn desktop_app_in_front<R>(app: AppHandle<R>) -> bool
where
    R: Runtime,
{
    focused_window(&app).is_some()
}

#[cfg(test)]
mod tests {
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
