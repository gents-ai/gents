use super::layers::LayerKind;
use super::prompt::{item_key_row, prompt_rows, wrapped};
use super::work::item;
use super::{scrolled, App, By, Pane};
use crate::layout::{sessions_can_dock, sidebar_can_dock, sidebar_rows_area};
use crate::sample::{note, RowAction, SidebarRow, Tone, View};
use crate::source::MailboxEntry;

/// Where `item` is in `entries`.
fn position(entries: &[MailboxEntry], item: Option<&String>) -> Option<usize> {
    entries
        .iter()
        .position(|entry| Some(&entry.prompt.item) == item)
}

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

    /// The selection and the shown item each stay on their item while it is listed, else move to
    /// the item now at its place. An emptied mailbox puts back the view the first item replaced.
    pub(super) fn set_mailbox(&mut self, entries: Vec<MailboxEntry>) {
        let selected = self.mailbox_sel.and_then(|row| self.mailbox.get(row));
        let selected = selected.map(|entry| entry.prompt.item.clone());
        let shown_at = position(&self.mailbox, self.shown_item.as_ref());
        self.mailbox = entries;
        let last = self.mailbox.len().checked_sub(1);
        let kept = position(&self.mailbox, selected.as_ref());
        self.mailbox_sel =
            (self.mailbox_sel.zip(last)).map(|(row, last)| kept.unwrap_or(row.min(last)));
        let listed = position(&self.mailbox, self.shown_item.as_ref());
        if self.shown_item.is_none() || listed.is_some() {
            return;
        }
        let at = last.map(|last| shown_at.unwrap_or(0).min(last));
        self.shown_item = at.map(|at| self.mailbox[at].prompt.item.clone());
        self.item_scroll = 0;
        if self.shown_item.is_none() && self.view == View::Mailbox {
            self.set_view(self.before_item);
        }
    }

    /// The right pane shows the `index`th item and takes the keys where it docks; elsewhere it
    /// opens as a layer over any open.
    pub(super) fn show_item(&mut self, index: usize) {
        let Some(entry) = self.mailbox.get(index) else {
            return;
        };
        let shown = entry.prompt.item.clone();
        self.before_item = match self.view {
            View::Mailbox => self.before_item,
            View::Subagent => self.before_subagent.1,
            view => view,
        };
        self.shown_item = Some(shown);
        self.item_scroll = 0;
        self.mailbox_sel = Some(index);
        self.set_view(View::Mailbox);
        if sidebar_can_dock(self.size.0) {
            self.tabs[self.active].sidebar = true;
            self.focus_pane(Pane::Sidebar);
        } else {
            self.push_layer(LayerKind::Sidebar);
        }
    }

    /// The shown item, while the right pane shows the Mailbox view.
    pub fn shown_entry(&self) -> Option<&MailboxEntry> {
        let shown = self.view == View::Mailbox && self.right_pane_shown();
        let at = position(&self.mailbox, self.shown_item.as_ref()).filter(|_| shown)?;
        self.mailbox.get(at)
    }

    /// Who asked and where, then the item as a prompt shows it with the view's keys, wrapped to
    /// `width`. An agent or session the shell does not list shows as what the item names.
    pub fn item_rows(&self, entry: &MailboxEntry, width: u16) -> Vec<(String, Tone)> {
        let day = entry.day.label();
        let session = entry.opens.as_ref().and_then(|opens| {
            let listed = self
                .sessions
                .iter()
                .find(|session| session.id == opens.root);
            listed.map(|session| format!("{} · {day}", session.name))
        });
        let asker = self.agent_name(&entry.agent);
        let mut rows = vec![
            (format!("{} · {asker}", entry.prompt.kind), Tone::Label),
            (session.unwrap_or_else(|| day.to_string()), Tone::Label),
        ];
        let layer = self
            .layers
            .iter()
            .any(|layer| layer.kind == LayerKind::Sidebar);
        let keys = item_key_row(
            &entry.prompt,
            self.keymap.set(),
            layer,
            entry.opens.is_some(),
            self.mailbox.len() > 1,
        );
        rows.extend(prompt_rows(&entry.prompt, 0, keys));
        wrapped(rows, width)
    }

    /// The shown item moves `by` within the right pane's rows; `By::End` goes to either end.
    pub(super) fn scroll_item(&mut self, down: bool, by: By) {
        let Some(pane) = self.sidebar_pane() else {
            return;
        };
        let rows = self.visible_rows(Pane::Sidebar, sidebar_rows_area(pane, self.view));
        let Some(entry) = self.shown_entry() else {
            return;
        };
        let total = self.item_rows(entry, rows.width).len();
        self.item_scroll = scrolled(self.item_scroll, down, by, total, rows.height);
    }

    /// The right pane's shown item, or else its subagent, as `scroll_subagent` scrolls one.
    pub(super) fn scroll_sidebar(&mut self, up: bool, by: By) {
        match self.view {
            View::Mailbox => self.scroll_item(!up, by),
            _ => self.scroll_subagent(up, by),
        }
    }

    /// The left pane's Mailbox list takes the keys back, on the shown item's row.
    pub(super) fn back_to_mailbox(&mut self) {
        self.sessions_wanted = true;
        self.focus_pane(Pane::Sessions);
        self.mailbox_sel = position(&self.mailbox, self.shown_item.as_ref());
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
    use crate::app::prompt::item_key_row;
    use crate::app::transcript::Tab;
    use crate::app::{App, Pane};
    use crate::commands::Effect;
    use crate::jump::Target;
    use crate::keys::KeySet::{Emacs, Regular, Vim};
    use crate::sample::{Opens, RunState, Running, Tone, View};
    use crate::source::{Answer, Day, MailboxEntry, Prompt, Update};
    use crate::testing::{
        click_text, entry, find, kinds, press, right_pane, screen, session_row, type_text,
        with_mailbox,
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

    /// `q1`, a question with two options, free text and skip, which must be answered.
    fn choice() -> MailboxEntry {
        let asked = entry("q1", "ask");
        MailboxEntry {
            prompt: Prompt {
                summary: Some("Which channel ships?\nstable ships today".to_string()),
                answer: Answer::Choose {
                    options: vec!["stable".to_string(), "beta".to_string()],
                    free_text: true,
                    skip: true,
                },
                dismissable: false,
                ..asked.prompt
            },
            ..asked
        }
    }

    #[test]
    fn the_view_shows_the_item_in_full() {
        let (app, _) = with_mailbox(Vim, (132, 36), vec![choice(), entry("i2", "ask")]);
        let row = |text: &str, tone| (text.to_string(), tone);
        assert_eq!(
            app.item_rows(&choice(), 120),
            [
                row("ask · Engineer", Tone::Label),
                row("flaky recovery test · today", Tone::Label),
                row("! q1 title", Tone::Warn),
                row("  Which channel ships?", Tone::Label),
                row("  stable ships today", Tone::Label),
                row("  1 stable", Tone::Plain),
                row("  2 beta", Tone::Plain),
                row(
                    "  type 1-2, or your own words, or skip, enter sends   o open session   ]/[ next/previous",
                    Tone::Label
                ),
            ]
        );
        let unknown = MailboxEntry {
            agent: "did:key:zR".to_string(),
            opens: None,
            ..entry("i3", "finished")
        };
        assert_eq!(
            app.item_rows(&unknown, 120)[..2],
            [
                row("finished · did:key:zR", Tone::Label),
                row("today", Tone::Label)
            ]
        );
    }

    #[test]
    fn the_key_row_says_which_keys_apply() {
        let ack = entry("a1", "finished").prompt;
        assert_eq!(
            item_key_row(&ack, Vim, false, true, true),
            "  y ok   n dismiss   o open session   ]/[ next/previous"
        );
        assert_eq!(
            item_key_row(&ack, Vim, false, false, false),
            "  y ok   n dismiss"
        );
        assert_eq!(
            item_key_row(&ack, Regular, false, true, true),
            "  enter ok   /dismiss   /open"
        );
        assert_eq!(
            item_key_row(&ack, Emacs, false, false, true),
            "  enter ok   /dismiss"
        );
        assert_eq!(
            item_key_row(&ack, Vim, true, true, true),
            "  enter ok   d dismiss   o open session"
        );
        let reply = Prompt {
            answer: Answer::Reply,
            ..ack
        };
        assert_eq!(
            item_key_row(&reply, Regular, true, true, false),
            "  too narrow to answer here   o open session"
        );
    }

    #[test]
    fn enter_on_a_row_shows_its_item_and_gives_the_pane_the_keys() {
        let entries = vec![entry("i1", "ask"), entry("i2", "ask")];
        let (mut app, _) = with_mailbox(Vim, (132, 36), entries);
        jump_to_mailbox(&mut app);
        press(&mut app, "j enter");
        assert_eq!(
            (app.view, app.focus, app.tabs[0].sidebar),
            (View::Mailbox, Pane::Sidebar, true)
        );
        let pane = right_pane(&app);
        assert!(
            find(&pane, " Mailbox ").is_some() && find(&pane, "! i2 title").is_some(),
            "{pane:#?}"
        );
    }

    #[test]
    fn esc_goes_back_to_the_list_and_the_pane_keeps_the_item() {
        let entries = vec![entry("i1", "ask"), entry("i2", "ask")];
        let (mut app, _) = with_mailbox(Vim, (132, 36), entries);
        jump_to_mailbox(&mut app);
        press(&mut app, "j enter esc");
        assert_eq!((app.focus, app.mailbox_sel), (Pane::Sessions, Some(1)));
        press(&mut app, "k");
        assert!(
            find(&right_pane(&app), "! i2 title").is_some(),
            "moving the selection keeps the shown item"
        );
        press(&mut app, "esc");
        assert_eq!((app.focus, app.view), (Pane::Sessions, View::Mailbox));
    }

    #[test]
    fn the_view_follows_the_list() {
        let entries = vec![entry("i1", "ask"), entry("i2", "ask"), entry("i3", "ask")];
        let (mut app, _) = with_mailbox(Vim, (132, 36), entries);
        jump_to_mailbox(&mut app);
        press(&mut app, "j enter");
        app.apply(Update::Mailbox(vec![
            entry("i1", "ask"),
            entry("i3", "ask"),
        ]));
        assert_eq!(
            app.shown_item.as_deref(),
            Some("i3"),
            "the item now at its place"
        );
        app.apply(Update::Mailbox(vec![entry("i1", "ask")]));
        assert_eq!(app.shown_item.as_deref(), Some("i1"));
        app.apply(Update::Mailbox(Vec::new()));
        assert_eq!((app.view, app.shown_item.as_deref()), (View::Diff, None));
    }

    #[test]
    fn a_long_item_scrolls() {
        let lines: Vec<String> = (0..60).map(|n| format!("line {n}")).collect();
        let asked = entry("i1", "ask");
        let long = MailboxEntry {
            prompt: Prompt {
                summary: Some(lines.join("\n")),
                ..asked.prompt.clone()
            },
            ..asked
        };
        let (mut app, _) = with_mailbox(Vim, (132, 36), vec![long]);
        jump_to_mailbox(&mut app);
        press(&mut app, "enter");
        let shows = |app: &App, text| find(&right_pane(app), text).is_some();
        assert!(shows(&app, "ask · Engineer") && !shows(&app, "line 59"));
        press(&mut app, "j");
        assert!(!shows(&app, "ask · Engineer"), "one row down");
        press(&mut app, "G");
        assert!(shows(&app, "line 59"));
        press(&mut app, "g g");
        assert!(shows(&app, "ask · Engineer"));
    }

    #[test]
    fn a_click_on_a_scrolled_mailbox_row_shows_that_item() {
        let many = (1..=20).map(|n| entry(&format!("i{n}"), "ask")).collect();
        let (mut app, _) = with_mailbox(Vim, (132, 36), many);
        jump_to_mailbox(&mut app);
        press(&mut app, &"j ".repeat(19));
        click_text(&mut app, "! i12 title");
        assert_eq!(
            (app.mailbox_sel, app.shown_item.as_deref()),
            (Some(11), Some("i12"))
        );
    }

    #[test]
    fn an_emptied_mailbox_puts_back_the_view_a_subagent_replaced() {
        let (mut app, _intents) = with_mailbox(Vim, (132, 36), vec![entry("i1", "ask")]);
        app.tabs[0].session = Some("s1".to_string());
        let researcher = Running {
            name: "researcher".to_string(),
            job: "researcher job".to_string(),
            status: "working".to_string(),
            state: RunState::Working,
            opens: Opens::Agent("c1".to_string()),
        };
        app.apply(Update::Running {
            session: "s1".to_string(),
            rows: vec![researcher],
        });
        app.run_effect(Effect::ShowSidebar(View::Workflows));
        press(&mut app, "up enter");
        assert_eq!(app.view, View::Subagent);
        press(&mut app, ":");
        type_text(&mut app, "mailbox");
        press(&mut app, "enter enter");
        assert_eq!(app.view, View::Mailbox);

        app.apply(Update::Mailbox(Vec::new()));
        assert_eq!(app.view, View::Workflows);
        assert!(find(&right_pane(&app), " Workflows ").is_some());
    }

    #[test]
    fn another_tab_keeps_the_view() {
        let (mut app, _) = with_mailbox(Vim, (132, 36), vec![entry("i1", "ask")]);
        jump_to_mailbox(&mut app);
        press(&mut app, "enter");
        let mut other = Tab::new_session();
        other.sidebar = true;
        app.push_tab(other);
        press(&mut app, "g t");
        assert!(find(&right_pane(&app), "! i1 title").is_some());
    }
}
