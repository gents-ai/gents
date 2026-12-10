use super::input::Lines;
use super::sent::NOT_SENT_ROW;
use super::transcript::Tab;
use super::{App, Pane};
use crate::keys::{Action, KeyCtx};
use crate::sample::Tone;

/// A walk through the tab's sent messages: the one the box holds, and the draft set aside.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Walk {
    at: usize,
    set_aside: Lines,
}

/// The tab's own messages in its loaded transcript, newest first, without the row that says
/// one was not sent.
fn entries(tab: &Tab) -> Vec<String> {
    let messages = tab.lines.iter().rev().filter(|line| line.tone == Tone::You);
    messages
        .map(|line| message(&line.text).to_string())
        .collect()
}

fn message(text: &str) -> &str {
    match text.rsplit_once('\n') {
        Some((message, last)) if last.starts_with(NOT_SENT_ROW) => message,
        _ => text,
    }
}

impl App {
    /// Up and Down on the box's first or last line walk your sent messages, never the
    /// conversation.
    pub(super) fn walks(&self) -> bool {
        self.ctx() == KeyCtx::Input && self.focus == Pane::Agent && self.slash.is_none()
    }

    /// To the next older or newer message while the box holds the recalled one as it was, and
    /// past the newest back to the draft. Back lands on a message's first line, forward on its
    /// last.
    pub(super) fn walk(&mut self, older: bool) {
        let tab = &mut self.tabs[self.active];
        let entries = entries(tab);
        let at = tab.walk.as_ref().map(|walk| walk.at);
        let recalled = at.and_then(|at| entries.get(at));
        if at.is_some() && recalled != Some(&tab.input.text()) {
            return;
        }
        let next = match (at, older) {
            (None, true) => 0,
            (Some(at), true) => at + 1,
            (Some(0), false) => return self.end_walk(),
            (Some(at), false) => at - 1,
            (None, false) => return,
        };
        let Some(text) = entries.get(next) else {
            return;
        };
        let set_aside = match tab.walk.take() {
            Some(walk) => walk.set_aside,
            None => std::mem::take(&mut tab.input),
        };
        tab.input.set(text);
        if !older {
            while tab.input.step(true) {}
            tab.input.edit(Action::End);
        }
        tab.walk = Some(Walk {
            at: next,
            set_aside,
        });
    }

    /// The draft the walk set aside returns to the box.
    pub(super) fn end_walk(&mut self) {
        let tab = &mut self.tabs[self.active];
        if let Some(walk) = tab.walk.take() {
            tab.input = walk.set_aside;
        }
    }
}
