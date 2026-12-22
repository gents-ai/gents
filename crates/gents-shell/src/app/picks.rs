use super::prompt::choices;
use super::{stepped, App};
use crate::source::{Answer, Intent};

/// The selected choice, the ticked options, in order, and the first body row shown of the panel
/// that asks `item`.
#[derive(Debug, Default)]
pub(super) struct Picks {
    item: String,
    pub(super) selected: usize,
    pub(super) ticks: Vec<usize>,
    pub(super) scroll: usize,
    pub(super) number: String,
    pub(super) diff: DiffRead,
}

/// The diff an approval's panel shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) enum DiffRead {
    #[default]
    Hidden,
    Reading,
    Read(Result<String, String>),
}

static UNPICKED: Picks = Picks {
    item: String::new(),
    selected: 0,
    ticks: Vec::new(),
    scroll: 0,
    number: String::new(),
    diff: DiffRead::Hidden,
};

impl App {
    /// The picks of the panel that asks `item`: none ticked, the first selected and the body
    /// from its top until it is picked from or scrolled.
    pub(super) fn picks_of(&self, item: &str) -> &Picks {
        match self.picks.item == item {
            true => &self.picks,
            false => &UNPICKED,
        }
    }

    /// `item`'s picks, starting over where they were another panel's.
    pub(super) fn picks_for(&mut self, item: &str) -> &mut Picks {
        if self.picks.item != item {
            self.picks = Picks {
                item: item.to_string(),
                ..Picks::default()
            };
        }
        &mut self.picks
    }

    /// The diff of approval `item` arrived; one its panel no longer waits for is dropped.
    pub(super) fn approval_diff(&mut self, item: &str, diff: Result<String, String>) {
        if self.picks.item == item && self.picks.diff == DiffRead::Reading {
            self.picks.diff = DiffRead::Read(diff);
        }
    }

    pub(super) fn clear_picks(&mut self) {
        self.picks = Picks::default();
    }

    /// The answered panel's selection moves a choice, stopping at either end.
    pub(super) fn step_choice(&mut self, forward: bool) {
        let Some(prompt) = self.answered() else {
            return;
        };
        let (item, last) = (prompt.item.clone(), choices(prompt).len() - 1);
        let picks = self.picks_for(&item);
        picks.selected = stepped(picks.selected, forward, last);
        picks.number.clear();
    }

    /// Option `at` of `item`'s panel is ticked, or unticked.
    pub(super) fn toggle_tick(&mut self, item: &str, at: usize) {
        let ticks = &mut self.picks_for(item).ticks;
        match ticks.binary_search(&at) {
            Ok(ticked) => {
                ticks.remove(ticked);
            }
            Err(place) => ticks.insert(place, at),
        }
    }

    /// The answered prompt is answered with the options at `picks`, and the box's text where the
    /// box answers it.
    pub(super) fn send_picks(&mut self, picks: Vec<usize>) {
        let Some(item) = self.answered().map(|prompt| prompt.item.clone()) else {
            return;
        };
        if self.says_lost() {
            return;
        }
        let tab = &mut self.tabs[self.active];
        let mut text = String::new();
        if tab
            .answering
            .as_ref()
            .is_some_and(|(bound, _)| *bound == item)
        {
            text = tab.input.sent();
            tab.input.clear();
            tab.answering = None;
        }
        self.clear_picks();
        self.emit(Intent::Reply { item, text, picks });
    }

    /// Whether the box answers the item the conversation shows.
    pub(super) fn box_answers_shown(&self) -> bool {
        let bound = self.tabs[self.active].answering.as_ref();
        let shown = self.shown_entry().map(|entry| &entry.prompt.item);
        shown.is_some_and(|shown| bound.is_some_and(|(item, _)| item == shown))
    }

    /// Whether esc leaves the box's text as the shown item's note: the box holds text for it,
    /// and it takes words beside its options.
    pub(super) fn note_held(&self) -> bool {
        let noted = self.shown_entry().is_some_and(|entry| {
            matches!(&entry.prompt.answer, Answer::Choose { options, free_text: true, .. } if !options.is_empty())
        });
        noted && self.box_answers_shown() && !self.tabs[self.active].input.is_empty()
    }

    /// The options the box's answer carries: those ticked on its item's panel, while it is
    /// listed.
    pub(super) fn bound_ticks(&self) -> &[usize] {
        match self.bound_entry() {
            Some(entry) => &self.picks_of(&entry.prompt.item).ticks,
            None => &[],
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::Receiver;

    use ratatui::crossterm::event::Event;

    use crate::app::{App, Mode, Pane};
    use crate::keys::KeySet::{self, Emacs, Regular, Vim};
    use crate::source::{Answer, Intent, MailboxEntry, Prompt, Update};
    use crate::testing::{
        click_text, drain, entry, find, kinds, press, screen, sent, type_text, with_mailbox,
    };

    /// `id`, asking which of three channels ship, several at once, with a note; it must be
    /// answered.
    fn asked(id: &str, multi_select: bool, summary: &str, options: &[&str]) -> MailboxEntry {
        let asked = entry(id, "ask");
        MailboxEntry {
            prompt: Prompt {
                summary: Some(summary.to_string()),
                answer: Answer::Choose {
                    options: options.iter().map(|option| option.to_string()).collect(),
                    multi_select,
                    free_text: true,
                    skip: false,
                },
                dismissable: false,
                ..asked.prompt
            },
            ..asked
        }
    }

    const CHANNELS: [&str; 3] = ["Stable", "Beta", "Nightly"];

    /// `q1`, where several of three channels may be ticked, with a note.
    fn several() -> MailboxEntry {
        asked("q1", true, "Which channels ship?", &CHANNELS)
    }

    /// `q1`, where one of three channels is picked, or written in.
    fn one() -> MailboxEntry {
        asked("q1", false, "Which channel ships?", &CHANNELS)
    }

    /// `with_mailbox` at 132 columns with the first entry shown and nothing sent yet.
    fn shown(set: KeySet, entries: Vec<MailboxEntry>) -> (App, Receiver<Intent>) {
        shown_at(set, (132, 36), entries)
    }

    fn shown_at(
        set: KeySet,
        size: (u16, u16),
        entries: Vec<MailboxEntry>,
    ) -> (App, Receiver<Intent>) {
        let (mut app, intended) = with_mailbox(set, size, entries);
        app.show_item(0);
        drain(&intended);
        (app, intended)
    }

    fn reply(picks: Vec<usize>) -> Intent {
        Intent::Reply {
            item: "q1".to_string(),
            text: String::new(),
            picks,
        }
    }

    #[test]
    fn a_question_with_several_picks_lists_checkboxes() {
        let (app, _) = shown(Vim, vec![several()]);
        let s = screen(&app);
        for row in [
            "choose any that apply",
            "› 1 [ ] Stable",
            "  2 [ ] Beta",
            "  4 type your own answer",
        ] {
            assert!(find(&s, row).is_some(), "{row}");
        }
    }

    #[test]
    fn digits_tick_and_enter_sends_the_ticks() {
        for set in [Vim, Regular, Emacs] {
            let (mut app, intended) = shown(set, vec![several()]);
            press(&mut app, "1 3");
            let s = screen(&app);
            assert!(
                find(&s, "  1 [x] Stable").is_some() && find(&s, "› 3 [x] Nightly").is_some(),
                "{set:?}"
            );
            assert!(sent(&intended).is_empty(), "{set:?}");
            press(&mut app, "enter");
            assert_eq!(sent(&intended), [reply(vec![0, 2])], "{set:?}");
            assert!(
                find(&screen(&app), "› 1 [ ] Stable").is_some(),
                "{set:?}: a sent answer clears the ticks"
            );
        }
    }

    #[test]
    fn a_letter_starts_the_answer_and_then_digits_type() {
        let (mut app, intended) = shown(Regular, vec![several()]);
        assert!(find(&screen(&app), "1-4 pick   enter send").is_some());
        type_text(&mut app, "about 25 minutes");
        assert_eq!(app.focus, Pane::Agent);
        assert_eq!(bound(&app), Some("q1"));
        assert_eq!(app.tabs[0].input.text(), "about 25 minutes");
        assert!(sent(&intended).is_empty());
    }

    #[test]
    fn a_digit_unticks_a_ticked_option() {
        let (mut app, intended) = shown(Vim, vec![several()]);
        press(&mut app, "1 2 1 enter");
        assert_eq!(sent(&intended), [reply(vec![1])]);
    }

    #[test]
    fn enter_with_nothing_ticked_says_to_pick_one() {
        let (mut app, intended) = shown(Vim, vec![several()]);
        press(&mut app, "enter");
        assert!(sent(&intended).is_empty());
        assert_eq!(app.notice.as_deref(), Some("pick at least one option"));
    }

    #[test]
    fn a_single_pick_sends_at_once() {
        let (mut app, intended) = shown(Vim, vec![one()]);
        let s = screen(&app);
        assert!(find(&s, "› 1 Stable").is_some());
        assert!(find(&s, "  4 type your own answer").is_some());
        assert_eq!(find(&s, "choose any"), None);
        press(&mut app, "j enter");
        assert_eq!(sent(&intended), [reply(vec![1])]);
    }

    #[test]
    fn ticks_belong_to_their_item() {
        let next = asked("q2", true, "Which channels ship next?", &CHANNELS);
        let (mut app, _) = shown(Vim, vec![several(), next]);
        press(&mut app, "1");
        assert!(find(&screen(&app), "› 1 [x] Stable").is_some());
        press(&mut app, "]");
        assert!(find(&screen(&app), "› 1 [ ] Stable").is_some());
    }

    #[test]
    fn ticks_survive_a_mailbox_refresh() {
        let (mut app, _) = shown(Vim, vec![several()]);
        press(&mut app, "1 j");
        app.apply(Update::Mailbox(vec![entry("q0", "ask"), several()]));
        let s = screen(&app);
        assert!(find(&s, "  1 [x] Stable").is_some() && find(&s, "› 2 [ ] Beta").is_some());
    }

    #[test]
    fn a_question_without_options_keeps_its_typed_answer() {
        let written = asked("q1", false, "What should ship?", &[]);
        let (mut app, _) = shown(Regular, vec![written]);
        assert!(find(&screen(&app), "  1 type your answer").is_some());
        type_text(&mut app, "hello");
        assert_eq!(bound(&app), Some("q1"));
        assert_eq!(app.tabs[0].input.text(), "hello");
    }

    fn noted(text: &str, picks: Vec<usize>) -> Intent {
        Intent::Reply {
            item: "q1".to_string(),
            text: text.to_string(),
            picks,
        }
    }

    /// The doc id of the item the first tab's box answers.
    fn bound(app: &App) -> Option<&str> {
        app.tabs[0]
            .answering
            .as_ref()
            .map(|(item, _)| item.as_str())
    }

    #[test]
    fn a_note_goes_with_the_ticks() {
        for (set, start) in [(Vim, "i"), (Vim, "4"), (Regular, ""), (Emacs, "")] {
            let (mut app, intended) = shown(set, vec![several()]);
            press(&mut app, "1");
            if !start.is_empty() {
                press(&mut app, start);
            }
            type_text(&mut app, "after a day");
            assert!(
                find(&screen(&app), "answering \"q1 title\" · Stable").is_some(),
                "{set:?} {start}"
            );
            press(&mut app, "enter");
            assert_eq!(sent(&intended), [noted("after a day", vec![0])], "{set:?}");
            assert_eq!(bound(&app), None, "{set:?}");
            assert!(
                find(&screen(&app), "1 [ ] Stable").is_some(),
                "{set:?}: a sent answer clears the ticks"
            );
        }
    }

    #[test]
    fn enter_in_an_empty_box_sends_the_ticks() {
        let (mut app, intended) = shown(Vim, vec![several()]);
        press(&mut app, "1 i enter");
        assert_eq!(sent(&intended), [noted("", vec![0])]);
    }

    #[test]
    fn enter_on_the_words_choice_binds_the_box() {
        let (mut app, _) = shown(Vim, vec![several()]);
        press(&mut app, "j j j enter");
        assert_eq!(bound(&app), Some("q1"));
        assert_eq!((app.focus, app.mode), (Pane::Agent, Mode::Input));
    }

    #[test]
    fn esc_in_the_box_returns_to_the_panel() {
        for (set, start, back) in [
            (Vim, "i", "esc"),
            (Regular, "", "esc"),
            (Emacs, "", "esc"),
            (Emacs, "", "ctrl-g"),
        ] {
            let (mut app, intended) = shown(set, vec![several()]);
            press(&mut app, "1");
            if !start.is_empty() {
                press(&mut app, start);
            }
            type_text(&mut app, "note");
            press(&mut app, back);
            assert_eq!(app.focus, Pane::Panel, "{set:?} {back}");
            assert_eq!(bound(&app), Some("q1"), "{set:?} {back}");
            assert_eq!(app.tabs[0].input.text(), "note", "{set:?} {back}");
            assert!(
                find(&screen(&app), "› 1 [x] Stable").is_some(),
                "{set:?} {back}"
            );
            press(&mut app, "enter");
            assert_eq!(sent(&intended), [noted("note", vec![0])], "{set:?} {back}");
            assert_eq!(
                (bound(&app), app.tabs[0].input.text()),
                (None, String::new())
            );
        }
    }

    #[test]
    fn esc_away_from_the_shown_item_ends_the_binding() {
        let (mut app, _) = shown(Vim, vec![several(), entry("q2", "ask")]);
        press(&mut app, "i");
        type_text(&mut app, "draft");
        app.show_item(1);
        press(&mut app, "i esc");
        assert_eq!(bound(&app), None);
        assert_eq!(app.tabs[0].input.text(), "draft");
    }

    #[test]
    fn a_note_stays_with_its_item_when_another_is_answered() {
        let next = asked("q2", false, "Which channel ships next?", &CHANNELS);
        let (mut app, intended) = shown(Vim, vec![several(), next]);
        press(&mut app, "i");
        type_text(&mut app, "after a day");
        press(&mut app, "esc ] i");
        assert_eq!(app.shown_item.as_deref(), Some("q2"));
        assert_eq!(bound(&app), Some("q1"));
        assert_eq!(
            app.notice.as_deref(),
            Some("the box answers \"q1 title\": empty it and esc to answer \"q2 title\"")
        );
        press(&mut app, "enter");
        assert_eq!(sent(&intended), [noted("after a day", Vec::new())]);
    }

    #[test]
    fn a_gone_items_title_shortens_before_the_way_out() {
        let long = MailboxEntry {
            prompt: Prompt {
                title: "a question whose title runs on well past the box's edge".to_string(),
                ..several().prompt
            },
            ..several()
        };
        let (mut app, _) = shown(Vim, vec![long]);
        press(&mut app, "i");
        type_text(&mut app, "after a day");
        app.apply(Update::Mailbox(Vec::new()));
        let gone = app.answering(60).expect("the box holds the note");
        let out = "\" is no longer waiting · esc to message the agent";
        assert!(gone.ends_with(out), "{gone}");
        assert!(gone.contains('…'), "{gone}");
        assert!(gone.chars().count() <= 60, "{gone}");
    }

    #[test]
    fn an_item_answered_elsewhere_drops_its_ticks_and_holds_the_note() {
        let next = asked("q2", true, "Which channels ship next?", &CHANNELS);
        let (mut app, _) = shown(Vim, vec![several(), next.clone()]);
        press(&mut app, "1 i");
        type_text(&mut app, "after a day");
        app.apply(Update::Mailbox(vec![next]));
        let s = screen(&app);
        assert!(find(&s, "\"q1 title\" is no longer waiting").is_some());
        assert!(find(&s, "q2 title").is_some() && find(&s, "1 [ ] Stable").is_some());
        assert_eq!(find(&s, "[x]"), None);
    }

    #[test]
    fn the_title_shortens_before_the_ticks() {
        let long = MailboxEntry {
            prompt: Prompt {
                title: "a question whose title runs on well past the box's edge".to_string(),
                ..several().prompt
            },
            ..several()
        };
        let (mut app, _) = shown(Vim, vec![long]);
        press(&mut app, "1 3 i");
        assert!(
            find(&screen(&app), "\" · Stable, Nightly").is_some(),
            "the empty box's placeholder keeps the ticks too"
        );
        let answering = app.answering(40).expect("the box answers the item");
        assert!(answering.ends_with("\" · Stable, Nightly"), "{answering}");
        assert!(answering.contains('…'), "{answering}");
        assert!(answering.chars().count() <= 40, "{answering}");
        assert_eq!(
            app.answering(200).as_deref(),
            Some("answering \"a question whose title runs on well past the box's edge\" · Stable, Nightly")
        );
    }

    #[test]
    fn ticks_go_with_the_note_when_the_pane_narrows() {
        let (mut app, intended) = shown(Vim, vec![several()]);
        press(&mut app, "1 i");
        type_text(&mut app, "after a day");
        app.handle(Event::Resize(104, 36));
        assert!(find(&screen(&app), "answering \"q1 title\" · Stable").is_some());
        press(&mut app, "enter");
        assert_eq!(sent(&intended), [noted("after a day", vec![0])]);
    }

    #[test]
    fn esc_from_an_empty_box_lets_go_of_the_item() {
        for (set, start) in [(Vim, "i"), (Regular, "x bs")] {
            let (mut app, _) = shown(set, vec![several()]);
            press(&mut app, "1");
            press(&mut app, start);
            press(&mut app, "esc");
            assert_eq!((bound(&app), app.focus), (None, Pane::Agent), "{set:?}");
            assert!(
                find(&screen(&app), "1 [x] Stable").is_some(),
                "{set:?}: the ticks stay on the panel"
            );
        }
    }

    #[test]
    fn a_refused_command_says_how_to_message_the_agent() {
        let (mut app, _) = shown(Vim, vec![several()]);
        press(&mut app, "i");
        type_text(&mut app, "/goal ship");
        press(&mut app, "enter");
        assert_eq!(
            app.notice.as_deref(),
            Some("the box answers \"q1 title\": empty it and esc to message the agent")
        );
    }

    #[test]
    fn a_question_without_words_lets_go_of_the_box_on_esc() {
        let picked = MailboxEntry {
            prompt: Prompt {
                answer: Answer::Choose {
                    options: CHANNELS.iter().map(|option| option.to_string()).collect(),
                    multi_select: false,
                    free_text: false,
                    skip: false,
                },
                ..one().prompt
            },
            ..one()
        };
        let (mut app, _) = shown(Regular, vec![picked]);
        type_text(&mut app, "x");
        press(&mut app, "esc");
        assert_eq!((bound(&app), app.focus), (None, Pane::Agent));
        assert_eq!(app.tabs[0].input.text(), "x");
    }

    #[test]
    fn showing_the_same_item_again_keeps_its_ticks() {
        let (mut app, _) = shown(Vim, vec![several()]);
        press(&mut app, "1 esc enter");
        assert!(find(&screen(&app), "› 1 [x] Stable").is_some());
    }

    #[test]
    fn a_click_on_an_option_sends_it() {
        for size in [(132, 36), (45, 21)] {
            let ways = asked("q1", false, "Which way?", &["Left", "Right"]);
            let (mut app, intended) = shown_at(Vim, size, vec![ways]);
            assert_eq!(kinds(&app), [], "{size:?}");
            click_text(&mut app, "2 Right");
            assert_eq!(sent(&intended), [reply(vec![1])], "{size:?}");
        }
    }

    #[test]
    fn a_click_ticks_where_several_may_be_picked() {
        let (mut app, intended) = shown(Vim, vec![several()]);
        click_text(&mut app, "[ ] Beta");
        assert!(find(&screen(&app), "› 2 [x] Beta").is_some());
        click_text(&mut app, "[x] Beta");
        click_text(&mut app, "[ ] Stable");
        click_text(&mut app, "[ ] Nightly");
        assert!(sent(&intended).is_empty());
        press(&mut app, "enter");
        assert_eq!(sent(&intended), [reply(vec![0, 2])]);
    }

    #[test]
    fn a_click_on_a_wrapped_choice_picks_it() {
        let long =
            "Nightly, for the people who reported the sync stall on the second machine they \
                    set up last Tuesday";
        let wraps = asked("q1", false, "Which ships?", &["Stable", long, "Beta"]);
        let (mut app, intended) = shown(Vim, vec![wraps]);
        let s = screen(&app);
        let (starts, _) = find(&s, "2 Nightly,").expect("the choice's first row");
        let (ends, _) = find(&s, "Tuesday").expect("the choice's last row");
        assert!(ends > starts, "the choice wraps");
        click_text(&mut app, "Tuesday");
        assert_eq!(sent(&intended), [reply(vec![1])]);
    }

    #[test]
    fn a_click_off_the_choices_picks_nothing() {
        let (mut app, intended) = shown(Vim, vec![one()]);
        press(&mut app, "j");
        for off in ["q1 title", "Which channel ships?"] {
            click_text(&mut app, off);
            assert!(sent(&intended).is_empty(), "{off}");
            assert!(find(&screen(&app), "› 2 Beta").is_some(), "{off}");
        }
    }
}
