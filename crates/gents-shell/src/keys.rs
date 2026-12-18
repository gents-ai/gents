use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeySet {
    /// Always typing, with one ctrl key per command, as most apps have them.
    Regular,
    Vim,
    Emacs,
}

impl KeySet {
    pub fn name(self) -> &'static str {
        match self {
            KeySet::Regular => "regular",
            KeySet::Vim => "vim",
            KeySet::Emacs => "emacs",
        }
    }
}

/// Sample copy names `esc`, which means back in every key set; emacs people are shown theirs.
pub fn in_key_set(set: KeySet, text: &str) -> String {
    match set {
        KeySet::Emacs => text.replace("esc", "ctrl-g"),
        _ => text.to_string(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyCtx {
    Normal,
    Input,
    Filter,
    Menu,
    SearchLine,
    /// A panel has the keys: a prompt in the conversation, the shown mailbox item, or a
    /// subagent's question that takes no typed text.
    Panel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    Left,
    Down,
    Up,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    None,
    Insert(char),
    Backspace,
    Delete,
    DeleteWord,
    DeleteToStart,
    CursorLeft,
    CursorRight,
    WordLeft,
    WordRight,
    Home,
    End,
    /// A line break in the message box.
    NewLine,
    Submit,
    Back,
    Interrupt,
    /// Stops the tab's running turn, leaving the box as it is.
    Stop,
    EnterInput,
    /// Reads the clipboard's image into the message box.
    PasteImage,
    MoveFocus(Dir),
    NextPane,
    PrevPane,
    /// The jump bar with only its sessions.
    SwitchSession,
    /// The Mailbox list takes the keys, as the jump bar's Mailbox entry gives them.
    OpenMailbox,
    NextSession,
    PrevSession,
    NewSession,
    ClosePane,
    ToggleSessions,
    ToggleSidebar,
    /// ctrl-l: opens or closes the newest line others open under, in the active tab.
    ToggleNewest,
    /// `]` (forward) or `[`: the next or previous mailbox item while its view has the keys, else
    /// in vim `ToggleSidebar` or `ToggleSessions`.
    Bracket(bool),
    OpenBar,
    /// `ctrl-p` in vim outside lists: the jump bar, or up while the slash list is open.
    Palette,
    OpenKeys,
    OpenSearch,
    Next,
    Prev,
    PageUp,
    PageDown,
    /// `gg` in vim, `alt-<` in emacs: the focused pane's first row.
    Top,
    /// `G` in vim, `alt->` in emacs: the focused pane's last row.
    Bottom,
    SearchNext,
    SearchPrev,
    Complete,
    /// Shift-Tab in a form: the field before.
    CompleteBack,
    /// Ctrl-s in a form.
    Save,
    /// A panel's choice, counted from 1.
    Choose(u8),
    /// `d` in a menu: the selected row's other act, beside enter's.
    SecondAct,
    /// `.` in a menu: the selected row's further acts.
    More,
    /// `o`: the shown mailbox item's session.
    OpenSession,
    /// ← or → (right) outside a line: the right panel's diff a third of its width sideways.
    Sideways(bool),
    /// home or end (true) outside a line: the diff's first column, or its longest row's end.
    SidewaysEdge(bool),
    /// `z`: the right panel across the window, or back.
    Expand,
    /// `>` (true) or `<`: the docked right panel two columns wider or narrower.
    Widen(bool),
    /// `=`: the right panel's width back to its default.
    ResetWidth,
    Quit,
}

impl Action {
    /// Changes the text of a line being typed.
    pub fn changes_line(self) -> bool {
        matches!(
            self,
            Action::Insert(_) | Action::Backspace | Action::Delete | Action::DeleteToStart
        )
    }

    /// Changes a line being typed or moves in it, as `LineInput::edit` takes.
    pub fn edits_line(self) -> bool {
        self.changes_line()
            || matches!(
                self,
                Action::CursorLeft
                    | Action::CursorRight
                    | Action::WordLeft
                    | Action::WordRight
                    | Action::Home
                    | Action::End
            )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Prefix {
    CtrlW,
    CtrlX,
    G,
}

pub struct Keymap {
    set: KeySet,
    pending: Option<Prefix>,
}

impl Keymap {
    pub fn new(set: KeySet) -> Keymap {
        Keymap { set, pending: None }
    }

    pub fn set(&self) -> KeySet {
        self.set
    }

    pub fn pending(&self) -> Option<&'static str> {
        self.pending.map(|prefix| match prefix {
            Prefix::CtrlW => "ctrl-w ...",
            Prefix::CtrlX => "ctrl-x ...",
            Prefix::G => "g ...",
        })
    }

    pub fn cancel_pending(&mut self) {
        self.pending = None;
    }

    pub fn map(&mut self, ctx: KeyCtx, key: KeyEvent) -> Action {
        let key = legacy(key);
        if let Some(prefix) = self.pending.take() {
            return Self::chord(prefix, key);
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return self.control(ctx, key.code);
        }
        if key.modifiers.contains(KeyModifiers::ALT) {
            return match key.code {
                KeyCode::Char('x') if self.set == KeySet::Emacs => Action::OpenBar,
                KeyCode::Char('<') if self.set == KeySet::Emacs => Action::Top,
                KeyCode::Char('>') if self.set == KeySet::Emacs => Action::Bottom,
                KeyCode::Char('b') | KeyCode::Left if in_line(ctx) => Action::WordLeft,
                KeyCode::Char('f') | KeyCode::Right if in_line(ctx) => Action::WordRight,
                KeyCode::Backspace if in_line(ctx) => Action::DeleteWord,
                KeyCode::Enter if ctx == KeyCtx::Input => Action::NewLine,
                KeyCode::Up if moves_up(ctx) => Action::MoveFocus(Dir::Up),
                _ => Action::None,
            };
        }
        let regular_search = self.set == KeySet::Regular && ctx == KeyCtx::SearchLine;
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        match key.code {
            KeyCode::Esc => Action::Back,
            KeyCode::F(1) => Action::OpenBar,
            KeyCode::F(6) if shift => Action::PrevPane,
            KeyCode::F(6) => Action::NextPane,
            KeyCode::Enter if shift && ctx == KeyCtx::Input => Action::NewLine,
            KeyCode::Enter if shift && regular_search => Action::SearchPrev,
            KeyCode::Enter if regular_search => Action::SearchNext,
            KeyCode::Enter => Action::Submit,
            KeyCode::Down if regular_search => Action::SearchNext,
            KeyCode::Up if regular_search => Action::SearchPrev,
            KeyCode::Down => Action::Next,
            KeyCode::Up => Action::Prev,
            KeyCode::PageUp if scrolls(ctx) => Action::PageUp,
            KeyCode::PageDown if scrolls(ctx) => Action::PageDown,
            KeyCode::Char(c) => self.character(ctx, c),
            KeyCode::Left | KeyCode::Right | KeyCode::Home | KeyCode::End
                if !in_line(ctx) && key.modifiers.is_empty() =>
            {
                sideways(key.code)
            }
            KeyCode::Tab if matches!(ctx, KeyCtx::Input | KeyCtx::Filter) => Action::Complete,
            KeyCode::BackTab if ctx == KeyCtx::Filter => Action::CompleteBack,
            code if in_line(ctx) => edit_key(code, key.modifiers.contains(KeyModifiers::SUPER)),
            _ => Action::None,
        }
    }

    fn chord(prefix: Prefix, key: KeyEvent) -> Action {
        let KeyCode::Char(c) = key.code else {
            return Action::None;
        };
        if key.modifiers.contains(KeyModifiers::ALT) {
            return Action::None;
        }
        let moves = prefix == Prefix::CtrlW && matches!(c, 'h' | 'j' | 'k' | 'l');
        if key.modifiers.contains(KeyModifiers::CONTROL) && !moves {
            return if prefix == Prefix::CtrlX && c == 'c' {
                Action::Quit
            } else {
                Action::None
            };
        }
        match prefix {
            Prefix::G => match c {
                't' => Action::NextSession,
                'T' => Action::PrevSession,
                'g' => Action::Top,
                's' => Action::SwitchSession,
                'm' => Action::OpenMailbox,
                _ => Action::None,
            },
            Prefix::CtrlW => match c {
                'h' => Action::MoveFocus(Dir::Left),
                'j' => Action::MoveFocus(Dir::Down),
                'k' => Action::MoveFocus(Dir::Up),
                'l' => Action::MoveFocus(Dir::Right),
                'q' => Action::ClosePane,
                '[' => Action::ToggleSessions,
                ']' => Action::ToggleSidebar,
                'w' => Action::NextPane,
                _ => Action::None,
            },
            Prefix::CtrlX => match c {
                'o' => Action::NextPane,
                'b' => Action::SwitchSession,
                'm' => Action::OpenMailbox,
                'n' => Action::NextSession,
                'p' => Action::PrevSession,
                't' => Action::NewSession,
                '0' => Action::ClosePane,
                '[' => Action::ToggleSessions,
                ']' => Action::ToggleSidebar,
                'x' => Action::OpenBar,
                '?' => Action::OpenKeys,
                // As Emacs's scroll-left: the text moves left, so the view moves right.
                '<' => Action::Sideways(true),
                '>' => Action::Sideways(false),
                _ => Action::None,
            },
        }
    }

    fn control(&mut self, ctx: KeyCtx, code: KeyCode) -> Action {
        let (vim, emacs) = (self.set == KeySet::Vim, self.set == KeySet::Emacs);
        let regular = self.set == KeySet::Regular;
        let line = in_line(ctx);
        let c = match code {
            KeyCode::Char(c) => c,
            KeyCode::PageDown if regular => return Action::NextSession,
            KeyCode::PageUp if regular => return Action::PrevSession,
            KeyCode::Enter if ctx == KeyCtx::Input => return Action::NewLine,
            KeyCode::Left if line => return Action::WordLeft,
            KeyCode::Right if line => return Action::WordRight,
            KeyCode::Backspace if line => return Action::DeleteWord,
            KeyCode::Up if moves_up(ctx) => return Action::MoveFocus(Dir::Up),
            _ => return Action::None,
        };
        match c {
            'c' => Action::Interrupt,
            'g' => Action::Back,
            'n' => Action::Next,
            'p' if vim && matches!(ctx, KeyCtx::Normal | KeyCtx::Input | KeyCtx::Panel) => {
                Action::Palette
            }
            'p' if regular && ctx == KeyCtx::Input => Action::Palette,
            'p' if regular && matches!(ctx, KeyCtx::Menu | KeyCtx::Panel) => Action::OpenBar,
            'p' => Action::Prev,
            'a' if line => Action::Home,
            'e' if line => Action::End,
            'u' if line => Action::DeleteToStart,
            // Raw mode reads a line feed as ctrl-j, in every terminal.
            'j' if ctx == KeyCtx::Input => Action::NewLine,
            'w' if !emacs && matches!(ctx, KeyCtx::Input | KeyCtx::SearchLine) => {
                Action::DeleteWord
            }
            'w' if vim => self.wait_for(Prefix::CtrlW),
            'x' if emacs => self.wait_for(Prefix::CtrlX),
            's' if ctx == KeyCtx::Filter => Action::Save,
            's' if emacs && matches!(ctx, KeyCtx::Input | KeyCtx::Panel) => Action::OpenSearch,
            's' if emacs && ctx == KeyCtx::SearchLine => Action::SearchNext,
            'r' if emacs && ctx == KeyCtx::SearchLine => Action::SearchPrev,
            'f' if regular && matches!(ctx, KeyCtx::Input | KeyCtx::Panel) => Action::OpenSearch,
            'o' if regular => Action::SwitchSession,
            'y' if regular => Action::OpenMailbox,
            't' if regular => Action::NewSession,
            'b' if regular => Action::ToggleSessions,
            'r' if regular => Action::ToggleSidebar,
            'q' if regular => Action::Quit,
            'l' if matches!(ctx, KeyCtx::Normal | KeyCtx::Input | KeyCtx::Panel) => {
                Action::ToggleNewest
            }
            // A terminal's paste carries no image, so the app reads the clipboard itself.
            'v' if !matches!(ctx, KeyCtx::Filter | KeyCtx::SearchLine) => Action::PasteImage,
            _ => Action::None,
        }
    }

    fn character(&mut self, ctx: KeyCtx, c: char) -> Action {
        match (ctx, c) {
            (KeyCtx::Input | KeyCtx::Filter | KeyCtx::SearchLine, _) => Action::Insert(c),
            (KeyCtx::Panel, '0'..='9') => Action::Choose(c as u8 - b'0'),
            (KeyCtx::Menu, '1'..='9') => Action::Choose(c as u8 - b'0'),
            (KeyCtx::Panel, _) if self.set == KeySet::Vim => self.character(KeyCtx::Normal, c),
            (KeyCtx::Panel, _) => Action::Insert(c),
            (KeyCtx::Normal, 'i') => Action::EnterInput,
            (KeyCtx::Menu, 'i') if self.set == KeySet::Vim => Action::EnterInput,
            (KeyCtx::Normal, 'g') => self.wait_for(Prefix::G),
            (KeyCtx::Normal, 'h') => Action::MoveFocus(Dir::Left),
            (KeyCtx::Normal, 'l') => Action::MoveFocus(Dir::Right),
            // A layer has no panes beside it: over the right pane's, h and l scroll its diff.
            (KeyCtx::Menu, 'h') if self.set == KeySet::Vim => Action::Sideways(false),
            (KeyCtx::Menu, 'l') if self.set == KeySet::Vim => Action::Sideways(true),
            (KeyCtx::Normal | KeyCtx::Menu, '[') if self.set == KeySet::Vim => {
                Action::Bracket(false)
            }
            (KeyCtx::Normal | KeyCtx::Menu, ']') if self.set == KeySet::Vim => {
                Action::Bracket(true)
            }
            (KeyCtx::Normal, '/') => Action::OpenSearch,
            (KeyCtx::Normal, '?') => Action::OpenKeys,
            (KeyCtx::Normal, 'n') => Action::SearchNext,
            (KeyCtx::Normal, 'N') => Action::SearchPrev,
            (KeyCtx::Normal, 'G') => Action::Bottom,
            (KeyCtx::Normal | KeyCtx::Menu, 's') if self.set == KeySet::Vim => Action::Stop,
            (KeyCtx::Normal | KeyCtx::Menu, 'd') => Action::SecondAct,
            (KeyCtx::Normal | KeyCtx::Menu, 'o') => Action::OpenSession,
            (KeyCtx::Menu, '.') => Action::More,
            (KeyCtx::Normal, ':') => Action::OpenBar,
            (KeyCtx::Menu, ':') if self.set == KeySet::Vim => Action::OpenBar,
            (KeyCtx::Normal | KeyCtx::Menu, 'j') => Action::Next,
            (KeyCtx::Normal | KeyCtx::Menu, 'k') => Action::Prev,
            (KeyCtx::Normal | KeyCtx::Menu, c) => panel_key(c).unwrap_or(Action::None),
        }
    }

    fn wait_for(&mut self, prefix: Prefix) -> Action {
        self.pending = Some(prefix);
        Action::None
    }
}

/// Without the keyboard protocol, ctrl-m, ctrl-i and ctrl-[ are enter's, tab's and esc's own
/// bytes; with it they arrive as themselves, and keep meaning those keys.
fn legacy(key: KeyEvent) -> KeyEvent {
    let code = match key.code {
        _ if key.modifiers != KeyModifiers::CONTROL => return key,
        KeyCode::Char('m') => KeyCode::Enter,
        KeyCode::Char('i') => KeyCode::Tab,
        KeyCode::Char('[') => KeyCode::Esc,
        _ => return key,
    };
    KeyEvent::new(code, KeyModifiers::NONE)
}

/// Ctrl-↑ and alt-↑ move up from the message box, except in a filter, the search line or a
/// panel.
fn moves_up(ctx: KeyCtx) -> bool {
    matches!(ctx, KeyCtx::Normal | KeyCtx::Input | KeyCtx::Menu)
}

/// Page keys scroll what has the keys.
fn scrolls(ctx: KeyCtx) -> bool {
    matches!(
        ctx,
        KeyCtx::Normal | KeyCtx::Input | KeyCtx::Menu | KeyCtx::Panel
    )
}

/// A box that takes typed text. macOS terminals send readline keys for Cmd-Backspace and
/// Cmd or Option with the arrows (Ghostty's defaults), so those edit it in every key set, as
/// those keys themselves do where the terminal reports them.
pub fn in_line(ctx: KeyCtx) -> bool {
    matches!(ctx, KeyCtx::Input | KeyCtx::Filter | KeyCtx::SearchLine)
}

/// ← and →, home and end, where no line takes them: the right panel's diff sideways.
fn sideways(code: KeyCode) -> Action {
    match code {
        KeyCode::Left => Action::Sideways(false),
        KeyCode::Right => Action::Sideways(true),
        KeyCode::Home => Action::SidewaysEdge(false),
        KeyCode::End => Action::SidewaysEdge(true),
        _ => Action::None,
    }
}

/// The right panel's keys for its width and size, the same in every key set: in regular and
/// emacs they type text, so the shell reads them so only while the panel has the keys.
pub fn panel_key(c: char) -> Option<Action> {
    match c {
        'z' => Some(Action::Expand),
        '<' => Some(Action::Widen(false)),
        '>' => Some(Action::Widen(true)),
        '=' => Some(Action::ResetWidth),
        _ => None,
    }
}

/// The edit keys the right panel reads as its own while it has the keys and no line does.
pub fn panel_action(action: Action) -> Option<Action> {
    match action {
        Action::Insert(c) => panel_key(c),
        Action::CursorLeft => Some(Action::Sideways(false)),
        Action::CursorRight => Some(Action::Sideways(true)),
        Action::Home => Some(Action::SidewaysEdge(false)),
        Action::End => Some(Action::SidewaysEdge(true)),
        _ => None,
    }
}

/// With Cmd, the arrows and Backspace take the line, as in macOS text boxes.
fn edit_key(code: KeyCode, cmd: bool) -> Action {
    match code {
        KeyCode::Backspace if cmd => Action::DeleteToStart,
        KeyCode::Left if cmd => Action::Home,
        KeyCode::Right if cmd => Action::End,
        KeyCode::Backspace => Action::Backspace,
        KeyCode::Delete => Action::Delete,
        KeyCode::Left => Action::CursorLeft,
        KeyCode::Right => Action::CursorRight,
        KeyCode::Home => Action::Home,
        KeyCode::End => Action::End,
        _ => Action::None,
    }
}

#[cfg(test)]
mod tests {
    use super::Action as A;
    use super::KeyCtx::{Filter, Input, Menu, Normal, Panel, SearchLine};
    use super::*;
    use crate::testing::keys;

    #[rustfmt::skip]
    const VIM: &[(KeyCtx, &str, Action)] = &[
        (Normal, "i", A::EnterInput), (Normal, "ctrl-w h", A::MoveFocus(Dir::Left)), (Normal, "ctrl-w j", A::MoveFocus(Dir::Down)),
        (Normal, "ctrl-w k", A::MoveFocus(Dir::Up)), (Normal, "ctrl-w l", A::MoveFocus(Dir::Right)), (Normal, "g t", A::NextSession), (Normal, "g T", A::PrevSession),
        (Normal, "ctrl-w q", A::ClosePane), (Normal, "ctrl-w [", A::ToggleSessions), (Normal, "ctrl-w ]", A::ToggleSidebar),
        (Normal, ":", A::OpenBar), (Normal, "/", A::OpenSearch), (Normal, "?", A::OpenKeys),
        (Normal, "j", A::Next), (Normal, "k", A::Prev), (Normal, "ctrl-n", A::Next), (Normal, "ctrl-p", A::Palette), (Normal, "down", A::Next), (Normal, "up", A::Prev),
        (Normal, "h", A::MoveFocus(Dir::Left)), (Normal, "l", A::MoveFocus(Dir::Right)),
        (Normal, "[", A::Bracket(false)), (Normal, "]", A::Bracket(true)), (Menu, "[", A::Bracket(false)), (Menu, "]", A::Bracket(true)),
        (Input, "ctrl-p", A::Palette), (Input, "h", A::Insert('h')), (Input, "[", A::Insert('[')), (Filter, "]", A::Insert(']')),
        (Menu, "ctrl-p", A::Prev), (Filter, "ctrl-p", A::Prev), (SearchLine, "ctrl-p", A::Prev),
        (Normal, "enter", A::Submit), (Normal, "esc", A::Back), (Normal, "ctrl-g", A::Back), (Normal, "ctrl-c", A::Interrupt),
        (Normal, "n", A::SearchNext), (Normal, "N", A::SearchPrev), (Normal, "y", A::None), (Normal, "a", A::None), (Normal, "2", A::None), (Normal, "s", A::Stop),
        (Normal, "d", A::SecondAct), (Normal, "o", A::OpenSession), (Menu, "o", A::OpenSession),
        (Input, "x", A::Insert('x')), (Input, "T", A::Insert('T')), (Input, "/", A::Insert('/')), (Input, "bs", A::Backspace), (Input, "enter", A::Submit), (Input, "esc", A::Back),
        (Input, "tab", A::Complete), (Input, "ctrl-c", A::Interrupt), (Input, "ctrl-w", A::DeleteWord), (Input, "ctrl-n", A::Next), (Input, "left", A::CursorLeft),
        (Input, "right", A::CursorRight), (Input, "home", A::Home), (Input, "end", A::End), (Input, "del", A::Delete),
        (Menu, "j", A::Next), (Menu, "k", A::Prev), (Menu, ":", A::OpenBar), (Menu, "d", A::SecondAct), (Menu, ".", A::More), (Menu, "enter", A::Submit), (Menu, "esc", A::Back), (Menu, "ctrl-w l", A::MoveFocus(Dir::Right)),
        (Menu, "ctrl-c", A::Interrupt), (Menu, "ctrl-w ]", A::ToggleSidebar), (Filter, "j", A::Insert('j')), (Filter, "bs", A::Backspace), (Filter, "ctrl-c", A::Interrupt), (Filter, "ctrl-n", A::Next), (Filter, "ctrl-p", A::Prev), (Filter, "up", A::Prev),
        (Filter, "ctrl-w h", A::MoveFocus(Dir::Left)), (Filter, "enter", A::Submit), (Filter, "tab", A::Complete),
        (Filter, "shift-tab", A::CompleteBack), (Filter, "ctrl-s", A::Save), (Input, "shift-tab", A::None), (Input, "ctrl-s", A::None), (Menu, "ctrl-s", A::None),
        (Normal, "ctrl-w ctrl-h", A::MoveFocus(Dir::Left)), (Normal, "ctrl-w ctrl-j", A::MoveFocus(Dir::Down)), (Normal, "ctrl-w ctrl-k", A::MoveFocus(Dir::Up)), (Normal, "ctrl-w ctrl-l", A::MoveFocus(Dir::Right)),
        (Normal, "ctrl-w ctrl-q", A::None), (Menu, "ctrl-w ctrl-l", A::MoveFocus(Dir::Right)), (Filter, "ctrl-w ctrl-h", A::MoveFocus(Dir::Left)), (Input, "ctrl-a", A::Home), (Input, "ctrl-e", A::End),
        (SearchLine, "x", A::Insert('x')), (SearchLine, "bs", A::Backspace), (SearchLine, "ctrl-c", A::Interrupt), (SearchLine, "enter", A::Submit), (SearchLine, "esc", A::Back), (SearchLine, "ctrl-g", A::Back), (SearchLine, "ctrl-w", A::DeleteWord),
        (Input, "ctrl-u", A::DeleteToStart), (Filter, "ctrl-u", A::DeleteToStart), (SearchLine, "ctrl-u", A::DeleteToStart), (Filter, "ctrl-a", A::Home), (Filter, "ctrl-e", A::End), (SearchLine, "ctrl-a", A::Home), (SearchLine, "ctrl-e", A::End),
        (Input, "alt-b", A::WordLeft), (Input, "alt-f", A::WordRight), (Filter, "alt-b", A::WordLeft), (Filter, "alt-f", A::WordRight), (SearchLine, "alt-b", A::WordLeft), (SearchLine, "alt-f", A::WordRight),
        (Normal, "ctrl-u", A::None), (Normal, "ctrl-a", A::None), (Normal, "ctrl-e", A::None), (Menu, "ctrl-u", A::None), (Normal, "alt-b", A::None), (Menu, "alt-f", A::None),
        (Menu, "pgup", A::PageUp), (Menu, "pgdn", A::PageDown), (Filter, "pgup", A::None), (Menu, "s", A::Stop),
        (Normal, "ctrl-m", A::Submit), (Normal, "ctrl-[", A::Back), (Normal, "ctrl-i", A::None), (Normal, "ctrl-w ctrl-m", A::None),
        (Normal, "shift-enter", A::Submit), (Normal, "ctrl-j", A::None), (Normal, "alt-left", A::None), (Normal, "super-left", A::None), (Normal, "ctrl-bs", A::None),
        (Normal, "g g", A::Top), (Normal, "G", A::Bottom), (Input, "G", A::Insert('G')), (Menu, "G", A::None),
        (Normal, "ctrl-l", A::ToggleNewest),
        (Normal, "g s", A::SwitchSession), (Normal, "g m", A::OpenMailbox), (Normal, "ctrl-w w", A::NextPane), (Menu, "ctrl-w w", A::NextPane), (Filter, "ctrl-w w", A::NextPane),
        (Normal, "f6", A::NextPane), (Normal, "shift-f6", A::PrevPane), (Normal, "f1", A::OpenBar), (Input, "f6", A::NextPane), (Input, "f1", A::OpenBar),
        (SearchLine, "shift-enter", A::Submit), (SearchLine, "ctrl-m", A::Submit),
        (Panel, "j", A::Next), (Panel, "k", A::Prev), (Panel, "1", A::Choose(1)), (Panel, "9", A::Choose(9)), (Panel, "d", A::SecondAct), (Panel, "o", A::OpenSession),
        (Panel, "]", A::Bracket(true)), (Panel, "[", A::Bracket(false)), (Panel, "i", A::EnterInput), (Panel, "y", A::None), (Panel, "esc", A::Back), (Panel, "enter", A::Submit),
        (Panel, "g t", A::NextSession), (Panel, "ctrl-w l", A::MoveFocus(Dir::Right)), (Panel, "ctrl-p", A::Palette), (Panel, "0", A::Choose(0)),
    ];

    /// The message box's line breaks, every line's text-editing keys and the fold key, the same in
    /// each set.
    #[rustfmt::skip]
    const EVERY_SET: &[(KeyCtx, &str, Action)] = &[
        (Input, "shift-enter", A::NewLine), (Input, "alt-enter", A::NewLine), (Input, "ctrl-enter", A::NewLine), (Input, "ctrl-j", A::NewLine),
        (Filter, "shift-enter", A::Submit), (Menu, "shift-enter", A::Submit),
        (Filter, "ctrl-j", A::None), (SearchLine, "ctrl-j", A::None), (Menu, "ctrl-j", A::None), (Filter, "alt-enter", A::None), (SearchLine, "ctrl-enter", A::None),
        (Input, "alt-left", A::WordLeft), (Input, "alt-right", A::WordRight), (Input, "ctrl-left", A::WordLeft), (Input, "ctrl-right", A::WordRight),
        (Input, "super-left", A::Home), (Input, "super-right", A::End), (Input, "alt-bs", A::DeleteWord), (Input, "ctrl-bs", A::DeleteWord), (Input, "super-bs", A::DeleteToStart),
        (Input, "ctrl-up", A::MoveFocus(Dir::Up)), (Input, "alt-up", A::MoveFocus(Dir::Up)), (Normal, "ctrl-up", A::MoveFocus(Dir::Up)), (Normal, "alt-up", A::MoveFocus(Dir::Up)),
        (Menu, "ctrl-up", A::MoveFocus(Dir::Up)), (Menu, "alt-up", A::MoveFocus(Dir::Up)), (Filter, "ctrl-up", A::None), (Filter, "alt-up", A::None),
        (SearchLine, "ctrl-up", A::None), (Panel, "ctrl-up", A::None), (Panel, "alt-up", A::None),
        (Filter, "alt-left", A::WordLeft), (Filter, "alt-right", A::WordRight), (Filter, "ctrl-left", A::WordLeft), (Filter, "ctrl-right", A::WordRight),
        (Filter, "super-left", A::Home), (Filter, "super-right", A::End), (Filter, "alt-bs", A::DeleteWord), (Filter, "ctrl-bs", A::DeleteWord), (Filter, "super-bs", A::DeleteToStart),
        (SearchLine, "alt-left", A::WordLeft), (SearchLine, "alt-right", A::WordRight), (SearchLine, "ctrl-left", A::WordLeft), (SearchLine, "ctrl-right", A::WordRight),
        (SearchLine, "super-left", A::Home), (SearchLine, "super-right", A::End), (SearchLine, "alt-bs", A::DeleteWord), (SearchLine, "ctrl-bs", A::DeleteWord), (SearchLine, "super-bs", A::DeleteToStart),
        (Input, "home", A::Home), (Input, "end", A::End), (Input, "ctrl-a", A::Home), (Input, "ctrl-e", A::End), (Input, "ctrl-u", A::DeleteToStart), (Input, "alt-b", A::WordLeft), (Input, "alt-f", A::WordRight),
        (Menu, "alt-left", A::None), (Menu, "ctrl-right", A::None), (Menu, "super-left", A::None), (Menu, "ctrl-bs", A::None), (Menu, "super-bs", A::None),
        (Input, "ctrl-[", A::Back), (Filter, "ctrl-[", A::Back), (Menu, "ctrl-[", A::Back), (SearchLine, "ctrl-[", A::Back),
        (Input, "ctrl-m", A::Submit), (Filter, "ctrl-m", A::Submit), (Menu, "ctrl-m", A::Submit),
        (Input, "f6", A::NextPane), (Input, "shift-f6", A::PrevPane), (Input, "f1", A::OpenBar), (Menu, "f6", A::NextPane), (Menu, "shift-f6", A::PrevPane), (Filter, "f1", A::OpenBar),
        (Panel, "f6", A::NextPane), (Panel, "shift-f6", A::PrevPane), (Panel, "f1", A::OpenBar), (Panel, "up", A::Prev), (Panel, "down", A::Next), (Panel, "pgup", A::PageUp),
        (Panel, "1", A::Choose(1)), (Panel, "9", A::Choose(9)),
        (Panel, "enter", A::Submit), (Panel, "ctrl-g", A::Back), (Panel, "ctrl-c", A::Interrupt), (Panel, "ctrl-a", A::None), (Panel, "tab", A::None),
        (Input, "ctrl-i", A::Complete), (Filter, "ctrl-i", A::Complete), (Menu, "ctrl-i", A::None), (SearchLine, "ctrl-i", A::None),
        (Input, "ctrl-l", A::ToggleNewest), (Filter, "ctrl-l", A::None), (SearchLine, "ctrl-l", A::None), (Menu, "ctrl-l", A::None),
    ];

    #[rustfmt::skip]
    const EMACS: &[(KeyCtx, &str, Action)] = &[
        (Input, "x", A::Insert('x')), (Input, "y", A::Insert('y')), (Input, "/", A::Insert('/')), (Input, "ctrl-x o", A::NextPane), (Input, "ctrl-x n", A::NextSession), (Input, "ctrl-x p", A::PrevSession),
        (Input, "ctrl-x t", A::NewSession), (Input, "ctrl-x 0", A::ClosePane), (Input, "ctrl-x [", A::ToggleSessions), (Input, "ctrl-x ]", A::ToggleSidebar),
        (Input, "alt-x", A::OpenBar), (Input, "ctrl-x x", A::OpenBar), (Input, "ctrl-s", A::OpenSearch), (Input, "ctrl-x ?", A::OpenKeys), (Input, "ctrl-g", A::Back), (Input, "esc", A::Back),
        (Input, "ctrl-n", A::Next), (Input, "ctrl-p", A::Prev), (Input, "enter", A::Submit), (Input, "ctrl-x ctrl-c", A::Quit), (Input, "ctrl-c", A::Interrupt), (Input, "tab", A::Complete),
        (Menu, "ctrl-n", A::Next), (Menu, "alt-x", A::OpenBar), (Menu, "ctrl-x x", A::OpenBar), (Menu, "ctrl-x o", A::NextPane), (Menu, "d", A::SecondAct), (Menu, ".", A::More), (Menu, "ctrl-g", A::Back),
        (Menu, "esc", A::Back), (Menu, "ctrl-x ]", A::ToggleSidebar), (Menu, "ctrl-x ctrl-c", A::Quit),
        (Filter, "j", A::Insert('j')), (Filter, "ctrl-n", A::Next), (Filter, "tab", A::Complete), (Filter, "ctrl-x o", A::NextPane), (Filter, "ctrl-x ctrl-c", A::Quit), (Filter, "alt-x", A::OpenBar), (Filter, "ctrl-x x", A::OpenBar),
        (Filter, "shift-tab", A::CompleteBack), (Filter, "ctrl-s", A::Save), (Menu, "ctrl-s", A::None),
        (SearchLine, "ctrl-s", A::SearchNext), (SearchLine, "ctrl-r", A::SearchPrev), (SearchLine, "enter", A::Submit), (SearchLine, "ctrl-g", A::Back), (SearchLine, "ctrl-x ctrl-c", A::Quit), (SearchLine, "alt-x", A::OpenBar), (SearchLine, "ctrl-x x", A::OpenBar),
        (Input, "ctrl-a", A::Home), (Input, "ctrl-e", A::End), (Filter, "ctrl-a", A::Home), (Filter, "ctrl-e", A::End), (Menu, "ctrl-a", A::None), (Input, "ctrl-w", A::None),
        (Input, "ctrl-u", A::DeleteToStart), (Filter, "ctrl-u", A::DeleteToStart), (SearchLine, "ctrl-u", A::DeleteToStart), (SearchLine, "ctrl-a", A::Home), (SearchLine, "ctrl-e", A::End),
        (Input, "alt-b", A::WordLeft), (Input, "alt-f", A::WordRight), (Filter, "alt-b", A::WordLeft), (Filter, "alt-f", A::WordRight), (SearchLine, "alt-b", A::WordLeft), (SearchLine, "alt-f", A::WordRight),
        (Menu, "ctrl-u", A::None), (Menu, "alt-b", A::None), (Menu, "alt-f", A::None),
        (Input, "alt-<", A::Top), (Input, "alt->", A::Bottom), (Input, "<", A::Insert('<')),
        (Input, "ctrl-x b", A::SwitchSession), (Menu, "ctrl-x b", A::SwitchSession), (Filter, "ctrl-x b", A::SwitchSession),
        (Input, "ctrl-x m", A::OpenMailbox), (Menu, "ctrl-x m", A::OpenMailbox), (Filter, "ctrl-x m", A::OpenMailbox),
        (SearchLine, "shift-enter", A::Submit), (SearchLine, "ctrl-m", A::Submit),
        (Panel, "ctrl-g", A::Back), (Panel, "esc", A::Back), (Panel, "x", A::Insert('x')), (Panel, "j", A::Insert('j')), (Panel, "ctrl-x o", A::NextPane), (Panel, "ctrl-s", A::OpenSearch),
        (Panel, "d", A::Insert('d')), (Panel, "o", A::Insert('o')), (Panel, "]", A::Insert(']')), (Panel, "[", A::Insert('[')),
        (Panel, "ctrl-n", A::Next), (Panel, "ctrl-p", A::Prev), (Panel, "alt-x", A::OpenBar),
    ];

    #[rustfmt::skip]
    const REGULAR: &[(KeyCtx, &str, Action)] = &[
        (Input, "x", A::Insert('x')), (Input, "?", A::Insert('?')), (Input, "/", A::Insert('/')), (Input, "enter", A::Submit), (Input, "esc", A::Back), (Input, "ctrl-c", A::Interrupt), (Input, "tab", A::Complete),
        (Input, "ctrl-p", A::Palette), (Menu, "ctrl-p", A::OpenBar), (Filter, "ctrl-p", A::Prev), (Filter, "ctrl-n", A::Next),
        (Input, "ctrl-f", A::OpenSearch), (Menu, "ctrl-f", A::None),
        (SearchLine, "down", A::SearchNext), (SearchLine, "up", A::SearchPrev), (SearchLine, "enter", A::SearchNext), (SearchLine, "shift-enter", A::SearchPrev),
        (SearchLine, "ctrl-m", A::SearchNext), (SearchLine, "esc", A::Back), (SearchLine, "x", A::Insert('x')),
        (Input, "ctrl-o", A::SwitchSession), (Menu, "ctrl-o", A::SwitchSession), (Filter, "ctrl-o", A::SwitchSession),
        (Input, "ctrl-y", A::OpenMailbox), (Menu, "ctrl-y", A::OpenMailbox), (Filter, "ctrl-y", A::OpenMailbox),
        (Input, "alt-o", A::None), (Menu, "alt-o", A::None), (Filter, "alt-o", A::None),
        (Input, "ctrl-t", A::NewSession), (Input, "ctrl-pgdn", A::NextSession), (Input, "ctrl-pgup", A::PrevSession), (Menu, "ctrl-pgdn", A::NextSession),
        (Input, "ctrl-b", A::ToggleSessions), (Input, "ctrl-r", A::ToggleSidebar), (Menu, "ctrl-b", A::ToggleSessions), (Menu, "ctrl-r", A::ToggleSidebar),
        (Input, "ctrl-q", A::Quit), (Menu, "ctrl-q", A::Quit), (Filter, "ctrl-q", A::Quit),
        (Input, "up", A::Prev), (Input, "down", A::Next), (Input, "pgup", A::PageUp), (Input, "pgdn", A::PageDown), (Menu, "pgup", A::PageUp),
        (Menu, "up", A::Prev), (Menu, "down", A::Next), (Menu, "enter", A::Submit), (Menu, "esc", A::Back), (Menu, "d", A::SecondAct), (Menu, ".", A::More), (Menu, ":", A::None), (Menu, "[", A::None),
        (Input, "ctrl-a", A::Home), (Input, "ctrl-e", A::End), (Input, "ctrl-u", A::DeleteToStart), (Input, "ctrl-w", A::DeleteWord), (SearchLine, "ctrl-w", A::DeleteWord), (Input, "alt-b", A::WordLeft), (Input, "alt-f", A::WordRight),
        (Filter, "ctrl-s", A::Save), (Filter, "shift-tab", A::CompleteBack), (Input, "ctrl-x", A::None), (Input, "alt-x", A::None), (Input, "ctrl-s", A::None),
        (Panel, "esc", A::Back), (Panel, "x", A::Insert('x')), (Panel, "j", A::Insert('j')), (Panel, "?", A::Insert('?')), (Panel, "ctrl-p", A::OpenBar), (Panel, "ctrl-f", A::OpenSearch),
        (Panel, "d", A::Insert('d')), (Panel, "o", A::Insert('o')), (Panel, "]", A::Insert(']')), (Panel, "[", A::Insert('[')),
        (Panel, "ctrl-o", A::SwitchSession), (Panel, "ctrl-l", A::ToggleNewest), (Panel, "shift-enter", A::Submit),
    ];

    /// Earlier keys of a sequence return `None`; the action comes from the last.
    fn check(set: KeySet, table: &[(KeyCtx, &str, Action)]) {
        for &(ctx, sequence, want) in table {
            let mut map = Keymap::new(set);
            let events = keys(sequence);
            let (last, first) = events.split_last().expect("a key");
            for key in first {
                assert_eq!(map.map(ctx, *key), A::None, "{ctx:?} {sequence}");
            }
            assert_eq!(map.map(ctx, *last), want, "{ctx:?} {sequence}");
        }
    }

    fn map_all(map: &mut Keymap, ctx: KeyCtx, sequence: &str) -> Vec<Action> {
        keys(sequence)
            .into_iter()
            .map(|key| map.map(ctx, key))
            .collect()
    }

    #[test]
    fn vim_table() {
        check(KeySet::Vim, VIM);
        check(KeySet::Vim, EVERY_SET);
    }

    #[test]
    fn emacs_table() {
        check(KeySet::Emacs, EMACS);
        check(KeySet::Emacs, EVERY_SET);
    }

    #[test]
    fn regular_table() {
        check(KeySet::Regular, REGULAR);
        check(KeySet::Regular, EVERY_SET);
    }

    #[test]
    fn unknown_second_key_cancels_the_chord() {
        let mut map = Keymap::new(KeySet::Vim);
        assert_eq!(
            map_all(&mut map, Normal, "ctrl-w x j"),
            [A::None, A::None, A::Next]
        );
        assert_eq!(
            map_all(&mut map, Normal, "g x j"),
            [A::None, A::None, A::Next]
        );
        assert_eq!(map_all(&mut map, Normal, "ctrl-w esc"), [A::None, A::None]);
        assert_eq!(
            map_all(&mut map, Normal, "ctrl-x o j"),
            [A::None, A::OpenSession, A::Next]
        );

        let mut map = Keymap::new(KeySet::Emacs);
        assert_eq!(
            map_all(&mut map, Input, "ctrl-x z x"),
            [A::None, A::None, A::Insert('x')]
        );
    }

    #[test]
    fn chord_prefix_has_no_timeout() {
        let mut map = Keymap::new(KeySet::Vim);
        assert_eq!(map.map(Normal, keys("ctrl-w")[0]), A::None);
        // No clock in `Keymap`: the prefix waits however long the next key takes.
        assert_eq!(map.map(Normal, keys("h")[0]), A::MoveFocus(Dir::Left));
    }

    #[test]
    fn a_pending_prefix_is_named_until_the_next_key() {
        let mut map = Keymap::new(KeySet::Vim);
        assert_eq!(map.pending(), None);
        map.map(Normal, keys("ctrl-w")[0]);
        assert_eq!(map.pending(), Some("ctrl-w ..."));
        map.map(Normal, keys("z")[0]);
        assert_eq!(map.pending(), None);
        map.map(Normal, keys("g")[0]);
        assert_eq!(map.pending(), Some("g ..."));

        let mut map = Keymap::new(KeySet::Vim);
        map.map(Input, keys("ctrl-w")[0]);
        assert_eq!(map.pending(), None);

        let mut map = Keymap::new(KeySet::Emacs);
        map.map(Input, keys("ctrl-x")[0]);
        assert_eq!(map.pending(), Some("ctrl-x ..."));
    }

    #[test]
    fn ctrl_x_is_not_a_prefix_in_vim() {
        let mut map = Keymap::new(KeySet::Vim);
        assert_eq!(
            map_all(&mut map, Normal, "ctrl-x ctrl-c"),
            [A::None, A::Interrupt]
        );
    }

    #[test]
    fn modified_chars_are_not_text() {
        for set in [KeySet::Vim, KeySet::Emacs] {
            let mut map = Keymap::new(set);
            assert_eq!(map.map(Input, keys("ctrl-q")[0]), A::None);
            assert_eq!(map.map(Input, keys("alt-y")[0]), A::None);
        }
    }

    #[test]
    fn g_is_a_prefix_only_in_vim_normal() {
        let mut map = Keymap::new(KeySet::Vim);
        assert_eq!(map.map(Input, keys("g")[0]), A::Insert('g'));
        assert_eq!(map.map(Filter, keys("g")[0]), A::Insert('g'));
        assert_eq!(map.map(Menu, keys("g")[0]), A::None);
        assert_eq!(map.map(Input, keys("t")[0]), A::Insert('t'));
    }

    #[test]
    fn plain_chars_do_nothing_in_a_menu() {
        let mut map = Keymap::new(KeySet::Vim);
        assert_eq!(map.map(Menu, keys("x")[0]), A::None);
        let mut map = Keymap::new(KeySet::Emacs);
        assert_eq!(map.map(Menu, keys("x")[0]), A::None);
        assert_eq!(map.map(Menu, keys(":")[0]), A::None);
    }
}
