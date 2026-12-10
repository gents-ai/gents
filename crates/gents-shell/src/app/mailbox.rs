use super::layers::LayerKind;
use ratatui::layout::Rect;
use ratatui::text::Span;

use super::picks::{note_row, pick_rows, pickable};
use super::prompt::{asked_rows, item_key_row, prompt_rows, typed, wrapped};
use super::transcript::clip;
use super::work::item;
use super::{scrolled, stepped, App, By, Pane};
use crate::draw::sessions::mailbox_lines;
use crate::layout::{left_boxes, sessions_can_dock, sidebar_can_dock, sidebar_rows_area};
use crate::sample::{note, RowAction, SidebarRow, Tone, View};
use crate::source::{Answer, MailboxEntry};

/// Where `item` is in `entries`.
fn position(entries: &[MailboxEntry], item: Option<&String>) -> Option<usize> {
    entries
        .iter()
        .position(|entry| Some(&entry.prompt.item) == item)
}

impl App {
    /// The left pane's Sessions box and the Mailbox box under it, a row for each line its rows
    /// wrap to inside its borders.
    pub fn left_boxes(&self, pane: Rect) -> (Rect, Rect) {
        let lines = mailbox_lines(&self.mailbox_rows(), pane.width.saturating_sub(2));
        left_boxes(pane, lines.len())
    }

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
        self.release_emptied_boxes();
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
        self.clear_picks();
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
        let replaced = match self.view {
            View::Subagent => self.before_subagent.1,
            view => view,
        };
        if replaced != View::Mailbox {
            self.before_item = replaced;
        }
        if self.shown_item.as_ref() != Some(&shown) {
            self.clear_picks();
        }
        self.shown_item = Some(shown);
        self.item_scroll = 0;
        self.mailbox_sel = Some(index);
        self.set_view(View::Mailbox);
        self.open_sidebar();
        if sidebar_can_dock(self.size.0) {
            self.focus_pane(Pane::Sidebar);
        }
    }

    /// The shown item, while the right pane shows the Mailbox view.
    pub fn shown_entry(&self) -> Option<&MailboxEntry> {
        let shown = self.view == View::Mailbox && self.right_pane_shown();
        let at = position(&self.mailbox, self.shown_item.as_ref()).filter(|_| shown)?;
        self.mailbox.get(at)
    }

    /// `item_lines` wrapped to `width`.
    pub fn item_rows(&self, entry: &MailboxEntry, width: u16) -> Vec<(String, Tone)> {
        let shown = wrapped(self.item_lines(entry), width).into_iter();
        shown.map(|(row, tone, _)| (row, tone)).collect()
    }

    /// Who asked and where, then the item as a prompt shows it, a question's options as the
    /// list, with the view's keys. An agent or session the shell does not list shows as what
    /// the item names.
    pub(super) fn item_lines(&self, entry: &MailboxEntry) -> Vec<(String, Tone)> {
        let day = entry.day.label();
        let session = entry.opens.as_ref().map(|opens| {
            let listed = self
                .sessions
                .iter()
                .find(|session| session.id == opens.root);
            let name = listed.map_or(&opens.root, |session| &session.name);
            format!("{name} · {day}")
        });
        let asker = self.agent_name(&entry.agent);
        let mut rows = vec![
            (format!("{} · {asker}", entry.prompt.kind), Tone::Label),
            (session.unwrap_or_else(|| day.to_string()), Tone::Label),
        ];
        let keys = item_key_row(
            &entry.prompt,
            self.keymap.set(),
            self.sidebar_layer_open(),
            entry.opens.is_some(),
            self.mailbox.len() > 1,
        );
        if pickable(&entry.prompt) {
            rows.extend(asked_rows(&entry.prompt));
            let ticks = &self.item_ticks;
            let bound = self.box_answers_shown();
            rows.extend(pick_rows(&entry.prompt, self.item_cursor, ticks, bound));
            rows.push((keys, Tone::Label));
        } else {
            rows.extend(prompt_rows(&entry.prompt, 0, keys));
        }
        rows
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

    /// The next or previous item shows, stopping at either end.
    pub(super) fn step_item(&mut self, forward: bool) {
        if let Some(at) = position(&self.mailbox, self.shown_item.as_ref()) {
            self.show_item(stepped(at, forward, self.mailbox.len() - 1));
        }
    }

    /// Whether the shown item's view has the keys.
    pub(super) fn item_has_keys(&self) -> bool {
        self.sidebar_has_keys() && self.shown_entry().is_some()
    }

    /// Whether the keys start an answer: the shown item's view has them, and it takes typed text.
    pub(super) fn item_takes_text(&self) -> bool {
        self.item_has_keys() && self.shown_entry().is_some_and(|entry| typed(&entry.prompt))
    }

    /// The item the keys answer: the shown one while its view has them, else the one the box
    /// answers while the box has them.
    pub(super) fn keyed_entry(&self) -> Option<&MailboxEntry> {
        let shown = self.shown_entry().filter(|_| self.item_has_keys());
        shown.or_else(|| self.bound_entry().filter(|_| self.box_has_keys()))
    }

    /// The item the active tab's box answers, while it is listed.
    pub(super) fn bound_entry(&self) -> Option<&MailboxEntry> {
        let (item, _) = self.tabs[self.active].answering.as_ref()?;
        let at = position(&self.mailbox, Some(item))?;
        self.mailbox.get(at)
    }

    /// A box whose item is no longer listed holds its text until esc, or until it is emptied.
    pub(super) fn release_emptied_boxes(&mut self) {
        let mailbox = &self.mailbox;
        let gone = |(item, _): &mut (String, String)| position(mailbox, Some(item)).is_none();
        for tab in self.tabs.iter_mut().filter(|tab| tab.input.is_empty()) {
            tab.answering.take_if(gone);
        }
    }

    /// Whether the box has the keys and answers an item, listed or no longer.
    pub(super) fn box_is_held(&self) -> bool {
        self.box_has_keys() && self.tabs[self.active].answering.is_some()
    }

    /// What the box says while it answers an item, with the options its answer carries and the
    /// title shortened to fit `room`, or while it holds text for an item no longer listed.
    pub fn answering(&self, room: usize) -> Option<String> {
        let (_, title) = self.tabs[self.active].answering.as_ref()?;
        let Some(entry) = self.bound_entry() else {
            let out = "\" is no longer waiting · esc to message the agent";
            let title = clip(title, room.saturating_sub(1 + Span::raw(out).width()));
            return Some(format!("\"{title}{out}"));
        };
        let options = match &entry.prompt.answer {
            Answer::Choose { options, .. } => options.as_slice(),
            _ => &[],
        };
        let ticks = self.bound_ticks().iter();
        let ticked: Vec<&str> = ticks
            .filter_map(|at| options.get(*at))
            .map(String::as_str)
            .collect();
        let ticked = match ticked.is_empty() {
            true => String::new(),
            false => format!(" · {}", ticked.join(", ")),
        };
        let fixed = Span::raw(ticked.as_str()).width() + "answering \"\"".len();
        let title = clip(title, room.saturating_sub(fixed));
        Some(format!("answering \"{title}\"{ticked}"))
    }

    /// The box answers the shown item, and takes the keys; text it holds for another item stays
    /// that item's.
    pub(super) fn start_answer(&mut self) {
        let tab = &self.tabs[self.active];
        let held = tab.answering.as_ref().filter(|_| !tab.input.is_empty());
        let shown = self.shown_entry().map(|entry| &entry.prompt);
        let elsewhere = held
            .zip(shown)
            .filter(|((item, _), prompt)| *item != prompt.item);
        if let Some(((_, title), prompt)) = elsewhere {
            let to = &prompt.title;
            let notice =
                format!("the box answers \"{title}\": empty it and esc to answer \"{to}\"");
            self.notice = Some(notice);
            return self.enter_input();
        }
        let note = shown.and_then(note_row);
        self.tabs[self.active].answering =
            shown.map(|prompt| (prompt.item.clone(), prompt.title.clone()));
        self.item_cursor = note.unwrap_or(self.item_cursor);
        self.enter_input();
    }

    /// The session an item was asked in, as the session list opens it, and the subagent that
    /// asked it beside: the item the keys answer, else the shown one.
    pub(super) fn open_item_session(&mut self) {
        let Some(entry) = self.keyed_entry().or_else(|| self.shown_entry()) else {
            self.notice = Some("nothing to open".to_string());
            return;
        };
        let Some(opens) = entry.opens.clone() else {
            self.notice = Some("this item has no session to open".to_string());
            return;
        };
        let asker = self.agent_name(&entry.agent);
        let listed = self
            .sessions
            .iter()
            .find(|session| session.id == opens.root);
        let (name, agent) = listed.map_or((None, opens.agent), |session| {
            (Some(session.tab.clone()), session.agent.clone())
        });
        self.open_tab_on(opens.root, name, agent);
        if let Some(child) = opens.child {
            self.open_subagent(child, asker);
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
    use std::sync::mpsc::Receiver;

    use ratatui::crossterm::event::Event;

    use crate::app::layers::LayerKind;
    use crate::app::prompt::item_key_row;
    use crate::app::transcript::Tab;
    use crate::app::{App, Mode, Pane};
    use crate::commands::Effect;
    use crate::jump::Target;
    use crate::keys::KeySet::{self, Emacs, Regular, Vim};
    use crate::sample::{Opens, RunState, Running, Tone, View};
    use crate::source::{Answer, Context, Day, Intent, ItemSession, MailboxEntry, Prompt, Update};
    use crate::testing::{
        click_text, drain, entry, find, kinds, press, request_of, right_pane, screen, sent,
        session_row, type_text, with_mailbox,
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
        assert_eq!(find(&s, "Mailbox (2)"), Some((29, 3)));
        assert_eq!(find(&s, "! a question").map(|(row, _)| row), Some(30));
        assert_eq!(
            find(&s, "today"),
            Some((30, 22)),
            "the day stays whole at the right edge"
        );
        assert!(!s[30].contains("past the pane"));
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
            (Regular, "alt-o", "down", "up"),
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
    fn the_mailbox_key_opens_the_first_question() {
        for (set, open) in [(Regular, "ctrl-y"), (Vim, "esc g m"), (Emacs, "ctrl-x m")] {
            for size in [(45, 21), (132, 36)] {
                let entries = vec![entry("i1", "ask"), entry("i2", "ask")];
                let (mut app, _) = with_mailbox(set, size, entries);
                press(&mut app, open);
                assert_eq!(app.mailbox_sel, Some(0), "{set:?} {size:?}");
                press(&mut app, "enter");
                assert_eq!(app.shown_item.as_deref(), Some("i1"), "{set:?} {size:?}");
            }
        }
    }

    #[test]
    fn the_jump_entry_focuses_the_mailbox_list() {
        let (mut app, _) = with_mailbox(Vim, (132, 36), vec![entry("i1", "ask")]);
        assert_eq!(
            crate::jump::items(&app, None, "mailbox")[0].target,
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
                    multi_select: false,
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
                row("", Tone::Plain),
                row("▸ stable", Tone::Accent),
                row("  beta", Tone::Plain),
                row("  ✎ Something else", Tone::Plain),
                row("", Tone::Plain),
                row(
                    "  j/k move · enter sends   i to type your own words or skip   o open session   ]/[ next/previous",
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
        let unlisted = ItemSession {
            root: "gone".to_string(),
            agent: "Engineer".to_string(),
            child: None,
        };
        let unlisted = MailboxEntry {
            opens: Some(unlisted),
            ..entry("i4", "finished")
        };
        assert_eq!(
            app.item_rows(&unlisted, 120)[1],
            row("gone · today", Tone::Label),
            "a session the shell does not list shows as the item names it"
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
        assert_eq!(
            item_key_row(&reply, Vim, false, true, false),
            "  i to type a reply, enter sends   n dismiss   o open session"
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

    /// `with_mailbox` with the first entry shown and nothing sent yet.
    fn shown(set: KeySet, entries: Vec<MailboxEntry>) -> (App, Receiver<Intent>) {
        let (mut app, intended) = with_mailbox(set, (132, 36), entries);
        app.show_item(0);
        drain(&intended);
        (app, intended)
    }

    /// `id`, a question answered in words, which may be dismissed.
    fn asking(id: &str) -> MailboxEntry {
        let asked = entry(id, "ask");
        MailboxEntry {
            prompt: Prompt {
                answer: Answer::Reply,
                ..asked.prompt.clone()
            },
            ..asked
        }
    }

    /// The doc id of the item the first tab's box answers.
    fn bound(app: &App) -> Option<&str> {
        let answering = app.tabs[0].answering.as_ref();
        answering.map(|(item, _)| item.as_str())
    }

    fn open(session: &str, agent: &str) -> Intent {
        Intent::Open {
            session: session.to_string(),
            agent: agent.to_string(),
        }
    }

    #[test]
    fn the_view_acknowledges_copies_and_dismisses_per_key_set() {
        let dismissed = || {
            vec![Intent::Dismiss {
                item: "a1".to_string(),
            }]
        };
        for (set, keys) in [
            (Vim, "y"),
            (Vim, "enter"),
            (Vim, "n"),
            (Vim, "d"),
            (Regular, "enter"),
            (Emacs, "enter"),
        ] {
            let (mut app, intended) = shown(set, vec![entry("a1", "finished")]);
            press(&mut app, keys);
            assert_eq!(sent(&intended), dismissed(), "{set:?} {keys}");
        }
        for set in [Regular, Emacs] {
            let (mut app, intended) = shown(set, vec![entry("a1", "finished")]);
            type_text(&mut app, "/dismiss");
            press(&mut app, "enter");
            assert_eq!(sent(&intended), dismissed(), "{set:?}");
        }
        let asked = entry("d1", "ask");
        let document = MailboxEntry {
            prompt: Prompt {
                answer: Answer::Document {
                    collection: "Review".to_string(),
                    key: "key:1".to_string(),
                },
                ..asked.prompt.clone()
            },
            ..asked
        };
        for (set, keys) in [(Vim, "y"), (Regular, "enter")] {
            let (mut app, intended) = shown(set, vec![document.clone()]);
            press(&mut app, keys);
            assert_eq!(app.take_clipboard().as_deref(), Some("key:1"), "{set:?}");
            assert!(sent(&intended).is_empty());
        }
        let (mut app, intended) = shown(Vim, vec![choice()]);
        press(&mut app, "d");
        assert_eq!(
            app.notice.as_deref(),
            Some("this question needs an answer; it cannot be dismissed")
        );
        assert!(sent(&intended).is_empty());
    }

    #[test]
    fn o_and_open_open_the_items_session() {
        let (mut app, intended) = shown(Vim, vec![entry("i1", "ask")]);
        press(&mut app, "o");
        assert_eq!(
            app.tabs[app.active].session.as_deref(),
            Some("flaky recovery test")
        );
        assert_eq!(sent(&intended), [open("flaky recovery test", "Reviewer")]);

        let (mut app, intended) = shown(Regular, vec![entry("i1", "ask")]);
        type_text(&mut app, "/open");
        press(&mut app, "enter");
        assert_eq!(sent(&intended), [open("flaky recovery test", "Reviewer")]);

        let unlisted = ItemSession {
            root: "gone".to_string(),
            agent: "Engineer".to_string(),
            child: None,
        };
        let (mut app, intended) = shown(
            Vim,
            vec![MailboxEntry {
                opens: Some(unlisted),
                ..entry("i1", "ask")
            }],
        );
        press(&mut app, "o");
        let tab = &app.tabs[app.active];
        assert_eq!(
            (tab.session.as_deref(), tab.agent_id.as_str()),
            (Some("gone"), "Engineer")
        );
        assert_eq!(sent(&intended), [open("gone", "Engineer")]);

        let asked = entry("i1", "ask");
        let child = ItemSession {
            child: Some("c1".to_string()),
            ..asked.opens.clone().unwrap()
        };
        let (mut app, intended) = shown(
            Vim,
            vec![MailboxEntry {
                agent: "Researcher".to_string(),
                opens: Some(child),
                ..asked
            }],
        );
        press(&mut app, "o");
        assert_eq!(
            app.tabs[app.active].session.as_deref(),
            Some("flaky recovery test")
        );
        assert_eq!(app.view, View::Subagent);
        assert_eq!(
            app.subagent
                .as_ref()
                .and_then(|shown| shown.session.as_deref()),
            Some("c1")
        );
        assert_eq!(
            sent(&intended),
            [
                open("flaky recovery test", "Reviewer"),
                open("c1", "Reviewer")
            ]
        );

        let (mut app, intended) = shown(
            Vim,
            vec![MailboxEntry {
                opens: None,
                ..entry("i1", "finished")
            }],
        );
        press(&mut app, "o");
        assert_eq!(
            app.notice.as_deref(),
            Some("this item has no session to open")
        );
        assert!(sent(&intended).is_empty());
    }

    #[test]
    fn back_from_a_subagent_shows_the_mailbox_as_it_is_now() {
        let asked = entry("i1", "ask");
        let child = ItemSession {
            child: Some("c1".to_string()),
            ..asked.opens.clone().unwrap()
        };
        let child = MailboxEntry {
            opens: Some(child),
            ..asked
        };
        let (mut app, _intended) = shown(Vim, vec![child.clone(), entry("i2", "ask")]);
        press(&mut app, "o");
        app.apply(Update::Mailbox(vec![entry("i2", "ask")]));
        press(&mut app, "esc");
        assert_eq!(
            (app.view, app.shown_item.as_deref()),
            (View::Mailbox, Some("i2"))
        );

        let (mut app, _intended) = shown(Vim, vec![child]);
        press(&mut app, "o");
        app.apply(Update::Mailbox(Vec::new()));
        press(&mut app, "esc");
        assert_eq!(app.view, View::Diff, "never an empty Mailbox view");
    }

    #[test]
    fn an_item_shown_over_its_own_subagent_falls_back_past_the_mailbox() {
        let asked = entry("i1", "ask");
        let child = ItemSession {
            child: Some("c1".to_string()),
            ..asked.opens.clone().unwrap()
        };
        let child = MailboxEntry {
            opens: Some(child),
            ..asked
        };
        let (mut app, _intended) = shown(Vim, vec![child, entry("i2", "ask")]);
        press(&mut app, "o");
        assert_eq!(app.view, View::Subagent);
        app.show_item(1);
        app.apply(Update::Mailbox(Vec::new()));
        assert_eq!(app.view, View::Diff, "never an empty Mailbox view");
    }

    #[test]
    fn brackets_step_through_the_items_in_vim() {
        let (mut app, _) = shown(
            Vim,
            vec![entry("i1", "ask"), entry("i2", "ask"), entry("i3", "ask")],
        );
        press(&mut app, "]");
        assert_eq!(app.shown_item.as_deref(), Some("i2"));
        press(&mut app, "] ]");
        assert_eq!(app.shown_item.as_deref(), Some("i3"));
        press(&mut app, "[");
        assert_eq!(app.shown_item.as_deref(), Some("i2"));
        assert!(
            app.tabs[0].sidebar && app.sessions_wanted,
            "the brackets step instead of toggling the panes"
        );
        press(&mut app, "ctrl-w [");
        assert_eq!(app.shown_item.as_deref(), Some("i2"));
        assert!(!app.sessions_wanted, "ctrl-w [ still hides the sessions");
        press(&mut app, "ctrl-w ]");
        assert!(!app.tabs[0].sidebar, "ctrl-w ] still hides the pane");
        let (mut app, _) = shown(Regular, vec![entry("i1", "ask"), entry("i2", "ask")]);
        press(&mut app, "ctrl-r");
        assert!(!app.tabs[0].sidebar, "ctrl-r still hides the pane");
    }

    #[test]
    fn starting_an_answer_binds_the_box_to_the_item() {
        let reply = |text: &str| Intent::Reply {
            item: "q1".to_string(),
            text: text.to_string(),
            picks: Vec::new(),
        };
        for (set, start) in [
            (Vim, "i"),
            (Vim, "enter"),
            (Vim, "y"),
            (Regular, "enter"),
            (Emacs, ""),
        ] {
            let (mut app, intended) = shown(set, vec![asking("q1")]);
            press(&mut app, start);
            type_text(&mut app, "ship it");
            assert!(
                find(&screen(&app), "answering \"q1 title\"").is_some(),
                "{set:?} {start}: over the text"
            );
            press(&mut app, "enter");
            assert_eq!(sent(&intended), [reply("ship it")], "{set:?} {start}");
            assert_eq!(app.tabs[0].answering, None, "{set:?}: sending ends it");
        }
        let (mut app, intended) = shown(Vim, vec![choice()]);
        press(&mut app, "2");
        assert!(find(&screen(&app), "answering \"q1 title\"").is_some());
        press(&mut app, "enter");
        assert_eq!(
            sent(&intended),
            [reply("2")],
            "a typed character starts the answer"
        );
    }

    /// Answering a question whose title outruns the box, with an amber context told.
    #[test]
    fn an_answering_title_stops_short_of_the_context() {
        for (size, shown_label) in [
            (None, "~118k / 200k · compacts at 150k"),
            (Some((40, 16)), "~118k / 200k ─╮"),
        ] {
            let long = MailboxEntry {
                prompt: Prompt {
                    title: "a question whose title runs on well past the box's edge".to_string(),
                    ..asking("q1").prompt
                },
                ..asking("q1")
            };
            let (mut app, _) = shown(Vim, vec![long]);
            press(&mut app, "i");
            type_text(&mut app, "yes");
            app.tabs[0].context = Some(Context {
                used: 118_402,
                window: 200_000,
                threshold: 150_000,
            });
            if let Some((width, height)) = size {
                app.handle(Event::Resize(width, height));
            }
            let s = screen(&app);
            let (y, label) = find(&s, shown_label).expect("the label");
            let row: Vec<char> = s[usize::from(y)].chars().collect();
            let start =
                find(&s[usize::from(y)..=usize::from(y)], "answering \"").expect("the title");
            assert!(start.1 < label);
            let title: String = row[usize::from(start.1)..usize::from(label)]
                .iter()
                .collect();
            assert!(title.contains('…'), "{title}");
            let end = title.trim_end().chars().count() as u16 + start.1 - 1;
            assert!(
                end + 2 < label,
                "{title:?} ends a cell before the label's space"
            );
        }
    }

    #[test]
    fn esc_ends_the_binding_and_keeps_the_text() {
        let send = |app: &App, text: &str, request: String| Intent::Send {
            tab: app.tabs[0].id,
            session: None,
            agent: "Engineer".to_string(),
            text: text.to_string(),
            request,
        };
        let (mut app, intended) = shown(Regular, vec![asking("q1")]);
        type_text(&mut app, "draft");
        press(&mut app, "esc");
        assert_eq!(
            (bound(&app), app.tabs[0].input.text().as_str()),
            (None, "draft")
        );
        assert!(find(&screen(&app), "answering").is_none());
        press(&mut app, "enter");
        let sends = sent(&intended);
        assert_eq!(sends, [send(&app, "draft", request_of(&sends))]);

        let (mut app, intended) = shown(Vim, vec![asking("q1")]);
        press(&mut app, "i");
        type_text(&mut app, "later");
        app.apply(Update::Mailbox(Vec::new()));
        assert_eq!(
            bound(&app),
            Some("q1"),
            "the item left, the box holds its text"
        );
        press(&mut app, "esc");
        assert_eq!(bound(&app), None);
        press(&mut app, "i enter");
        let sends = sent(&intended);
        assert_eq!(sends, [send(&app, "later", request_of(&sends))]);
    }

    #[test]
    fn a_gone_item_holds_the_box_until_esc_or_it_is_emptied() {
        let (mut app, intended) = shown(Regular, vec![asking("q1")]);
        app.tabs[0].session = Some("s1".to_string());
        app.apply(Update::Prompts {
            session: "s1".to_string(),
            prompts: vec![asking("p1").prompt],
        });
        type_text(&mut app, "yes, delete the old branches");
        app.apply(Update::Mailbox(Vec::new()));
        let gone = "\"q1 title\" is no longer waiting · esc to message the agent";
        assert!(
            find(&screen(&app), "\"q1 title\" is no longer waiting").is_some(),
            "{:#?}",
            screen(&app)
        );
        press(&mut app, "enter");
        assert!(
            sent(&intended).is_empty(),
            "neither a turn nor the tab's own question"
        );
        assert_eq!(app.notice.as_deref(), Some(gone));
        assert_eq!(app.tabs[0].input.text(), "yes, delete the old branches");
        press(&mut app, "ctrl-u");
        assert_eq!(bound(&app), None, "an emptied box lets go");
    }

    #[test]
    fn a_bound_box_never_sends_a_turn() {
        let (mut app, intended) = shown(Regular, vec![asking("q1")]);
        type_text(&mut app, "/goal ship");
        press(&mut app, "enter");
        assert!(sent(&intended).is_empty());
        assert_eq!(
            app.notice.as_deref(),
            Some("the box answers \"q1 title\": esc to message the agent")
        );
        assert_eq!(app.tabs[0].input.text(), "/goal ship");
    }

    #[test]
    fn text_already_in_the_box_is_part_of_the_answer() {
        let (mut app, intended) = with_mailbox(Vim, (132, 36), vec![asking("q1")]);
        type_text(&mut app, "draft");
        press(&mut app, "esc");
        app.show_item(0);
        press(&mut app, "i");
        type_text(&mut app, " more");
        press(&mut app, "enter");
        assert_eq!(
            sent(&intended),
            [Intent::Reply {
                item: "q1".to_string(),
                text: "draft more".to_string(),
                picks: Vec::new(),
            }]
        );
    }

    #[test]
    fn an_unbound_box_messages_the_agent_while_an_item_shows() {
        let (mut app, intended) = shown(Vim, vec![asking("q1")]);
        press(&mut app, "h i");
        type_text(&mut app, "hi");
        press(&mut app, "enter");
        let sends = sent(&intended);
        let hi = Intent::Send {
            tab: app.tabs[0].id,
            session: None,
            agent: "Engineer".to_string(),
            text: "hi".to_string(),
            request: request_of(&sends),
        };
        assert_eq!(sends, [hi]);
    }

    #[test]
    fn a_layer_answers_with_the_keys_its_row_draws() {
        for (set, down) in [(Regular, "down"), (Vim, "j"), (Emacs, "ctrl-n")] {
            let (mut app, intended) =
                with_mailbox(set, (104, 30), vec![entry("a1", "finished"), asking("q1")]);
            app.focus_mailbox();
            press(&mut app, "enter");
            assert_eq!(
                (kinds(&app), app.focus),
                (vec![LayerKind::Sidebar], Pane::Sessions),
                "{set:?}"
            );
            assert!(
                find(&screen(&app), "enter ok   d dismiss").is_some(),
                "{set:?}"
            );
            press(&mut app, "d");
            assert_eq!(
                sent(&intended),
                [Intent::Dismiss {
                    item: "a1".to_string()
                }],
                "{set:?}"
            );
            press(&mut app, "esc");
            assert!(app.layers.is_empty(), "{set:?}");
            assert_eq!(app.mailbox_sel, Some(0), "{set:?}");

            press(&mut app, &format!("{down} enter"));
            let s = screen(&app);
            assert!(find(&s, "too narrow to answer here").is_some(), "{set:?}");
            assert_eq!(find(&s, "type a reply"), None, "{set:?}");
            press(&mut app, "enter d y 2");
            assert!(
                sent(&intended).is_empty() && app.tabs[0].input.is_empty(),
                "{set:?}"
            );
            press(&mut app, "o");
            assert!(app.layers.is_empty(), "{set:?}");
            assert_eq!(
                app.tabs[app.active].session.as_deref(),
                Some("flaky recovery test"),
                "{set:?}"
            );
        }
    }

    #[test]
    fn below_ninety_columns_the_view_opens_over_the_sessions_layer() {
        let (mut app, _) = with_mailbox(Vim, (70, 24), vec![entry("i1", "ask")]);
        app.focus_mailbox();
        press(&mut app, "enter");
        assert_eq!(kinds(&app), [LayerKind::Sessions, LayerKind::Sidebar]);
        assert!(find(&screen(&app), "esc close · j/k scroll").is_some());
        press(&mut app, "esc");
        assert_eq!(kinds(&app), [LayerKind::Sessions]);
        assert_eq!(app.mailbox_sel, Some(0));
    }

    #[test]
    fn a_resize_keeps_the_binding_and_opens_no_layer() {
        let (mut app, intended) = with_mailbox(Regular, (132, 36), vec![asking("q1")]);
        app.show_item(0);
        type_text(&mut app, "draft");
        app.handle(Event::Resize(104, 30));
        assert!(app.layers.is_empty());
        assert_eq!(bound(&app), Some("q1"));
        press(&mut app, "enter");
        assert_eq!(
            sent(&intended),
            [Intent::Reply {
                item: "q1".to_string(),
                text: "draft".to_string(),
                picks: Vec::new(),
            }]
        );
    }

    #[test]
    fn the_keys_on_a_subagent_answer_its_prompt_while_the_box_is_bound() {
        for (set, bind, answer) in [(Regular, "enter", "enter"), (Vim, "i", "y")] {
            let (mut app, intended) = shown(set, vec![asking("q1")]);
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
            press(&mut app, bind);
            assert_eq!(bound(&app), Some("q1"), "{set:?}");
            press(&mut app, "up enter");
            assert_eq!(app.view, View::Subagent, "{set:?}");
            app.apply(Update::Prompts {
                session: "c1".to_string(),
                prompts: vec![entry("p1", "ask").prompt],
            });
            drain(&intended);
            press(&mut app, answer);
            assert_eq!(
                sent(&intended),
                [Intent::Dismiss {
                    item: "p1".to_string()
                }],
                "{set:?}: the subagent's prompt, not the box's item"
            );
        }
    }

    #[test]
    fn enter_on_the_item_answers_it_over_a_draft() {
        for set in [Regular, Emacs] {
            let (mut app, intended) = with_mailbox(set, (132, 36), vec![entry("a1", "finished")]);
            type_text(&mut app, "draft");
            app.show_item(0);
            press(&mut app, "enter");
            assert_eq!(
                sent(&intended),
                [Intent::Dismiss {
                    item: "a1".to_string()
                }],
                "{set:?}"
            );
            assert_eq!(app.tabs[0].input.text(), "draft", "{set:?}");
        }
    }

    #[test]
    fn keys_on_an_item_that_takes_no_text_bind_nothing() {
        let (mut app, _intended) = shown(Vim, vec![entry("a1", "finished")]);
        press(&mut app, "x");
        assert_eq!(
            (bound(&app), app.mode, app.focus),
            (None, Mode::Normal, Pane::Sidebar),
            "a stray key"
        );
        assert!(app.tabs[0].input.is_empty());
        press(&mut app, "i");
        assert_eq!(app.tabs[0].answering, None, "i");

        let (mut app, intended) = shown(Regular, vec![entry("a1", "finished")]);
        type_text(&mut app, "hello");
        press(&mut app, "enter");
        let sends = sent(&intended);
        let hello = Intent::Send {
            tab: app.tabs[0].id,
            session: None,
            agent: "Engineer".to_string(),
            text: "hello".to_string(),
            request: request_of(&sends),
        };
        assert_eq!(sends, [hello]);
    }

    #[test]
    fn a_paste_on_the_item_is_its_answer() {
        for set in [Regular, Emacs] {
            let (mut app, intended) = shown(set, vec![choice()]);
            app.handle(Event::Paste("2".to_string()));
            press(&mut app, "enter");
            assert_eq!(
                sent(&intended),
                [Intent::Reply {
                    item: "q1".to_string(),
                    text: "2".to_string(),
                    picks: Vec::new(),
                }],
                "{set:?}"
            );
        }
    }

    #[test]
    fn a_slash_command_from_the_item_view_addresses_the_item() {
        for set in [Regular, Emacs] {
            let (mut app, intended) = with_mailbox(set, (132, 36), vec![entry("a1", "finished")]);
            app.tabs[0].session = Some("s1".to_string());
            app.apply(Update::Prompts {
                session: "s1".to_string(),
                prompts: vec![entry("g1", "gate").prompt],
            });
            app.focus_mailbox();
            press(&mut app, "enter");
            assert_eq!(app.shown_item.as_deref(), Some("a1"), "{set:?}");
            type_text(&mut app, "/dismiss");
            press(&mut app, "enter");
            assert_eq!(
                sent(&intended),
                [Intent::Dismiss {
                    item: "a1".to_string()
                }],
                "{set:?}: the notice, not the tab's gate"
            );
        }
    }

    #[test]
    fn vim_letters_stay_commands_on_the_item_and_digits_answer() {
        let (mut app, _intended) = shown(Vim, vec![asking("q1")]);
        assert!(
            find(&right_pane(&app), "i to type a reply").is_some(),
            "{:#?}",
            right_pane(&app)
        );
        press(&mut app, "x");
        assert_eq!(
            (bound(&app), app.mode),
            (None, Mode::Normal),
            "a letter bound to nothing"
        );
        assert!(app.tabs[0].input.is_empty());
        press(&mut app, "2");
        assert_eq!(bound(&app), Some("q1"));
        assert_eq!(app.tabs[0].input.text(), "2");
    }
}
