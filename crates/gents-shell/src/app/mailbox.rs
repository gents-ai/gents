use super::layers::LayerKind;
use ratatui::layout::Rect;
use ratatui::text::Span;

use super::prompt::typed;
use super::transcript::clip;
use super::work::item;
use super::{stepped, App, Pane};
use crate::layout::{inside, left_boxes, sessions_can_dock};
use crate::sample::{RowAction, SidebarRow, Tone};
use crate::source::{Answer, MailboxEntry};

/// Where `item` is in `entries`.
fn position(entries: &[MailboxEntry], item: Option<&String>) -> Option<usize> {
    entries
        .iter()
        .position(|entry| Some(&entry.prompt.item) == item)
}

impl App {
    /// The rows of the sessions list and of the mailbox under it, a row for each item.
    pub fn left_boxes(&self, pane: Rect) -> (Rect, Rect) {
        left_boxes(inside(pane), self.mailbox.len())
    }

    /// The Mailbox box's rows: each item's mark and title. `!` is a gate or an item answered by
    /// choosing or typing, `·` the rest.
    pub fn mailbox_rows(&self) -> Vec<SidebarRow> {
        let row = |(index, entry): (usize, &MailboxEntry)| {
            let mark = if entry.needs_you() { '!' } else { '·' };
            let text = format!(" {mark} {}", entry.prompt.title);
            item(text, Tone::Plain, RowAction::ShowItem(index))
        };
        self.mailbox.iter().enumerate().map(row).collect()
    }

    /// The selection and the shown item each stay on their item while it is listed, else move to
    /// the item now at its place.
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
    }

    /// The conversation shows the `index`th item as its panel, which takes the keys.
    pub(super) fn show_item(&mut self, index: usize) {
        let Some(entry) = self.mailbox.get(index) else {
            return;
        };
        self.shown_item = Some(entry.prompt.item.clone());
        self.mailbox_sel = Some(index);
        self.layers.clear();
        self.focus_pane(Pane::Panel);
    }

    /// The item the conversation shows, while it is listed.
    pub fn shown_entry(&self) -> Option<&MailboxEntry> {
        let at = position(&self.mailbox, self.shown_item.as_ref())?;
        self.mailbox.get(at)
    }

    /// The next or previous item shows, stopping at either end.
    pub(super) fn step_item(&mut self, forward: bool) {
        if let Some(at) = position(&self.mailbox, self.shown_item.as_ref()) {
            self.show_item(stepped(at, forward, self.mailbox.len() - 1));
        }
    }

    /// Whether the shown item's panel has the keys.
    pub(crate) fn item_has_keys(&self) -> bool {
        self.layers.is_empty() && self.focus == Pane::Panel && self.shown_entry().is_some()
    }

    /// Whether the shown item's panel has the keys and its item opens a session.
    pub(crate) fn item_opens(&self) -> bool {
        self.item_has_keys()
            && self
                .shown_entry()
                .is_some_and(|entry| entry.opens.is_some())
    }

    /// Whether the keys start an answer: the shown item's panel has them, and it takes typed text.
    pub(super) fn item_takes_text(&self) -> bool {
        self.item_has_keys() && self.shown_entry().is_some_and(|entry| typed(&entry.prompt))
    }

    /// The item the keys answer: the shown one while its panel has them, else the one the box
    /// answers while the box has them.
    pub(super) fn keyed_entry(&self) -> Option<&MailboxEntry> {
        let shown = self.shown_entry().filter(|_| self.item_has_keys());
        shown.or_else(|| self.bound_entry().filter(|_| self.box_has_keys()))
    }

    /// The Mailbox list's selected item, while the sessions list has the keys.
    pub(crate) fn listed_entry(&self) -> Option<&MailboxEntry> {
        let keys = match self.layers.last() {
            Some(top) => top.kind == LayerKind::Sessions,
            None => self.focus == Pane::Sessions,
        };
        self.mailbox.get(self.mailbox_sel.filter(|_| keys)?)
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
        self.tabs[self.active].answering =
            shown.map(|prompt| (prompt.item.clone(), prompt.title.clone()));
        self.enter_input();
    }

    /// The session an item was asked in, as the session list opens it, and the subagent that
    /// asked it beside: the item the keys answer, else the shown one, which stays shown.
    pub(super) fn open_item_session(&mut self) {
        let listed = self.listed_entry().or_else(|| self.keyed_entry());
        let Some(entry) = listed.or_else(|| self.shown_entry()) else {
            self.notice = Some("nothing to open".to_string());
            return;
        };
        let Some(opens) = entry.opens.clone() else {
            self.notice = Some("this item has no session to open".to_string());
            return;
        };
        let asker = self.agent_name(&entry.agent);
        let kept = (self.shown_item.as_ref() == Some(&entry.prompt.item))
            .then(|| entry.prompt.item.clone());
        let listed = self
            .sessions
            .iter()
            .find(|session| session.id == opens.root);
        let (name, agent) = listed.map_or((None, opens.agent), |session| {
            (Some(session.tab.clone()), session.agent.clone())
        });
        self.open_tab_on(opens.root, name, agent);
        if kept.is_some() {
            self.shown_item = kept;
            self.follow_panel(false);
        }
        if let Some(child) = opens.child {
            self.open_subagent(child, asker);
        }
    }

    /// The shown item closes, and the Mailbox list takes the keys on its row.
    pub(super) fn close_item(&mut self) {
        let at = position(&self.mailbox, self.shown_item.take().as_ref());
        self.focus_mailbox();
        self.mailbox_sel = at.or(self.mailbox_sel);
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
    use crate::app::transcript::Tab;
    use crate::app::{App, Mode, Pane};
    use crate::draw::agent::cursor;
    use crate::draw::panel::Panel;
    use crate::draw::{theme, FOCUS_BAR};
    use crate::jump::Target;
    use crate::keys::KeySet::{self, Emacs, Regular, Vim};
    use crate::sample::{Opens, RunState, Running, Tone, View};
    use crate::source::{
        Answer, Day, Intent, ItemSession, MailboxEntry, Prompt, PromptSource, Update,
    };
    use crate::testing::{
        buffer, click_text, drain, entry, find, kinds, press, request_of, screen, sent,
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
                ..entry("i1", "gate").prompt
            },
            ..entry("i1", "gate")
        };
        let yesterday = MailboxEntry {
            day: Day::Yesterday,
            when: "yest".to_string(),
            ..entry("i2", "finished")
        };
        let (app, _) = with_mailbox(Vim, (132, 36), vec![long, yesterday]);
        let s = screen(&app);
        assert_eq!(find(&s, "MAILBOX 2"), Some((32, 3)));
        assert_eq!(find(&s, "! a question").map(|(row, _)| row), Some(33));
        assert_eq!(
            find(&s, "10:42"),
            Some((33, 19)),
            "the time stays whole at the right edge"
        );
        assert!(!s[33].contains("past the pane") && s[33].contains('…'));
        assert_eq!(find(&s, "· i2 title").map(|(row, _)| row), Some(34));
        assert_eq!(find(&s, "yest"), Some((34, 20)));

        let s = screen(&with_mailbox(Vim, (132, 36), Vec::new()).0);
        assert_eq!(find(&s, "MAILBOX"), None);
    }

    #[test]
    fn the_session_keys_walk_on_into_the_mailbox_and_back() {
        for (set, focus, down, up) in [
            (Vim, "esc ctrl-w h", "j", "k"),
            (Regular, "f6", "down", "up"),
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
        assert_eq!(find(&s, "· i20 title").map(|(row, _)| row), Some(34));
        assert_eq!(find(&s, "· i1 title"), None);
    }

    #[test]
    fn the_sessions_scroll_above_the_pinned_mailbox() {
        let many = (1..=8).map(|n| entry(&format!("i{n}"), "ask")).collect();
        let (mut app, _) = with_mailbox(Vim, (132, 20), many);
        app.sessions_sel = session_row("pack review notes");
        let s = screen(&app);
        assert_eq!(find(&s, "pack review notes").map(|(row, _)| row), Some(10));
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
        assert_eq!((app.mailbox_sel, app.sessions_sel), (None, 1));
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
    fn the_panel_shows_the_item_in_full() {
        let (app, _) = with_mailbox(Vim, (132, 36), vec![choice(), entry("i2", "ask")]);
        let row = |text: &str, tone| (text.to_string(), tone);
        let choice_row = |text: &str| (text.to_string(), String::new());
        assert_eq!(
            app.panel(&choice().prompt, Some(&choice())),
            Panel {
                title: "q1 title".to_string(),
                meta: "Engineer · flaky recovery test".to_string(),
                right: "asked 10:42".to_string(),
                body: vec![
                    row("Which channel ships?", Tone::Plain),
                    row("stable ships today", Tone::Plain),
                ],
                choices: vec![
                    choice_row("stable"),
                    choice_row("beta"),
                    choice_row("type your own answer"),
                    choice_row("skip"),
                ],
                selected: 0,
                scroll: 0,
            }
        );
        let unknown = MailboxEntry {
            agent: "did:key:zR".to_string(),
            opens: None,
            ..entry("i3", "finished")
        };
        assert_eq!(
            app.panel(&unknown.prompt, Some(&unknown)).meta,
            "did:key:zR"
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
            app.panel(&unlisted.prompt, Some(&unlisted)).meta,
            "Engineer · gone",
            "a session the shell does not list shows as the item names it"
        );
    }

    #[test]
    fn enter_on_a_row_shows_its_item_as_the_panel() {
        let entries = vec![entry("i1", "ask"), entry("i2", "ask")];
        let (mut app, _) = with_mailbox(Vim, (132, 36), entries);
        jump_to_mailbox(&mut app);
        let sidebar = app.tabs[0].sidebar;
        press(&mut app, "j enter");
        assert_eq!(
            (app.focus, app.shown_item.as_deref(), app.tabs[0].sidebar),
            (Pane::Panel, Some("i2"), sidebar)
        );
        let s = screen(&app);
        assert!(find(&s, "i2 title  Engineer").is_some(), "{s:#?}");
    }

    #[test]
    fn esc_closes_the_item_back_to_the_list() {
        let entries = vec![entry("i1", "ask"), entry("i2", "ask")];
        let (mut app, _) = with_mailbox(Vim, (132, 36), entries);
        jump_to_mailbox(&mut app);
        press(&mut app, "j enter esc");
        assert_eq!((app.focus, app.mailbox_sel), (Pane::Sessions, Some(1)));
        assert_eq!(app.shown_item, None);
        assert!(find(&screen(&app), "i2 title  Engineer").is_none());
        press(&mut app, "esc");
        assert_eq!(app.focus, Pane::Agent);
    }

    #[test]
    fn the_panel_follows_the_list() {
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
        assert_eq!(app.focus, Pane::Panel);
        app.apply(Update::Mailbox(Vec::new()));
        assert_eq!((app.shown_item.as_deref(), app.focus), (None, Pane::Agent));
    }

    #[test]
    fn a_tall_item_keeps_its_title_and_choices_in_sight() {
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
        let s = screen(&app);
        assert!(find(&s, "i1 title  Engineer").is_some() && find(&s, "› 1 ok").is_some());
        assert!(find(&s, "line 0").is_some() && find(&s, "line 59").is_none());
        let (cut, column) = find(&s, "more lines").expect("where the body is cut");
        let (_, dots) = find(&s[usize::from(cut)..], "… ").expect("the marker");
        assert_eq!(buffer(&app)[(dots, cut)].fg, theme::SUBTLE);
        assert!(dots < column);
        press(&mut app, &"pgdn ".repeat(10));
        let s = screen(&app);
        assert!(find(&s, "line 59").is_some(), "the body's end: {s:#?}");
        assert!(find(&s, "i1 title  Engineer").is_some() && find(&s, "› 1 ok").is_some());
        assert_eq!(find(&s, "more lines"), None);
        press(&mut app, &"pgup ".repeat(10));
        assert!(find(&screen(&app), "line 0").is_some());
        let s = screen(&app);
        let (choice, _) = find(&s, "› 1 ok").expect("the choice");
        let (message, _) = find(&s, "> ").expect("the box");
        assert!(choice < message, "the box stays under the panel");
    }

    #[test]
    fn a_click_on_a_scrolled_mailbox_row_shows_that_item() {
        let many = (1..=20).map(|n| entry(&format!("i{n}"), "ask")).collect();
        let (mut app, _) = with_mailbox(Vim, (132, 36), many);
        jump_to_mailbox(&mut app);
        press(&mut app, &"j ".repeat(19));
        click_text(&mut app, "· i12 title");
        assert_eq!(
            (app.mailbox_sel, app.shown_item.as_deref()),
            (Some(11), Some("i12"))
        );
    }

    #[test]
    fn the_item_closes_when_the_session_changes_but_for_its_own() {
        let (mut app, _) = shown(Vim, vec![entry("i1", "ask")]);
        let other = app.push_tab(Tab::new_session());
        app.tabs[other].session = Some("s2".to_string());
        app.apply(Update::Prompts {
            session: "s2".to_string(),
            prompts: vec![entry("g1", "gate").prompt],
        });
        app.activate_tab(other);
        assert_eq!(app.shown_item, None);
        assert!(
            find(&screen(&app), "g1 title").is_some(),
            "its own approval"
        );

        let (mut app, _) = shown(Vim, vec![entry("i1", "ask")]);
        app.open_session(session_row("pack registry"));
        assert_eq!(app.shown_item, None, "a session opened from the list");

        let (mut app, _) = shown(Vim, vec![entry("i1", "ask")]);
        press(&mut app, "o");
        assert_eq!(app.shown_item.as_deref(), Some("i1"), "o opens its own");
        assert_eq!(app.focus, Pane::Panel);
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
                source: PromptSource::Notice,
            }]
        };
        for set in [Regular, Vim, Emacs] {
            for keys in ["1", "enter"] {
                let (mut app, intended) = shown(set, vec![entry("a1", "finished")]);
                press(&mut app, keys);
                assert_eq!(sent(&intended), dismissed(), "{set:?} {keys}");
            }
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
        for (set, keys) in [(Vim, "1"), (Regular, "enter")] {
            let (mut app, intended) = shown(set, vec![document.clone()]);
            press(&mut app, keys);
            assert_eq!(app.take_clipboard().as_deref(), Some("key:1"), "{set:?}");
            assert!(sent(&intended).is_empty());
        }
    }

    #[test]
    fn o_opens_the_items_session() {
        let (mut app, intended) = shown(Vim, vec![entry("i1", "ask")]);
        press(&mut app, "o");
        assert_eq!(
            app.tabs[app.active].session.as_deref(),
            Some("flaky recovery test")
        );
        assert_eq!(sent(&intended), [open("flaky recovery test", "Reviewer")]);

        let (mut app, intended) = shown(Regular, vec![entry("i1", "ask")]);
        press(&mut app, "o");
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
            (View::Diff, Some("i2"))
        );

        let (mut app, _intended) = shown(Vim, vec![child]);
        press(&mut app, "o");
        app.apply(Update::Mailbox(Vec::new()));
        press(&mut app, "esc");
        assert_eq!((app.view, app.shown_item.as_deref()), (View::Diff, None));
    }

    #[test]
    fn an_item_opens_without_touching_the_right_pane() {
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
        assert_eq!(
            (app.view, app.shown_item.as_deref()),
            (View::Subagent, None)
        );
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
            !app.tabs[0].sidebar && app.sessions_wanted,
            "the brackets step instead of toggling the panes"
        );
        press(&mut app, "ctrl-w [");
        assert_eq!(app.shown_item.as_deref(), Some("i2"));
        assert!(!app.sessions_wanted, "ctrl-w [ still hides the sessions");
        press(&mut app, "ctrl-w ]");
        assert!(app.tabs[0].sidebar, "ctrl-w ] still shows the pane");
        let (mut app, _) = shown(Regular, vec![entry("i1", "ask"), entry("i2", "ask")]);
        press(&mut app, "ctrl-r");
        assert!(app.tabs[0].sidebar, "ctrl-r still shows the pane");
    }

    #[test]
    fn starting_an_answer_binds_the_box_to_the_item() {
        let reply = |text: &str| Intent::Reply {
            item: "q1".to_string(),
            source: PromptSource::Notice,
            text: text.to_string(),
            picks: Vec::new(),
        };
        for (set, start) in [(Vim, "i"), (Vim, "enter"), (Regular, "enter"), (Emacs, "")] {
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
    }

    /// With no session to open and no other item to step to, `o`, `[` and `]` type.
    #[test]
    fn item_letters_the_status_row_does_not_name_type() {
        let alone = MailboxEntry {
            opens: None,
            ..choice()
        };
        let (mut app, intended) = shown(Regular, vec![alone]);
        type_text(&mut app, "open [it]");
        assert_eq!(app.tabs[0].input.text(), "open [it]");
        assert_eq!(bound(&app), Some("q1"));
        assert!(sent(&intended).is_empty());
        assert_eq!(app.notice, None);
    }

    #[test]
    fn digits_type_into_an_answer_in_words() {
        for set in [Regular, Emacs] {
            let (mut app, intended) = shown(set, vec![asking("q1")]);
            let s = screen(&app);
            let (title, column) = find(&s, "q1 title  Engineer").expect("the panel");
            let (message, x) = find(&s, "> ").expect("the box");
            let buf = buffer(&app);
            assert_ne!(buf[(column - 2, title)].symbol(), FOCUS_BAR, "{set:?}");
            assert_eq!(buf[(x - 2, message)].symbol(), FOCUS_BAR, "{set:?}");
            assert_eq!(find(&s, "› 1 type your answer"), None, "{set:?}");
            let status = &s[s.len() - 2];
            assert!(
                status.contains("  type your answer   "),
                "{set:?}: {status}"
            );
            assert!(!status.contains("1 type"), "{set:?}: {status}");
            type_text(&mut app, "25 minutes");
            assert_eq!(app.tabs[0].input.text(), "25 minutes", "{set:?}");
            assert!(sent(&intended).is_empty(), "{set:?}");
        }
    }

    #[test]
    fn the_label_takes_the_boxs_first_row_and_the_text_the_next() {
        let (mut app, _) = shown(Regular, vec![asking("q1")]);
        type_text(&mut app, "ship it");
        let s = screen(&app);
        let (label, x) = find(&s, "answering \"q1 title\"").expect("the label");
        assert_eq!(
            find(&s, "> ship it"),
            Some((label + 1, x)),
            "the text under it"
        );
        let padding: String = s[usize::from(label - 1)]
            .chars()
            .skip(usize::from(x))
            .collect();
        assert!(
            padding.trim().is_empty(),
            "the box's padding row stays blank"
        );
        assert_eq!(buffer(&app)[(x, label - 1)].bg, theme::FIELD);
        let pane = app.panes().expect("the shell").agent;
        assert_eq!(
            cursor(&app, pane).y,
            label + 1,
            "the cursor on the text's row"
        );
    }

    #[test]
    fn esc_ends_the_binding_and_keeps_the_text() {
        let send = |app: &App, text: &str, request: String| Intent::Send {
            tab: app.tabs[0].id,
            session: None,
            agent: "Engineer".to_string(),
            text: text.to_string(),
            request,
            images: Vec::new(),
            steer: false,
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
                source: PromptSource::Notice,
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
            images: Vec::new(),
            steer: false,
        };
        assert_eq!(sends, [hi]);
    }

    #[test]
    fn below_ninety_columns_the_item_opens_in_the_conversation() {
        let (mut app, _) = with_mailbox(Vim, (70, 24), vec![entry("i1", "ask")]);
        app.focus_mailbox();
        assert_eq!(kinds(&app), [LayerKind::Sessions]);
        press(&mut app, "enter");
        assert_eq!((kinds(&app), app.focus), (vec![], Pane::Panel));
        assert!(find(&screen(&app), "› 1 ok").is_some());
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
                source: PromptSource::Notice,
                text: "draft".to_string(),
                picks: Vec::new(),
            }]
        );
    }

    #[test]
    fn the_keys_on_a_subagent_answer_its_prompt_while_the_box_is_bound() {
        for (set, bind, answer) in [(Regular, "enter", "1"), (Vim, "i", "1")] {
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
            press(&mut app, "ctrl-up enter");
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
                    item: "p1".to_string(),
                    source: PromptSource::Notice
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
                    item: "a1".to_string(),
                    source: PromptSource::Notice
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
            (None, Mode::Normal, Pane::Panel),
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
            images: Vec::new(),
            steer: false,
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
                    source: PromptSource::Notice,
                    text: "2".to_string(),
                    picks: Vec::new(),
                }],
                "{set:?}"
            );
        }
    }

    #[test]
    fn d_on_an_item_dismisses_neither_it_nor_the_gate() {
        for set in [Regular, Vim, Emacs] {
            let (mut app, intended) = with_mailbox(set, (132, 36), vec![entry("a1", "finished")]);
            app.tabs[0].session = Some("s1".to_string());
            app.apply(Update::Prompts {
                session: "s1".to_string(),
                prompts: vec![entry("g1", "gate").prompt],
            });
            app.focus_mailbox();
            press(&mut app, "enter");
            assert_eq!(app.shown_item.as_deref(), Some("a1"), "{set:?}");
            press(&mut app, "d");
            assert!(sent(&intended).is_empty(), "{set:?}");
            assert_eq!(find(&screen(&app), "d dismiss"), None, "{set:?}");
        }
    }

    #[test]
    fn vim_letters_stay_commands_on_the_item() {
        let (mut app, _intended) = shown(Vim, vec![asking("q1")]);
        assert!(find(&screen(&app), "› 1 type your answer").is_some());
        press(&mut app, "x");
        assert_eq!(
            (bound(&app), app.mode),
            (None, Mode::Normal),
            "a letter bound to nothing"
        );
        assert!(app.tabs[0].input.is_empty());
    }

    #[test]
    fn regular_and_emacs_type_every_letter_of_an_answer_in_words() {
        for set in [Regular, Emacs] {
            let (mut app, intended) = shown(set, vec![asking("q1")]);
            type_text(&mut app, "do it");
            assert_eq!(sent(&intended), Vec::<Intent>::new(), "{set:?}");
            assert_eq!(
                (bound(&app), app.tabs[0].input.text().as_str()),
                (Some("q1"), "do it"),
                "{set:?}"
            );
            let (mut app, _) = shown(set, vec![asking("q1")]);
            app.tabs[0].welcome = false;
            let s = screen(&app);
            assert!(find(&s, "  1 type your answer").is_some(), "{set:?}");
            assert_eq!(find(&s, "›"), None, "{set:?}: the box has the keys");
            assert_eq!(find(&s, "o open session"), None, "{set:?}: o types");
        }
    }
}
