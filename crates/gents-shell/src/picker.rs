//! A list question answered with the arrow keys, a number or a click, drawn below the question.

use std::cell::Cell;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

mod inline;

pub use inline::pick;

/// The most options drawn at once; the rest scroll.
pub(crate) const ROWS: usize = 10;

pub struct Choice {
    pub options: Vec<String>,
    /// The option highlighted first.
    pub default: usize,
    /// Typed text narrows the list. Digits are text then, and no numbers are shown.
    pub narrow: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Picked {
    /// An index into [`Choice::options`].
    Index(usize),
    /// Ctrl-C.
    Cancelled,
    /// Ctrl-D.
    Ended,
}

pub(crate) struct Picker {
    options: Vec<String>,
    default: usize,
    narrow: bool,
    /// The narrowing text, or the number typed so far.
    typed: String,
    /// The options that match `typed`, in list order.
    shown: Vec<usize>,
    /// The highlighted position in `shown`.
    at: usize,
    /// The first position in `shown` drawn. It moves only to keep the highlight drawn, and is
    /// read back by a click on the frame drawn from it.
    top: Cell<usize>,
}

impl Picker {
    pub(crate) fn new(choice: &Choice) -> Self {
        let count = choice.options.len();
        Self {
            options: choice.options.clone(),
            default: choice.default.min(count.saturating_sub(1)),
            narrow: choice.narrow,
            typed: String::new(),
            shown: (0..count).collect(),
            at: choice.default.min(count.saturating_sub(1)),
            top: Cell::new(0),
        }
    }

    pub(crate) fn typed(&self) -> &str {
        &self.typed
    }

    pub(crate) fn shown(&self) -> &[usize] {
        &self.shown
    }

    pub(crate) fn key(&mut self, key: KeyEvent) -> Option<Picked> {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return match key.code {
                KeyCode::Char('c') => Some(Picked::Cancelled),
                KeyCode::Char('d') => Some(Picked::Ended),
                // Enter typed before raw mode starts reaches us as a line feed, which crossterm
                // reads in raw mode as Ctrl+J.
                KeyCode::Char('j') => self.enter(),
                _ => None,
            };
        }
        let last = self.shown.len().saturating_sub(1);
        match key.code {
            KeyCode::Up => self.move_to(self.at.saturating_sub(1)),
            KeyCode::Down => self.move_to((self.at + 1).min(last)),
            KeyCode::Home => self.move_to(0),
            KeyCode::End => self.move_to(last),
            KeyCode::Enter => return self.enter(),
            KeyCode::Backspace => {
                self.typed.pop();
                if self.narrow {
                    self.refilter();
                }
            }
            KeyCode::Esc => {
                self.typed.clear();
                if self.narrow {
                    self.refilter();
                }
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::ALT) => self.char(c),
            _ => {}
        }
        None
    }

    pub(crate) fn click(&self, row: usize, height: usize) -> Option<Picked> {
        let (_, rows) = self.window(height);
        rows.get(row).map(|(index, _)| Picked::Index(*index))
    }

    pub(crate) fn wheel(&mut self, down: bool) {
        let at = match down {
            true => (self.at + 1).min(self.shown.len().saturating_sub(1)),
            false => self.at.saturating_sub(1),
        };
        self.move_to(at);
    }

    /// A paste never picks: a key pasted at a numbered list must not choose for it.
    pub(crate) fn paste(&mut self, text: &str) {
        if self.narrow {
            self.typed.extend(text.chars().filter(|c| !c.is_control()));
            self.refilter();
        }
    }

    /// The first position drawn and, for each of at most `height` rows, its option and whether
    /// it is highlighted.
    pub(crate) fn window(&self, height: usize) -> (usize, Vec<(usize, bool)>) {
        let mut top = self.top.get().min(self.at);
        if height > 0 && self.at >= top + height {
            top = self.at + 1 - height;
        }
        top = top.min(self.shown.len().saturating_sub(height));
        self.top.set(top);
        let rows = self
            .shown
            .iter()
            .enumerate()
            .skip(top)
            .take(height)
            .map(|(at, index)| (*index, at == self.at))
            .collect();
        (top, rows)
    }

    fn move_to(&mut self, at: usize) {
        self.at = at;
        if !self.narrow {
            self.typed.clear();
        }
    }

    fn enter(&self) -> Option<Picked> {
        let exact = self.narrow && !self.typed.is_empty();
        exact
            .then(|| self.options.iter().position(|option| *option == self.typed))
            .flatten()
            .or_else(|| self.shown.get(self.at).copied())
            .map(Picked::Index)
    }

    fn char(&mut self, c: char) {
        if self.narrow {
            self.typed.push(c);
            self.refilter();
            return;
        }
        if !c.is_ascii_digit() {
            return;
        }
        self.typed.push(c);
        if self.number().is_none() {
            self.typed = c.to_string();
        }
        match self.number() {
            Some(number) => self.at = number - 1,
            None => self.typed.clear(),
        }
    }

    /// The typed number, when it names an option.
    fn number(&self) -> Option<usize> {
        self.typed
            .parse()
            .ok()
            .filter(|number| (1..=self.options.len()).contains(number))
    }

    fn refilter(&mut self) {
        let wanted = self.typed.to_lowercase();
        self.shown = (0..self.options.len())
            .filter(|index| self.options[*index].to_lowercase().contains(&wanted))
            .collect();
        self.at = match wanted.is_empty() {
            true => self.default,
            false => 0,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn picker(options: &[&str], default: usize, narrow: bool) -> Picker {
        Picker::new(&Choice {
            options: options.iter().map(|option| option.to_string()).collect(),
            default,
            narrow,
        })
    }

    fn numbered(count: usize, default: usize) -> Picker {
        let options: Vec<String> = (1..=count).map(|n| format!("option {n}")).collect();
        let options: Vec<&str> = options.iter().map(String::as_str).collect();
        picker(&options, default, false)
    }

    fn press(picker: &mut Picker, code: KeyCode) -> Option<Picked> {
        picker.key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn type_text(picker: &mut Picker, text: &str) {
        for c in text.chars() {
            assert_eq!(press(picker, KeyCode::Char(c)), None, "typing {c:?}");
        }
    }

    fn highlighted(picker: &Picker) -> usize {
        let (_, rows) = picker.window(ROWS);
        let (index, _) = rows
            .into_iter()
            .find(|(_, highlighted)| *highlighted)
            .expect("a highlighted row");
        index
    }

    #[test]
    fn starts_on_the_default() {
        let (top, rows) = numbered(4, 2).window(10);
        assert_eq!(top, 0);
        assert_eq!(rows, [(0, false), (1, false), (2, true), (3, false)]);
    }

    #[test]
    fn arrows_move_and_stop_at_the_ends() {
        let mut picker = numbered(3, 0);
        press(&mut picker, KeyCode::Up);
        assert_eq!(highlighted(&picker), 0);
        for _ in 0..3 {
            press(&mut picker, KeyCode::Down);
        }
        assert_eq!(highlighted(&picker), 2);
        press(&mut picker, KeyCode::Home);
        assert_eq!(highlighted(&picker), 0);
        press(&mut picker, KeyCode::End);
        assert_eq!(highlighted(&picker), 2);
    }

    /// The live onboarding run types `4⏎`: a digit that picked at once would hand its Enter to
    /// the next question.
    #[test]
    fn digits_move_the_highlight_and_enter_picks() {
        let mut picker = numbered(4, 0);
        assert_eq!(press(&mut picker, KeyCode::Char('4')), None);
        assert_eq!(highlighted(&picker), 3);
        assert_eq!(press(&mut picker, KeyCode::Enter), Some(Picked::Index(3)));
    }

    #[test]
    fn a_line_feed_picks_like_enter() {
        let mut picker = numbered(4, 0);
        type_text(&mut picker, "4");
        let line_feed = KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL);
        assert_eq!(picker.key(line_feed), Some(Picked::Index(3)));
    }

    #[test]
    fn two_digits_reach_past_nine() {
        let mut picker = numbered(12, 0);
        type_text(&mut picker, "12");
        assert_eq!(press(&mut picker, KeyCode::Enter), Some(Picked::Index(11)));

        let mut picker = numbered(12, 0);
        type_text(&mut picker, "15");
        assert_eq!(highlighted(&picker), 4, "15 is past the end; 5 starts over");
    }

    #[test]
    fn a_click_picks_its_row() {
        assert_eq!(numbered(4, 0).click(2, 10), Some(Picked::Index(2)));
    }

    #[test]
    fn a_click_below_the_options_does_nothing() {
        assert_eq!(numbered(4, 0).click(4, 10), None);
    }

    #[test]
    fn the_window_follows_the_highlight() {
        let (top, rows) = numbered(30, 25).window(10);
        assert!(top >= 16, "top {top}");
        assert_eq!(rows.len(), 10);
        assert!(rows.contains(&(25, true)));
    }

    #[test]
    fn a_click_maps_to_the_scrolled_row() {
        let picker = numbered(30, 25);
        let (_, rows) = picker.window(10);
        assert_eq!(picker.click(0, 10), Some(Picked::Index(rows[0].0)));
        assert_ne!(rows[0].0, 0);
    }

    #[test]
    fn typing_narrows_and_backspace_widens() {
        let mut picker = picker(&["gpt-5", "gpt-5-mini", "o3"], 0, true);
        type_text(&mut picker, "mini");
        assert_eq!(picker.shown(), [1]);
        assert_eq!(picker.typed(), "mini");
        for _ in 0..4 {
            press(&mut picker, KeyCode::Backspace);
        }
        assert_eq!(picker.shown(), [0, 1, 2]);
    }

    #[test]
    fn an_exact_name_wins_over_the_highlight() {
        let mut picker = picker(&["gpt-5", "gpt-5-mini", "o3"], 0, true);
        type_text(&mut picker, "gpt-5");
        press(&mut picker, KeyCode::Down);
        assert_eq!(highlighted(&picker), 1);
        assert_eq!(press(&mut picker, KeyCode::Enter), Some(Picked::Index(0)));
    }

    #[test]
    fn nothing_shown_enter_does_nothing() {
        let mut picker = picker(&["gpt-5", "o3"], 0, true);
        type_text(&mut picker, "zzz");
        assert!(picker.shown().is_empty());
        assert_eq!(press(&mut picker, KeyCode::Enter), None);
    }

    #[test]
    fn digits_are_text_when_narrowing() {
        let mut picker = picker(&["gpt-5", "o3", "gpt-5-mini", "o4"], 0, true);
        type_text(&mut picker, "5");
        assert_eq!(picker.shown(), [0, 2]);
        assert_eq!(picker.typed(), "5");
    }

    #[test]
    fn ctrl_c_cancels_and_ctrl_d_ends() {
        let ctrl = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
        assert_eq!(numbered(3, 0).key(ctrl('c')), Some(Picked::Cancelled));
        assert_eq!(numbered(3, 0).key(ctrl('d')), Some(Picked::Ended));
        assert_eq!(
            picker(&["a"], 0, true).key(ctrl('c')),
            Some(Picked::Cancelled)
        );
    }

    #[test]
    fn a_paste_leaves_a_numbered_list_where_it_was() {
        let mut picker = numbered(5, 1);
        picker.paste("sk-ant-api03-key\n");
        assert_eq!(highlighted(&picker), 1);
        assert_eq!(press(&mut picker, KeyCode::Enter), Some(Picked::Index(1)));
    }

    #[test]
    fn a_paste_narrows_the_model_list_without_its_line_breaks() {
        let mut picker = picker(&["llama-3", "qwen3-8b", "qwen3-32b"], 0, true);
        picker.paste("qwen3\n");
        assert_eq!(picker.typed(), "qwen3");
        assert_eq!(picker.shown(), [1, 2]);
    }
}
