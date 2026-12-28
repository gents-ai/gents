//! Keeps this Mac from sleeping on its own while an agent on it works, when
//! the person chose that in Settings. The main view says when
//! (`hooks/keepAwake.ts`). The screen may still turn off, and closing the lid
//! or choosing Sleep still sleeps it. The system drops the hold with the
//! app's process.
use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2_foundation::{ns_string, NSActivityOptions, NSProcessInfo};

type Activity = Retained<ProtocolObject<dyn NSObjectProtocol>>;

thread_local! {
    // The command runs on the main thread, which alone holds the activity.
    static HELD: RefCell<Option<Activity>> = const { RefCell::new(None) };
}

fn hold(on: bool) {
    HELD.with_borrow_mut(|held| {
        if on == held.is_some() {
            return;
        }
        let process = NSProcessInfo::processInfo();
        match held.take() {
            // SAFETY: the activity came from `beginActivityWithOptions_reason`
            // and is ended once, being taken out of the cell.
            Some(activity) => unsafe { process.endActivity(&activity) },
            None => {
                *held = Some(process.beginActivityWithOptions_reason(
                    NSActivityOptions::IdleSystemSleepDisabled,
                    ns_string!("An agent is working"),
                ));
            }
        }
    });
}

// Synchronous, so it runs on the main thread.
#[tauri::command]
pub fn desktop_keep_awake(on: bool) {
    hold(on);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held() -> bool {
        HELD.with_borrow(Option::is_some)
    }

    #[test]
    fn one_hold_is_kept_however_often_it_is_asked_for() {
        hold(false);
        assert!(!held());
        hold(true);
        hold(true);
        assert!(held());
        hold(false);
        assert!(!held());
    }
}
