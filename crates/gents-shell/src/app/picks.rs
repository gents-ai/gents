use ratatui::layout::{Position, Rect};

use super::prompt::wrapped;
use super::{stepped, App, By, Pane};
use crate::draw::sidebar::first_diff_row;
use crate::keys::KeySet;
use crate::layout::sidebar_rows_area;
use crate::sample::Tone;
use crate::source::{Answer, Intent, Prompt};

/// Why the note row in a Sidebar layer binds no box.
const NARROW: &str = "too narrow to write here: widen the pane or open its session";

/// The row under the cursor starts with this.
pub(super) const CURSOR: &str = "▸ ";

/// Whether the Mailbox view answers `prompt` from a list: a question with options.
pub(super) fn pickable(prompt: &Prompt) -> bool {
    matches!(&prompt.answer, Answer::Choose { options, .. } if !options.is_empty())
}

/// The list's rows under a question: its options, ticked where several may be, the note row
/// where it takes words, and Send where several may be. `bound` while the box answers it.
pub(super) fn pick_rows(
    prompt: &Prompt,
    cursor: usize,
    ticks: &[usize],
    bound: bool,
) -> Vec<(String, Tone)> {
    let Answer::Choose {
        options,
        multi_select,
        free_text,
        ..
    } = &prompt.answer
    else {
        return Vec::new();
    };
    let mut rows = vec![(String::new(), Tone::Plain)];
    if *multi_select {
        rows.push(("  Choose any that apply".to_string(), Tone::Label));
    }
    let mut texts: Vec<String> = options
        .iter()
        .enumerate()
        .map(|(at, option)| match (multi_select, ticks.contains(&at)) {
            (false, _) => option.clone(),
            (true, true) => format!("[x] {option}"),
            (true, false) => format!("[ ] {option}"),
        })
        .collect();
    if *free_text {
        texts.push(match (bound, multi_select) {
            (true, _) => "✎ Note: in the box below".to_string(),
            (false, true) => "✎ Add a note".to_string(),
            (false, false) => "✎ Something else".to_string(),
        });
    }
    if *multi_select {
        texts.push(format!("Send · {} picked", ticks.len()));
    }
    rows.extend(
        texts
            .into_iter()
            .enumerate()
            .map(|(at, text)| match at == cursor {
                true => (format!("{CURSOR}{text}"), Tone::Accent),
                false => (format!("  {text}"), Tone::Plain),
            }),
    );
    rows.push((String::new(), Tone::Plain));
    rows
}

/// How the list is answered with `set`'s keys, or in a Sidebar layer, which takes no words, and
/// dismissed by `dismiss`, a key or none.
pub(super) fn pick_key_row(prompt: &Prompt, set: KeySet, layer: bool, dismiss: &str) -> String {
    let Answer::Choose {
        multi_select,
        free_text,
        skip,
        ..
    } = &prompt.answer
    else {
        return String::new();
    };
    let vim = set == KeySet::Vim;
    let moves = match set {
        KeySet::Vim => "j/k",
        KeySet::Regular => "↑/↓",
        KeySet::Emacs => "ctrl-n/p",
    };
    let enter = match multi_select {
        true => "enter pick or send",
        false => "enter sends",
    };
    let mut row = format!("  {moves} move · {enter}");
    let words = match (free_text, multi_select) {
        (true, true) => Some("a note"),
        (true, false) => Some("your own words"),
        (false, _) => None,
    };
    let typed = match (words, skip) {
        (Some(words), true) => Some(format!("{words} or skip")),
        (Some(words), false) => Some(words.to_string()),
        (None, true) => Some("skip".to_string()),
        (None, false) => None,
    };
    if let Some(typed) = typed.filter(|_| !layer) {
        let start = if vim { "i to type" } else { "type" };
        row.push_str(&format!("   {start} {typed}"));
    }
    if prompt.dismissable && !dismiss.is_empty() {
        row.push_str(&format!("   {dismiss} dismiss"));
    }
    row
}

impl App {
    /// Whether the Mailbox view shows an item answered from a list.
    pub(super) fn picks_shown(&self) -> bool {
        self.shown_entry()
            .is_some_and(|entry| pickable(&entry.prompt))
    }

    /// The list starts over at its first row with nothing ticked.
    pub(super) fn clear_picks(&mut self) {
        self.item_cursor = 0;
        self.item_ticks.clear();
    }

    /// The cursor moves a row, keeping its row in sight; past either end the item scrolls.
    pub(super) fn step_pick(&mut self, forward: bool) {
        let Some(last) = self.shown_entry().and_then(|entry| last_row(&entry.prompt)) else {
            return;
        };
        match (forward, self.item_cursor) {
            (false, 0) => self.scroll_item(false, By::Row),
            (true, at) if at >= last => self.scroll_item(true, By::Row),
            (forward, at) => {
                self.item_cursor = stepped(at, forward, last);
                self.follow_cursor();
            }
        }
    }

    /// The wrapped rows the cursor's row starts and ends at, the pane's height, and the first row
    /// the pane draws, which stays where the last row still fills it.
    fn cursor_span(&self) -> Option<(usize, usize, usize, usize)> {
        let pane = self.sidebar_pane()?;
        let rows = self.visible_rows(Pane::Sidebar, sidebar_rows_area(pane, self.view));
        let lines = self.item_lines(self.shown_entry()?);
        let at = lines
            .iter()
            .rposition(|(text, _)| text.starts_with(CURSOR))?;
        let top = wrapped(lines[..at].to_vec(), rows.width).len();
        let span = wrapped(vec![lines[at].clone()], rows.width).len();
        let height = usize::from(rows.height);
        let total = wrapped(lines, rows.width).len();
        let first = self.item_scroll.min(total.saturating_sub(height));
        Some((top, top + span, height, first))
    }

    /// The view scrolls as little as keeps the cursor's row, wrapped, inside the pane.
    fn follow_cursor(&mut self) {
        let Some((top, bottom, height, first)) = self.cursor_span() else {
            return;
        };
        self.item_scroll = first.max(bottom.saturating_sub(height)).min(top);
    }

    /// Whether the cursor's row is scrolled out of the pane.
    fn cursor_unseen(&self) -> bool {
        let span = self.cursor_span();
        span.is_some_and(|(top, bottom, height, first)| top < first || bottom > first + height)
    }

    /// Enter on the list: ticks or unticks an option where several may be, else sends it; on
    /// Send sends the ticked ones; on the note row the box answers the item. A cursor scrolled
    /// out of sight is first brought back, so nothing unseen is sent.
    pub(super) fn pick(&mut self) {
        if self.cursor_unseen() {
            return self.follow_cursor();
        }
        let Some(Answer::Choose {
            options,
            multi_select,
            free_text,
            ..
        }) = self.shown_entry().map(|entry| entry.prompt.answer.clone())
        else {
            return;
        };
        let at = self.item_cursor;
        let note = options.len() + usize::from(free_text);
        let narrow = self.sidebar_layer_open();
        match at {
            at if at < options.len() && multi_select => match self.item_ticks.binary_search(&at) {
                Ok(ticked) => {
                    self.item_ticks.remove(ticked);
                }
                Err(place) => self.item_ticks.insert(place, at),
            },
            at if at < options.len() => self.send_picks(vec![at]),
            at if at < note && narrow => {
                self.notice = Some(NARROW.to_string());
            }
            at if at < note => self.start_answer(),
            _ if self.item_ticks.is_empty() => {
                self.notice = Some("pick at least one option".to_string());
            }
            _ => self.send_picks(self.item_ticks.clone()),
        }
    }

    /// A click at `at` in `rows`, where the shown item draws: the list's row drawn there is
    /// brought wholly into view and picked as Enter picks the cursor's.
    pub(super) fn click_pick(&mut self, rows: Rect, at: Position) {
        let shown = self.shown_entry();
        let Some(entry) = shown.filter(|entry| pickable(&entry.prompt) && rows.contains(at)) else {
            return;
        };
        let last = last_row(&entry.prompt);
        let lines = self.item_lines(entry);
        let cursor = lines.iter().rposition(|(text, _)| text.starts_with(CURSOR));
        let heights: Vec<usize> = lines
            .into_iter()
            .map(|line| wrapped(vec![line], rows.width).len())
            .collect();
        let first = first_diff_row(self.item_scroll, heights.iter().sum(), rows.height);
        let row = first + usize::from(at.y - rows.y);
        let mut end = 0;
        let line = heights.iter().position(|height| {
            end += height;
            end > row
        });
        let picked = line
            .zip(cursor)
            .and_then(|(line, cursor)| (line + self.item_cursor).checked_sub(cursor));
        if let Some(picked) = picked.filter(|&picked| last.is_some_and(|last| picked <= last)) {
            self.item_cursor = picked;
            self.follow_cursor();
            self.pick();
        }
    }

    /// The shown item is answered with the options at `picks`, and the box's text where the box
    /// answers it.
    pub(super) fn send_picks(&mut self, picks: Vec<usize>) {
        let Some(item) = self.shown_entry().map(|entry| entry.prompt.item.clone()) else {
            return;
        };
        if self.says_lost() {
            return;
        }
        let mut text = String::new();
        if self.box_answers_shown() {
            let tab = &mut self.tabs[self.active];
            text = tab.input.sent();
            tab.input.clear();
            tab.answering = None;
        }
        self.clear_picks();
        self.emit(Intent::Reply { item, text, picks });
    }

    /// Whether the box answers the item the Mailbox view shows.
    pub(super) fn box_answers_shown(&self) -> bool {
        let bound = self.tabs[self.active].answering.as_ref();
        let shown = self.shown_entry().map(|entry| &entry.prompt.item);
        shown.is_some_and(|shown| bound.is_some_and(|(item, _)| item == shown))
    }

    /// Whether esc leaves the box's text as the shown item's note: the box holds text for it
    /// and it takes words.
    pub(super) fn note_held(&self) -> bool {
        let takes_words = self.shown_entry().and_then(|entry| note_row(&entry.prompt));
        takes_words.is_some()
            && self.box_answers_shown()
            && !self.tabs[self.active].input.is_empty()
    }

    /// The options the box's answer carries: the ticks of the item the view shows, or last
    /// showed, while the box answers it and it is listed.
    pub(super) fn bound_ticks(&self) -> &[usize] {
        let bound = self.bound_entry().map(|entry| &entry.prompt.item);
        match bound.is_some() && bound == self.shown_item.as_ref() {
            true => &self.item_ticks,
            false => &[],
        }
    }
}

/// The note row of `prompt`'s list, where it takes words.
pub(super) fn note_row(prompt: &Prompt) -> Option<usize> {
    match &prompt.answer {
        Answer::Choose {
            options,
            free_text: true,
            ..
        } if !options.is_empty() => Some(options.len()),
        _ => None,
    }
}

/// The last row the cursor reaches in `prompt`'s list.
fn last_row(prompt: &Prompt) -> Option<usize> {
    let Answer::Choose {
        options,
        multi_select,
        free_text,
        ..
    } = &prompt.answer
    else {
        return None;
    };
    let rows = options.len() + usize::from(*free_text) + usize::from(*multi_select);
    rows.checked_sub(1)
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::Receiver;

    use ratatui::crossterm::event::Event;

    use super::pick_key_row;
    use crate::app::layers::LayerKind;
    use crate::app::App;
    use crate::app::Pane;
    use crate::keys::KeySet::{self, Emacs, Regular, Vim};
    use crate::source::{Answer, Intent, MailboxEntry, Prompt, Update};
    use crate::testing::{
        click_text, drain, entry, find, kinds, press, right_pane, screen, sent, type_text,
        with_mailbox,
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
    fn a_question_with_several_picks_lists_checkboxes_under_a_cursor() {
        let (app, _) = shown(Vim, vec![several()]);
        let pane = right_pane(&app);
        for row in [
            "Choose any that apply",
            "▸ [ ] Stable",
            "  [ ] Beta",
            "  ✎ Add a note",
            "  Send · 0 picked",
        ] {
            assert!(find(&pane, row).is_some(), "{row}");
        }
    }

    #[test]
    fn enter_ticks_and_send_answers_with_the_ticks() {
        for (set, down) in [(Vim, "j"), (Regular, "down"), (Emacs, "ctrl-n")] {
            let (mut app, intended) = shown(set, vec![several()]);
            press(&mut app, "enter");
            press(&mut app, down);
            press(&mut app, down);
            press(&mut app, "enter");
            let pane = right_pane(&app);
            assert!(
                find(&pane, "  [x] Stable").is_some() && find(&pane, "▸ [x] Nightly").is_some(),
                "{set:?}"
            );
            assert!(find(&pane, "Send · 2 picked").is_some(), "{set:?}");
            press(&mut app, down);
            press(&mut app, down);
            press(&mut app, "enter");
            assert_eq!(sent(&intended), [reply(vec![0, 2])], "{set:?}");
            assert!(
                find(&right_pane(&app), "▸ [ ] Stable").is_some(),
                "{set:?}: a sent answer clears the ticks"
            );
        }
    }

    #[test]
    fn enter_unticks_a_ticked_option() {
        let (mut app, intended) = shown(Vim, vec![several()]);
        press(&mut app, "enter j enter k enter");
        assert!(find(&right_pane(&app), "Send · 1 picked").is_some());
        press(&mut app, "j j j j enter");
        assert_eq!(sent(&intended), [reply(vec![1])]);
    }

    #[test]
    fn send_with_nothing_ticked_says_to_pick_one() {
        let (mut app, intended) = shown(Vim, vec![several()]);
        press(&mut app, "j j j j enter");
        assert!(sent(&intended).is_empty());
        assert_eq!(app.notice.as_deref(), Some("pick at least one option"));
    }

    #[test]
    fn a_single_pick_sends_at_once() {
        let (mut app, intended) = shown(Vim, vec![one()]);
        let pane = right_pane(&app);
        assert!(find(&pane, "▸ Stable").is_some());
        assert!(find(&pane, "  ✎ Something else").is_some());
        assert_eq!(find(&pane, "Send ·"), None);
        assert_eq!(find(&pane, "Choose any"), None);
        press(&mut app, "j enter");
        assert_eq!(sent(&intended), [reply(vec![1])]);
    }

    #[test]
    fn the_view_follows_the_cursor() {
        let summary = (1..=12).map(|n| format!("line {n}")).collect::<Vec<_>>();
        let long = "Nightly, for the people who reported the sync stall and want it first";
        let tall = asked("q1", true, &summary.join("\n"), &["Stable", "Beta", long]);
        let (mut app, _) = shown_at(Vim, (132, 20), vec![tall]);
        assert_eq!(find(&right_pane(&app), "Send ·"), None, "the pane is short");
        press(&mut app, "j j j j");
        assert!(find(&right_pane(&app), "▸ Send · 0 picked").is_some());
        press(&mut app, "k k k k");
        assert!(find(&right_pane(&app), "▸ [ ] Stable").is_some());
        press(&mut app, &"k ".repeat(20));
        assert!(find(&right_pane(&app), "! q1 title").is_some());
    }

    #[test]
    fn ticks_belong_to_the_shown_item() {
        let (mut app, _) = shown(Vim, vec![several(), entry("q2", "ask")]);
        press(&mut app, "enter");
        assert!(find(&right_pane(&app), "▸ [x] Stable").is_some());
        press(&mut app, "] [");
        assert!(find(&right_pane(&app), "▸ [ ] Stable").is_some());
    }

    #[test]
    fn ticks_survive_a_mailbox_refresh() {
        let (mut app, _) = shown(Vim, vec![several()]);
        press(&mut app, "enter j");
        app.apply(Update::Mailbox(vec![entry("q0", "ask"), several()]));
        let pane = right_pane(&app);
        assert!(find(&pane, "  [x] Stable").is_some() && find(&pane, "▸ [ ] Beta").is_some());
    }

    #[test]
    fn a_question_without_options_keeps_its_typed_answer() {
        let written = asked("q1", false, "What should ship?", &[]);
        let (mut app, _) = shown(Regular, vec![written]);
        let pane = right_pane(&app);
        assert_eq!(find(&pane, "▸"), None);
        assert!(find(&pane, "type your answer").is_some());
        type_text(&mut app, "hello");
        let answering = app.tabs[0]
            .answering
            .as_ref()
            .map(|(item, _)| item.as_str());
        assert_eq!(answering, Some("q1"));
        assert_eq!(app.tabs[0].input.text(), "hello");
    }

    #[test]
    fn the_pick_key_row_says_which_keys_apply() {
        let several = several().prompt;
        assert_eq!(
            pick_key_row(&several, Vim, false, "d"),
            "  j/k move · enter pick or send   i to type a note"
        );
        assert_eq!(
            pick_key_row(&several, Regular, false, "d"),
            "  ↑/↓ move · enter pick or send   type a note"
        );
        assert_eq!(
            pick_key_row(&several, Emacs, false, "d"),
            "  ctrl-n/p move · enter pick or send   type a note"
        );
        assert_eq!(
            pick_key_row(&one().prompt, Vim, false, "d"),
            "  j/k move · enter sends   i to type your own words"
        );
        assert_eq!(
            pick_key_row(&several, Vim, true, "d"),
            "  j/k move · enter pick or send"
        );
        let skippable = |free_text| Prompt {
            answer: Answer::Choose {
                options: vec!["Stable".to_string()],
                multi_select: true,
                free_text,
                skip: true,
            },
            ..several.clone()
        };
        assert_eq!(
            pick_key_row(&skippable(true), Vim, false, "d"),
            "  j/k move · enter pick or send   i to type a note or skip"
        );
        assert_eq!(
            pick_key_row(&skippable(false), Regular, false, "d"),
            "  ↑/↓ move · enter pick or send   type skip"
        );
        let plain = Prompt {
            answer: Answer::Choose {
                options: vec!["Stable".to_string()],
                multi_select: false,
                free_text: false,
                skip: false,
            },
            dismissable: true,
            ..several
        };
        assert_eq!(
            pick_key_row(&plain, Vim, false, "d"),
            "  j/k move · enter sends   d dismiss"
        );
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
        for (set, start) in [(Vim, "i"), (Regular, ""), (Emacs, "")] {
            let (mut app, intended) = shown(set, vec![several()]);
            press(&mut app, "enter");
            if !start.is_empty() {
                press(&mut app, start);
            }
            type_text(&mut app, "after a day");
            assert!(
                find(&screen(&app), "answering \"q1 title\" · Stable").is_some(),
                "{set:?}"
            );
            assert!(
                find(&right_pane(&app), "▸ ✎ Note: in the box below").is_some(),
                "{set:?}"
            );
            press(&mut app, "enter");
            assert_eq!(sent(&intended), [noted("after a day", vec![0])], "{set:?}");
            assert_eq!(bound(&app), None, "{set:?}");
            assert!(
                find(&right_pane(&app), "▸ [ ] Stable").is_some(),
                "{set:?}: a sent answer clears the ticks"
            );
        }
    }

    #[test]
    fn enter_in_an_empty_box_sends_the_ticks() {
        let (mut app, intended) = shown(Vim, vec![several()]);
        press(&mut app, "enter i enter");
        assert_eq!(sent(&intended), [noted("", vec![0])]);
    }

    #[test]
    fn enter_on_the_note_row_binds_the_box() {
        let (mut app, _) = shown(Vim, vec![several()]);
        press(&mut app, "j j j enter");
        assert_eq!(bound(&app), Some("q1"));
        assert_eq!(
            (app.focus, app.mode),
            (Pane::Agent, crate::app::Mode::Input)
        );
    }

    #[test]
    fn esc_in_the_box_returns_to_the_picks() {
        for (set, start, back) in [
            (Vim, "i", "esc"),
            (Regular, "", "esc"),
            (Emacs, "", "esc"),
            (Emacs, "", "ctrl-g"),
        ] {
            let (mut app, intended) = shown(set, vec![several()]);
            press(&mut app, "enter");
            if !start.is_empty() {
                press(&mut app, start);
            }
            type_text(&mut app, "note");
            press(&mut app, back);
            assert_eq!(app.focus, Pane::Sidebar, "{set:?} {back}");
            assert_eq!(bound(&app), Some("q1"), "{set:?} {back}");
            assert_eq!(app.tabs[0].input.text(), "note", "{set:?} {back}");
            assert!(
                find(&right_pane(&app), "[x] Stable").is_some(),
                "{set:?} {back}"
            );
            let down = if set == Regular { "down" } else { "ctrl-n" };
            press(&mut app, if set == Vim { "j" } else { down });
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
        press(&mut app, "enter i");
        type_text(&mut app, "after a day");
        app.apply(Update::Mailbox(vec![next]));
        assert!(find(&screen(&app), "\"q1 title\" is no longer waiting").is_some());
        let pane = right_pane(&app);
        assert!(find(&pane, "! q2 title").is_some() && find(&pane, "▸ [ ] Stable").is_some());
        assert_eq!(find(&pane, "[x]"), None);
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
        press(&mut app, "enter j j enter i");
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
    fn the_narrow_layer_picks_but_takes_no_note() {
        let (mut app, intended) = with_mailbox(Vim, (100, 36), vec![one()]);
        app.focus_mailbox();
        press(&mut app, "enter");
        drain(&intended);
        let s = screen(&app);
        assert!(find(&s, "j/k move · enter sends   o open").is_some());
        assert_eq!(find(&s, "your own words"), None, "a layer takes no words");
        press(&mut app, "j enter");
        assert_eq!(sent(&intended), [reply(vec![1])]);

        let (mut app, intended) = with_mailbox(Vim, (100, 36), vec![several()]);
        app.focus_mailbox();
        press(&mut app, "enter enter j j j enter");
        assert_eq!(
            app.notice.as_deref(),
            Some("too narrow to write here: widen the pane or open its session")
        );
        assert_eq!(bound(&app), None);
        press(&mut app, "j enter");
        assert_eq!(sent(&intended), [reply(vec![0])]);
    }

    #[test]
    fn ticks_go_with_the_note_when_the_pane_narrows() {
        let (mut app, intended) = shown(Vim, vec![several()]);
        press(&mut app, "enter i");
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
            press(&mut app, "enter");
            press(&mut app, start);
            press(&mut app, "esc");
            assert_eq!((bound(&app), app.focus), (None, Pane::Agent), "{set:?}");
            assert!(
                find(&right_pane(&app), "[x] Stable").is_some(),
                "{set:?}: the ticks stay in the list"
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
    fn enter_first_brings_an_unseen_cursor_into_sight() {
        let summary = (1..=14).map(|n| format!("line {n}")).collect::<Vec<_>>();
        let tall = asked("q1", false, &summary.join("\n"), &CHANNELS);
        let (mut app, intended) = shown_at(Vim, (132, 20), vec![tall]);
        press(&mut app, "j g g");
        assert_eq!(
            find(&right_pane(&app), "▸ "),
            None,
            "the cursor is out of sight"
        );
        press(&mut app, "enter");
        assert!(sent(&intended).is_empty());
        assert!(find(&right_pane(&app), "▸ Beta").is_some());
        press(&mut app, "enter");
        assert_eq!(sent(&intended), [reply(vec![1])]);
    }

    #[test]
    fn showing_the_same_item_again_keeps_its_ticks() {
        let (mut app, _) = shown(Vim, vec![several()]);
        press(&mut app, "enter esc enter");
        assert!(find(&right_pane(&app), "▸ [x] Stable").is_some());
    }

    #[test]
    fn a_click_on_an_option_sends_it() {
        for (size, layers) in [((132, 36), vec![]), ((45, 21), vec![LayerKind::Sidebar])] {
            let ways = asked("q1", false, "Which way?", &["Left", "Right"]);
            let (mut app, intended) = shown_at(Vim, size, vec![ways]);
            assert_eq!(kinds(&app), layers, "{size:?}");
            click_text(&mut app, "  Right");
            assert_eq!(sent(&intended), [reply(vec![1])], "{size:?}");
        }
    }

    #[test]
    fn a_click_ticks_and_sends_where_several_may_be_picked() {
        let (mut app, intended) = shown(Vim, vec![several()]);
        click_text(&mut app, "[ ] Beta");
        assert!(find(&right_pane(&app), "▸ [x] Beta").is_some());
        click_text(&mut app, "[x] Beta");
        assert!(find(&right_pane(&app), "Send · 0 picked").is_some());
        click_text(&mut app, "[ ] Stable");
        click_text(&mut app, "[ ] Nightly");
        assert!(sent(&intended).is_empty());
        click_text(&mut app, "Send · 2 picked");
        assert_eq!(sent(&intended), [reply(vec![0, 2])]);
    }

    #[test]
    fn a_click_on_a_wrapped_option_picks_it() {
        let long = "Nightly, for the people who reported the sync stall";
        let wraps = asked("q1", false, "Which ships?", &["Stable", long, "Beta"]);
        let (mut app, intended) = shown(Vim, vec![wraps]);
        let pane = right_pane(&app);
        let starts = find(&pane, "Nightly,").expect("the option's first line");
        let ends = find(&pane, "stall").expect("the option's last line");
        assert_eq!(ends.0, starts.0 + 1, "the option wraps to two lines");
        click_text(&mut app, "stall");
        assert_eq!(sent(&intended), [reply(vec![1])]);
    }

    /// `entry` asked in a session whose name starts as the cursor's row does.
    fn in_plan(mut entry: MailboxEntry) -> MailboxEntry {
        if let Some(opens) = entry.opens.as_mut() {
            opens.root = "▸ Plan".to_string();
        }
        entry
    }

    #[test]
    fn a_click_picks_under_a_session_named_like_the_cursor() {
        let ways = in_plan(asked("q1", false, "Which way?", &["Left", "Right"]));
        let (mut app, intended) = shown(Vim, vec![ways]);
        assert!(find(&right_pane(&app), "▸ Plan · today").is_some());
        click_text(&mut app, "  Right");
        assert_eq!(sent(&intended), [reply(vec![1])]);
    }

    #[test]
    fn the_cursor_stays_in_view_under_a_session_named_like_the_cursor() {
        let summary = (1..=14).map(|n| format!("line {n}")).collect::<Vec<_>>();
        let tall = in_plan(asked("q1", false, &summary.join("\n"), &CHANNELS));
        let (mut app, intended) = shown_at(Vim, (132, 20), vec![tall]);
        press(&mut app, "j");
        assert!(find(&right_pane(&app), "▸ Beta").is_some());
        press(&mut app, "enter");
        assert_eq!(sent(&intended), [reply(vec![1])]);
    }

    #[test]
    fn a_click_on_an_option_cut_off_at_the_bottom_picks_it() {
        let long = "Nightly, for the people who reported the sync stall";
        for (multi_select, lines) in [(true, 9), (false, 10)] {
            let summary = (1..=lines).map(|n| format!("line {n}")).collect::<Vec<_>>();
            let tall = asked("q1", multi_select, &summary.join("\n"), &["Stable", long]);
            let (mut app, intended) = shown_at(Vim, (132, 20), vec![tall]);
            let pane = right_pane(&app);
            let cut = find(&pane, "Nightly,").is_some() && find(&pane, "stall").is_none();
            assert!(cut, "{multi_select}: the option is cut off at the bottom");
            click_text(&mut app, "Nightly,");
            if multi_select {
                let pane = right_pane(&app);
                assert!(find(&pane, "▸ [x] Nightly,").is_some() && find(&pane, "stall").is_some());
            } else {
                assert_eq!(sent(&intended), [reply(vec![1])]);
            }
        }
    }

    #[test]
    fn a_click_on_a_scrolled_item_picks_the_option_under_it() {
        let summary = (1..=14).map(|n| format!("line {n}")).collect::<Vec<_>>();
        let tall = asked("q1", false, &summary.join("\n"), &CHANNELS);
        let (mut app, intended) = shown_at(Vim, (132, 20), vec![tall]);
        press(&mut app, "j");
        let pane = right_pane(&app);
        assert_eq!(find(&pane, "! q1 title"), None, "the item scrolled");
        click_text(&mut app, "  Stable");
        assert_eq!(sent(&intended), [reply(vec![0])]);
    }

    #[test]
    fn a_click_off_the_options_picks_nothing() {
        let (mut app, intended) = shown(Vim, vec![one()]);
        press(&mut app, "j");
        for off in ["ask · ", "j/k move"] {
            click_text(&mut app, off);
            assert!(sent(&intended).is_empty(), "{off}");
            assert!(find(&right_pane(&app), "▸ Beta").is_some(), "{off}");
        }
    }
}
