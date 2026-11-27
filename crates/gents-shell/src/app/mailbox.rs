use super::layers::LayerKind;
use super::work::item;
use super::{App, Pane};
use crate::layout::sessions_can_dock;
use crate::sample::{note, RowAction, SidebarRow, Tone};
use crate::source::MailboxEntry;

impl App {
    /// The Mailbox box's rows: each item's mark and title, and its day.
    pub fn mailbox_rows(&self) -> Vec<SidebarRow> {
        if self.mailbox.is_empty() {
            return vec![note(" nothing waiting", Tone::Label)];
        }
        let row = |(index, entry): (usize, &MailboxEntry)| {
            let prompt = &entry.prompt;
            let (mark, tone) = match prompt.kind.as_str() {
                "ask" | "gate" => ('!', Tone::Warn),
                _ => ('·', Tone::Plain),
            };
            let text = format!(" {mark} {}", prompt.title);
            SidebarRow {
                date: entry.day.label(),
                ..item(text, tone, RowAction::ShowItem(index))
            }
        };
        self.mailbox.iter().enumerate().map(row).collect()
    }

    /// The selection stays on its item while it is listed, else on the row now at its place.
    pub(super) fn set_mailbox(&mut self, entries: Vec<MailboxEntry>) {
        let selected = self.mailbox_sel.and_then(|row| self.mailbox.get(row));
        let selected = selected.map(|entry| entry.prompt.item.clone());
        self.mailbox = entries;
        let kept = self
            .mailbox
            .iter()
            .position(|entry| Some(&entry.prompt.item) == selected.as_ref());
        let last = self.mailbox.len().checked_sub(1);
        self.mailbox_sel =
            (self.mailbox_sel.zip(last)).map(|(row, last)| kept.unwrap_or(row.min(last)));
    }

    /// The left pane's Mailbox list takes the keys: docked where it docks, else as a layer.
    pub(super) fn focus_mailbox(&mut self) {
        self.layers.clear();
        if sessions_can_dock(self.size.0) {
            self.sessions_wanted = true;
            self.focus_pane(Pane::Sessions);
        } else {
            self.push_layer(LayerKind::Sessions);
        }
        if !self.mailbox.is_empty() {
            self.mailbox_sel = self.mailbox_sel.or(Some(0));
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::app::layers::LayerKind;
    use crate::app::{App, Pane};
    use crate::jump::Target;
    use crate::keys::KeySet::{Emacs, Regular, Vim};
    use crate::source::{Day, MailboxEntry, Prompt, Update};
    use crate::testing::{
        click_text, entry, find, kinds, press, screen, session_row, type_text, with_mailbox,
    };

    /// Vim's jump bar onto the Mailbox entry.
    fn jump_to_mailbox(app: &mut App) {
        press(app, "esc :");
        type_text(app, "mailbox");
        press(app, "enter");
    }

    #[test]
    fn the_mailbox_box_lists_each_item_under_the_sessions() {
        let long = MailboxEntry {
            prompt: Prompt {
                title: "a question long enough to run past the pane".to_string(),
                ..entry("i1", "ask").prompt
            },
            ..entry("i1", "ask")
        };
        let yesterday = MailboxEntry {
            day: Day::Yesterday,
            ..entry("i2", "finished")
        };
        let (app, _) = with_mailbox(Vim, (132, 36), vec![long, yesterday]);
        let s = screen(&app);
        assert_eq!(find(&s, "Mailbox (2)"), Some((31, 3)));
        assert_eq!(find(&s, "! a question").map(|(row, _)| row), Some(32));
        assert_eq!(
            find(&s, "today"),
            Some((32, 22)),
            "the day stays whole at the right edge"
        );
        assert!(!s[32].contains("past the pane"));
        assert_eq!(find(&s, "· i2 title").map(|(row, _)| row), Some(33));
        assert_eq!(find(&s, "yesterday"), Some((33, 18)));

        let s = screen(&with_mailbox(Vim, (132, 36), Vec::new()).0);
        assert_eq!(find(&s, " Mailbox "), Some((32, 2)));
        assert_eq!(find(&s, "nothing waiting").map(|(row, _)| row), Some(33));
    }

    #[test]
    fn the_session_keys_walk_on_into_the_mailbox_and_back() {
        for (set, focus, down, up) in [
            (Vim, "esc ctrl-w h", "j", "k"),
            (Regular, "ctrl-o", "down", "up"),
            (Emacs, "ctrl-x o", "ctrl-n", "ctrl-p"),
        ] {
            let entries = vec![entry("i1", "ask"), entry("i2", "ask")];
            let (mut app, _) = with_mailbox(set, (132, 36), entries);
            press(&mut app, focus);
            let last = session_row("pack review notes");
            app.sessions_sel = last;
            press(&mut app, down);
            assert_eq!(app.mailbox_sel, Some(0), "{set:?}");
            press(&mut app, &format!("{down} {down}"));
            assert_eq!(app.mailbox_sel, Some(1), "{set:?}: the last row holds");
            press(&mut app, &format!("{up} {up}"));
            assert_eq!((app.mailbox_sel, app.sessions_sel), (None, last), "{set:?}");
        }
        let (mut app, _) = with_mailbox(Vim, (132, 36), Vec::new());
        press(&mut app, "esc ctrl-w h");
        app.sessions_sel = session_row("pack review notes");
        press(&mut app, "j");
        assert_eq!(
            app.mailbox_sel, None,
            "an empty mailbox has no row to enter"
        );
    }

    #[test]
    fn the_jump_entry_focuses_the_mailbox_list() {
        let (mut app, _) = with_mailbox(Vim, (132, 36), vec![entry("i1", "ask")]);
        assert_eq!(
            crate::jump::items(&app, "mailbox")[0].target,
            Target::Mailbox
        );
        jump_to_mailbox(&mut app);
        assert!(app.layers.is_empty());
        assert_eq!((app.focus, app.mailbox_sel), (Pane::Sessions, Some(0)));

        let (mut app, _) = with_mailbox(Vim, (70, 24), vec![entry("i1", "ask")]);
        jump_to_mailbox(&mut app);
        assert_eq!(kinds(&app), [LayerKind::Sessions]);
        assert_eq!(app.mailbox_sel, Some(0));
    }

    #[test]
    fn a_long_list_keeps_its_selection_in_view() {
        let many = (1..=20).map(|n| entry(&format!("i{n}"), "ask")).collect();
        let (mut app, _) = with_mailbox(Vim, (132, 36), many);
        jump_to_mailbox(&mut app);
        press(&mut app, &"j ".repeat(19));
        assert_eq!(app.mailbox_sel, Some(19));
        let s = screen(&app);
        assert_eq!(find(&s, "! i20 title").map(|(row, _)| row), Some(33));
        assert_eq!(find(&s, "! i1 title"), None);
    }

    #[test]
    fn the_sessions_scroll_above_the_pinned_mailbox() {
        let many = (1..=8).map(|n| entry(&format!("i{n}"), "ask")).collect();
        let (mut app, _) = with_mailbox(Vim, (132, 20), many);
        app.sessions_sel = session_row("pack review notes");
        let s = screen(&app);
        assert_eq!(find(&s, "pack review notes").map(|(row, _)| row), Some(10));
        assert_eq!(find(&s, "+ New session"), None);
        click_text(&mut app, "pack review notes");
        assert_eq!(
            app.tabs[app.active].session.as_deref(),
            Some("pack review notes")
        );

        press(&mut app, "esc ctrl-w h G");
        assert_eq!(
            app.mailbox_sel,
            Some(7),
            "G goes to the pane's last row, the mailbox's"
        );
        press(&mut app, "g g");
        assert_eq!((app.mailbox_sel, app.sessions_sel), (None, 0));
        app.mailbox_sel = Some(0);
        press(&mut app, "/");
        type_text(&mut app, "weekly");
        press(&mut app, "enter");
        assert_eq!(
            (app.mailbox_sel, app.sessions_sel),
            (None, session_row("weekly")),
            "a found session leaves the mailbox"
        );
    }

    #[test]
    fn a_new_list_keeps_the_selected_item() {
        let entries = vec![entry("i1", "ask"), entry("i2", "ask")];
        let (mut app, _) = with_mailbox(Vim, (132, 36), entries);
        app.mailbox_sel = Some(1);
        app.apply(Update::Mailbox(vec![
            entry("i0", "ask"),
            entry("i1", "ask"),
            entry("i2", "ask"),
        ]));
        assert_eq!(app.mailbox_sel, Some(2));
        app.apply(Update::Mailbox(vec![entry("i1", "ask")]));
        assert_eq!(app.mailbox_sel, Some(0));
        app.apply(Update::Mailbox(Vec::new()));
        assert_eq!(app.mailbox_sel, None);
    }
}
