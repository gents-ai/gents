use std::sync::Mutex;

use block2::{DynBlock, RcBlock};
use objc2::rc::Retained;
use objc2::runtime::{Bool, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{define_class, msg_send, AnyThread, DefinedClass};
use objc2_foundation::{NSArray, NSBundle, NSError, NSString};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNAuthorizationStatus, UNMutableNotificationContent, UNNotification,
    UNNotificationDefaultActionIdentifier, UNNotificationPresentationOptions,
    UNNotificationRequest, UNNotificationResponse, UNNotificationSettings,
    UNUserNotificationCenter, UNUserNotificationCenterDelegate,
};
use serde::Serialize;
use tauri::{App, AppHandle, Emitter, Manager, WebviewWindow};
use tokio::sync::oneshot;

const CLICKED: &str = "desktop://notification-clicked";

define_class!(
    #[unsafe(super(NSObject))]
    #[ivars = AppHandle]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl UNUserNotificationCenterDelegate for Delegate {
        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn will_present(
            &self,
            _center: &UNUserNotificationCenter,
            _notification: &UNNotification,
            completion: &DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
        ) {
            #[allow(deprecated)]
            let options = if objc2::available!(macos = 11.0) {
                UNNotificationPresentationOptions::Banner | UNNotificationPresentationOptions::List
            } else {
                UNNotificationPresentationOptions::Alert
            };
            completion.call((options,));
        }

        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn did_receive(
            &self,
            _center: &UNUserNotificationCenter,
            response: &UNNotificationResponse,
            completion: &DynBlock<dyn Fn()>,
        ) {
            // SAFETY: Apple's default action name is a process-lifetime NSString constant.
            if &*response.actionIdentifier() == unsafe { UNNotificationDefaultActionIdentifier } {
                let identifier = response.notification().request().identifier().to_string();
                if let Some((label, id)) = identifier.rsplit_once(':') {
                    show_posting_window(self.ivars(), label, id);
                }
            }
            completion.call(());
        }
    }
);

struct Notifications {
    _delegate: Retained<Delegate>,
}

pub(super) fn setup(app: &mut App) {
    if !objc2::available!(macos = 10.14) || NSBundle::mainBundle().bundleIdentifier().is_none() {
        return;
    }
    let delegate = Delegate::alloc().set_ivars(app.handle().clone());
    // SAFETY: the delegate inherits NSObject's initializer.
    let delegate: Retained<Delegate> = unsafe { msg_send![super(delegate), init] };
    UNUserNotificationCenter::currentNotificationCenter()
        .setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    app.manage(Notifications {
        _delegate: delegate,
    });
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Permission {
    Default,
    Denied,
    Granted,
}

impl From<UNAuthorizationStatus> for Permission {
    fn from(status: UNAuthorizationStatus) -> Self {
        match status {
            UNAuthorizationStatus::Authorized
            | UNAuthorizationStatus::Provisional
            | UNAuthorizationStatus::Ephemeral => Self::Granted,
            UNAuthorizationStatus::Denied => Self::Denied,
            _ => Self::Default,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Posted {
    reports_click: bool,
}

#[derive(Debug, thiserror::Error)]
enum NotificationError {
    #[error("Notifications require the Gents app bundle on macOS 10.14 or newer")]
    Unbundled,
    #[error("macOS could not read the Gents notification settings")]
    SettingsUnavailable,
    #[error("macOS did not return a notification result")]
    NoResult(#[from] oneshot::error::RecvError),
    #[error("{0}")]
    System(String),
}

fn center(app: &AppHandle) -> Result<Retained<UNUserNotificationCenter>, NotificationError> {
    if app.try_state::<Notifications>().is_none() {
        return Err(NotificationError::Unbundled);
    }
    Ok(UNUserNotificationCenter::currentNotificationCenter())
}

fn completion<T>() -> (impl Fn(T), oneshot::Receiver<T>) {
    let (send, receive) = oneshot::channel();
    let send = Mutex::new(Some(send));
    (
        move |value| {
            if let Some(send) = send.lock().ok().and_then(|mut guard| guard.take()) {
                let _ = send.send(value);
            }
        },
        receive,
    )
}

fn system_result(error: *mut NSError) -> Result<(), NotificationError> {
    // SAFETY: the notification completion handler's NSError is valid for this call.
    match unsafe { error.as_ref() } {
        Some(error) => Err(NotificationError::System(
            error.localizedDescription().to_string(),
        )),
        None => Ok(()),
    }
}

async fn notification_permission(app: &AppHandle) -> Result<Permission, NotificationError> {
    let (send, receive) = completion();
    {
        let callback = RcBlock::new(move |settings: *mut UNNotificationSettings| {
            // SAFETY: a non-null settings object lives for this callback.
            send(
                unsafe { settings.as_ref() }
                    .map(|settings| Permission::from(settings.authorizationStatus()))
                    .ok_or(NotificationError::SettingsUnavailable),
            );
        });
        let center = center(app)?;
        // SAFETY: an isolated macOS process can receive nil here despite the SDK's nonnull annotation.
        let (): () = unsafe {
            msg_send![&*center, getNotificationSettingsWithCompletionHandler: &*callback]
        };
    }
    receive.await?
}

#[tauri::command]
pub async fn desktop_notification_permission(app: AppHandle) -> Result<Permission, String> {
    notification_permission(&app)
        .await
        .map_err(|error| error.to_string())
}

async fn request_notifications(app: &AppHandle) -> Result<Permission, NotificationError> {
    let (send, receive) = completion();
    {
        let callback = RcBlock::new(move |_: Bool, error| send(system_result(error)));
        center(app)?.requestAuthorizationWithOptions_completionHandler(
            UNAuthorizationOptions::Alert,
            &callback,
        );
    }
    receive.await??;
    notification_permission(app).await
}

#[tauri::command]
pub async fn desktop_request_notifications(app: AppHandle) -> Result<Permission, String> {
    request_notifications(&app)
        .await
        .map_err(|error| error.to_string())
}

const NOTIFICATION_SETTINGS_URL: &str =
    "x-apple.systempreferences:com.apple.Notifications-Settings.extension";

#[tauri::command]
pub async fn desktop_open_notification_settings() -> Result<(), String> {
    let status = tokio::process::Command::new("open")
        .arg(NOTIFICATION_SETTINGS_URL)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .await
        .map_err(|error| format!("could not launch System Settings: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "System Settings launcher exited with status {status}"
        ))
    }
}

fn validate(title: &str, body: Option<&str>, id: &str) -> Result<(), String> {
    if title.trim().is_empty() || title.len() > 256 {
        return Err("a notification needs a title of at most 256 bytes".into());
    }
    if body.is_some_and(|body| body.len() > 1024) {
        return Err("a notification's body is at most 1024 bytes".into());
    }
    validate_id(id)
}

/// A view's own id for a notice: no `:`, so with the view's label in front
/// it names only that view's notices.
fn validate_id(id: &str) -> Result<(), String> {
    if id.is_empty()
        || id.len() > 64
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        return Err("a notification's id is letters, digits, dashes and underscores".into());
    }
    Ok(())
}

/// A click on a notice: the view where it opens comes forward, and the
/// window that posted it, which knows what it was about, hears the id and
/// that view.
#[derive(Clone, Serialize)]
struct Clicked<'a> {
    id: &'a str,
    window: &'a str,
}

fn show_posting_window(app: &AppHandle, label: &str, id: &str) {
    let windows = app.webview_windows();
    let open: Vec<&str> = windows.keys().map(String::as_str).collect();
    let last = super::focus::last_view(app);
    let main_hidden = windows
        .get("main")
        .is_some_and(|main| super::main_closed_out_of_sight(app, main));
    let target = super::focus::click_target(label, last.as_deref(), &open, main_hidden);
    super::show_view(app, target);
    let clicked = Clicked { id, window: target };
    if let Err(error) = app.emit_to(label, CLICKED, clicked) {
        tracing::warn!(%error, "could not tell a view its notification was clicked");
    }
}

async fn post(
    app: &AppHandle,
    identifier: &str,
    title: &str,
    body: Option<&str>,
) -> Result<(), NotificationError> {
    let (send, receive) = completion();
    {
        let center = center(app)?;
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(title));
        if let Some(body) = body {
            content.setBody(&NSString::from_str(body));
        }
        let identifier = NSString::from_str(identifier);
        let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
            &identifier,
            &content,
            None,
        );
        let callback = RcBlock::new(move |error| send(system_result(error)));
        center.addNotificationRequest_withCompletionHandler(&request, Some(&callback));
    }
    receive.await?
}

#[tauri::command]
pub async fn desktop_post_notification(
    app: AppHandle,
    window: WebviewWindow,
    title: String,
    body: Option<String>,
    id: String,
) -> Result<Posted, String> {
    validate(&title, body.as_deref(), &id)?;
    let identifier = format!("{}:{id}", window.label());
    post(&app, &identifier, &title, body.as_deref())
        .await
        .map_err(|error| error.to_string())?;
    Ok(Posted {
        reports_click: true,
    })
}

const WITHDRAWN_AT_ONCE: usize = 64;

/// The system's identifiers of the notices `ids` the view labelled `label`
/// posted.
fn identifiers(label: &str, ids: &[String]) -> Result<Vec<String>, String> {
    if ids.len() > WITHDRAWN_AT_ONCE {
        return Err(format!(
            "at most {WITHDRAWN_AT_ONCE} notifications are withdrawn at once"
        ));
    }
    ids.iter()
        .map(|id| validate_id(id).map(|()| format!("{label}:{id}")))
        .collect()
}

/// Removes the view's own notices `ids` from the system's notification
/// centre, delivered or still pending: a post the centre took is pending until
/// the centre moves it to its delivered list, and a removal of delivered
/// notices alone misses it then. External premise: the centre applies the
/// app's requests in the order it made them, so a removal made before a post
/// under the same id leaves that post shown.
#[tauri::command]
pub async fn desktop_withdraw_notifications(
    app: AppHandle,
    window: WebviewWindow,
    ids: Vec<String>,
) -> Result<(), String> {
    let identifiers: Vec<Retained<NSString>> = identifiers(window.label(), &ids)?
        .iter()
        .map(|identifier| NSString::from_str(identifier))
        .collect();
    let identifiers = NSArray::from_retained_slice(&identifiers);
    let center = center(&app).map_err(|error| error.to_string())?;
    center.removePendingNotificationRequestsWithIdentifiers(&identifiers);
    center.removeDeliveredNotificationsWithIdentifiers(&identifiers);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_the_native_authorization_state() {
        for (status, permission) in [
            (UNAuthorizationStatus::NotDetermined, Permission::Default),
            (UNAuthorizationStatus::Denied, Permission::Denied),
            (UNAuthorizationStatus::Authorized, Permission::Granted),
            (UNAuthorizationStatus::Provisional, Permission::Granted),
            (UNAuthorizationStatus::Ephemeral, Permission::Granted),
        ] {
            assert_eq!(Permission::from(status), permission);
        }
    }

    #[test]
    fn validates_notification_text_and_identifiers() {
        assert!(validate("Board: New task", Some("Ship it"), "a1-b2_c3").is_ok());
        assert!(validate("  ", None, "a").is_err());
        assert!(validate(&"t".repeat(257), None, "a").is_err());
        assert!(validate("t", Some(&"b".repeat(1025)), "a").is_err());
        assert!(validate("t", None, "").is_err());
        assert!(validate("t", None, "a:b").is_err());
        assert!(validate("t", None, &"a".repeat(65)).is_err());
    }

    #[test]
    fn withdraws_only_the_views_own_notices() {
        let ids = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect::<Vec<_>>();
        assert_eq!(
            identifiers("main", &ids(&["finished", "a1-b2_c3"])),
            Ok(vec![
                "main:finished".to_string(),
                "main:a1-b2_c3".to_string()
            ])
        );
        assert!(identifiers("main", &ids(&["gents-view-2:finished"])).is_err());
        assert!(identifiers("main", &ids(&["finished", ""])).is_err());
        let most = vec!["a".to_string(); WITHDRAWN_AT_ONCE];
        assert_eq!(identifiers("main", &most).map(|all| all.len()), Ok(64));
        let more = vec!["a".to_string(); WITHDRAWN_AT_ONCE + 1];
        assert!(identifiers("main", &more).is_err());
    }
}
