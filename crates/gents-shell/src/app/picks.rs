use super::prompt::{dismiss_keys, wrapped};
use super::{stepped, App, By, Pane};
use crate::keys::KeySet;
use crate::layout::sidebar_rows_area;
use crate::sample::Tone;
use crate::source::{Answer, Intent, Prompt};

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

/// How the list is answered with `set`'s keys, or in a Sidebar layer, which takes no words.
pub(super) fn pick_key_row(prompt: &Prompt, set: KeySet, layer: bool) -> String {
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
    if prompt.dismissable {
        row.push_str(dismiss_keys(layer, vim && !layer));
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

    /// The wrapped rows the cursor's row starts and ends at, and the pane's height.
    fn cursor_span(&self) -> Option<(usize, usize, usize)> {
        let pane = self.sidebar_pane()?;
        let rows = self.visible_rows(Pane::Sidebar, sidebar_rows_area(pane, self.view));
        let lines = self.item_lines(self.shown_entry()?);
        let at = lines
            .iter()
            .position(|(text, _)| text.starts_with(CURSOR))?;
        let top = wrapped(lines[..at].to_vec(), rows.width).len();
        let span = wrapped(vec![lines[at].clone()], rows.width).len();
        Some((top, top + span, usize::from(rows.height)))
    }

    /// The view scrolls as little as keeps the cursor's row, wrapped, inside the pane.
    fn follow_cursor(&mut self) {
        let Some((top, bottom, height)) = self.cursor_span() else {
            return;
        };
        self.item_scroll = self.item_scroll.max(bottom.saturating_sub(height)).min(top);
    }

    /// Enter on the list: ticks or unticks an option where several may be, else sends it; on
    /// Send sends the ticked ones; on the note row the box answers the item.
    pub(super) fn pick(&mut self) {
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
        match at {
            at if at < options.len() && multi_select => match self.item_ticks.binary_search(&at) {
                Ok(ticked) => {
                    self.item_ticks.remove(ticked);
                }
                Err(place) => self.item_ticks.insert(place, at),
            },
            at if at < options.len() => self.send_picks(vec![at]),
            at if at < note => self.start_answer(),
            _ if self.item_ticks.is_empty() => {
                self.notice = Some("pick at least one option".to_string());
            }
            _ => self.send_picks(self.item_ticks.clone()),
        }
    }

    /// The shown item is answered with the options at `picks`.
    pub(super) fn send_picks(&mut self, picks: Vec<usize>) {
        let Some(item) = self.shown_entry().map(|entry| entry.prompt.item.clone()) else {
            return;
        };
        if self.says_lost() {
            return;
        }
        self.clear_picks();
        self.emit(Intent::Reply {
            item,
            text: String::new(),
            picks,
        });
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

    use super::pick_key_row;
    use crate::app::App;
    use crate::keys::KeySet::{self, Emacs, Regular, Vim};
    use crate::source::{Answer, Intent, MailboxEntry, Prompt, Update};
    use crate::testing::{drain, entry, find, press, right_pane, sent, type_text, with_mailbox};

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
            pick_key_row(&several, Vim, false),
            "  j/k move · enter pick or send   i to type a note"
        );
        assert_eq!(
            pick_key_row(&several, Regular, false),
            "  ↑/↓ move · enter pick or send   type a note"
        );
        assert_eq!(
            pick_key_row(&several, Emacs, false),
            "  ctrl-n/p move · enter pick or send   type a note"
        );
        assert_eq!(
            pick_key_row(&one().prompt, Vim, false),
            "  j/k move · enter sends   i to type your own words"
        );
        assert_eq!(
            pick_key_row(&several, Vim, true),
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
            pick_key_row(&skippable(true), Vim, false),
            "  j/k move · enter pick or send   i to type a note or skip"
        );
        assert_eq!(
            pick_key_row(&skippable(false), Regular, false),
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
            pick_key_row(&plain, Vim, false),
            "  j/k move · enter sends   n dismiss"
        );
    }
}
