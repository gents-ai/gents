//! Keeps this Mac from sleeping on its own while an agent on it works, unless
//! the person turned that off in Settings. The main view says when
//! (`hooks/keepAwake.ts`). The screen may still turn off, and closing the lid
//! or choosing Sleep still sleeps it. The system drops the hold with the
//! app's process.
use std::sync::Mutex;

use objc2::rc::Retained;
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2_foundation::{ns_string, NSActivityOptions, NSProcessInfo};
use tauri::{AppHandle, Manager, Runtime, State};

#[derive(Default)]
struct Held(Option<Retained<ProtocolObject<dyn NSObjectProtocol>>>);
// SAFETY: the activity is opaque: it is only kept here and handed back to
// `endActivity`, which may be called from any thread.
unsafe impl Send for Held {}

/// The hold on the system, while there is one.
#[derive(Default)]
pub struct KeepAwake(Mutex<Held>);

impl KeepAwake {
    fn hold(&self, on: bool) {
        let mut held = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if on == held.0.is_some() {
            return;
        }
        let process = NSProcessInfo::processInfo();
        match held.0.take() {
            // SAFETY: the activity came from `beginActivityWithOptions_reason`
            // and is ended once, being taken out of its place.
            Some(activity) => unsafe { process.endActivity(&activity) },
            None => {
                held.0 = Some(process.beginActivityWithOptions_reason(
                    NSActivityOptions::IdleSystemSleepDisabled,
                    ns_string!("An agent is working"),
                ));
            }
        }
    }
}

/// Drops the hold when the main view is gone, since only it says when to.
pub fn let_go<R>(app: &AppHandle<R>)
where
    R: Runtime,
{
    if let Some(awake) = app.try_state::<KeepAwake>() {
        awake.hold(false);
    }
}

#[tauri::command]
pub fn desktop_keep_awake(awake: State<'_, KeepAwake>, on: bool) {
    awake.hold(on);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_hold_is_kept_however_often_it_is_asked_for() {
        let awake = KeepAwake::default();
        let held = || awake.0.lock().unwrap().0.is_some();
        awake.hold(false);
        assert!(!held());
        awake.hold(true);
        awake.hold(true);
        assert!(held());
        awake.hold(false);
        assert!(!held());
    }
}
