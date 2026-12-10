#[derive(Debug, PartialEq, Eq)]
pub(super) enum CloseAction {
    Close,
    Hide,
    CloseWithHiddenMain,
}

/// `page`: a plugin's own window. Closing one closes that window and nothing
/// else: it never takes the main view, hidden or not, and so never the app.
pub(super) fn close_action(
    mac: bool,
    main: bool,
    page: bool,
    runtime_active: bool,
    other_views: bool,
    main_hidden: bool,
) -> CloseAction {
    if page {
        return CloseAction::Close;
    }
    if !mac {
        return if main && runtime_active {
            CloseAction::Hide
        } else {
            CloseAction::Close
        };
    }
    if main && (runtime_active || other_views) {
        CloseAction::Hide
    } else if !main && !runtime_active && !other_views && main_hidden {
        CloseAction::CloseWithHiddenMain
    } else {
        CloseAction::Close
    }
}

/// Whether the Dock icon brings the main view back: when no window shows,
/// and when the person closed it while another window stays open, since
/// with the menu bar icon hidden the Dock is the only way back to it.
/// `main_closed`: hidden by a close, not a native tab that is not selected.
#[cfg(any(target_os = "macos", test))]
pub(super) fn reopen_shows_main(any_visible: bool, main_closed: bool) -> bool {
    !any_visible || main_closed
}

/// Whether the main view opens on launch. A launch the login entry made opens
/// none while the menu bar icon is sure to be there to open it.
pub(super) fn opens_window_at_login(launched_at_login: bool, icon_reachable: bool) -> bool {
    !launched_at_login || !icon_reachable
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_login_launch_opens_no_window_while_the_icon_can_open_it() {
        assert!(!opens_window_at_login(true, true));
        assert!(opens_window_at_login(true, false));
        /* a launch the person made always opens the window */
        assert!(opens_window_at_login(false, true));
        assert!(opens_window_at_login(false, false));
    }

    #[test]
    fn the_dock_icon_brings_a_closed_main_view_back_beside_other_windows() {
        assert!(reopen_shows_main(false, false));
        assert!(reopen_shows_main(false, true));
        assert!(reopen_shows_main(true, true));
        /* a main view in sight, or a tab beside one, keeps its focus */
        assert!(!reopen_shows_main(true, false));
    }

    #[test]
    fn off_macos_only_the_main_view_hides_for_a_running_runtime() {
        assert_eq!(
            close_action(false, true, false, true, true, false),
            CloseAction::Hide
        );
        assert_eq!(
            close_action(false, true, false, false, true, false),
            CloseAction::Close
        );
        assert_eq!(
            close_action(false, false, false, true, false, false),
            CloseAction::Close
        );
    }

    #[test]
    fn a_plugin_window_only_ever_closes_itself() {
        for mac in [true, false] {
            for runtime_active in [true, false] {
                for other_views in [true, false] {
                    for main_hidden in [true, false] {
                        assert_eq!(
                            close_action(
                                mac,
                                false,
                                true,
                                runtime_active,
                                other_views,
                                main_hidden
                            ),
                            CloseAction::Close
                        );
                    }
                }
            }
        }
        /* a view of the app, closed last beside a hidden main view, takes it */
        assert_eq!(
            close_action(true, false, false, false, false, true),
            CloseAction::CloseWithHiddenMain
        );
    }

    #[test]
    fn on_macos_main_hides_while_other_views_need_it() {
        assert_eq!(
            close_action(true, true, false, false, true, false),
            CloseAction::Hide
        );
        assert_eq!(
            close_action(true, false, false, false, false, true),
            CloseAction::CloseWithHiddenMain
        );
        assert_eq!(
            close_action(true, false, false, true, false, true),
            CloseAction::Close
        );
    }
}
