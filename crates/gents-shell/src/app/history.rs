use super::input::Lines;
use super::sent::NOT_SENT_ROW;
use super::transcript::{own_request, Tab};
use super::{App, Pane};
use crate::keys::{Action, KeyCtx};
use crate::sample::Tone;
use crate::source::{Image, Intent};

/// A walk through the tab's sent messages: the one the box holds, and the draft set aside.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Walk {
    at: usize,
    set_aside: Lines,
    /// The request whose images the recalled message waits on, and its image badges' numbers.
    reading: Option<(String, Vec<usize>)>,
}

/// The tab's own messages in its loaded transcript, newest first, without the row that says
/// one was not sent, each with the request it was sent as when its line knows it.
fn entries(tab: &Tab) -> Vec<(String, Option<String>)> {
    let messages = tab.lines.iter().rev().filter(|line| line.tone == Tone::You);
    messages
        .map(|line| {
            let request = own_request(line).or(line.request.as_deref());
            (message(&line.text).to_string(), request.map(str::to_string))
        })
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
        self.ctx() == KeyCtx::Input
            && self.focus == Pane::Agent
            && self.slash.is_none()
            && !self.in_shell()
    }

    /// To the next older or newer message while the box holds the recalled one as it was, and
    /// past the newest back to the draft. Back lands on a message's first line, forward on its
    /// last. Its images come back from its send while the shell holds it, else from its request.
    pub(super) fn walk(&mut self, older: bool) {
        let tab = &mut self.tabs[self.active];
        let entries = entries(tab);
        let at = tab.walk.as_ref().map(|walk| walk.at);
        let recalled = at.and_then(|at| entries.get(at)).map(|(text, _)| text);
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
        let Some((text, request)) = entries.get(next) else {
            return;
        };
        let held = std::mem::take(&mut tab.input);
        let set_aside = tab.walk.take().map_or(held, |walk| walk.set_aside);
        let numbers = tab.input.paste_sent(text);
        if older {
            while tab.input.step(false) {}
            tab.input.edit(Action::End);
        }
        let sent = self
            .sent
            .iter()
            .find(|sent| Some(&sent.request) == request.as_ref());
        let named = match (sent, tab.session.clone().zip(request.clone())) {
            _ if numbers.is_empty() => None,
            (Some(sent), _) => {
                tab.input.fill(&numbers, sent.images.clone());
                None
            }
            (None, named) => named,
        };
        let read = named
            .clone()
            .map(|(session, request)| Intent::ReadSentImages {
                tab: tab.id,
                session,
                request,
            });
        let reading = named.map(|(_, request)| (request, numbers));
        tab.walk = Some(Walk {
            at: next,
            set_aside,
            reading,
        });
        if let Some(read) = read {
            self.emit(read);
        }
    }

    /// Whether the box waits on the images of the message it recalled.
    pub(super) fn reads_recalled(&self) -> bool {
        let walk = self.tabs[self.active].walk.as_ref();
        walk.is_some_and(|walk| walk.reading.is_some())
    }

    /// The images `request` was sent with fill the badges of its recall while the walk still waits
    /// on them; a failed read says why.
    pub(super) fn sent_images(
        &mut self,
        id: u64,
        request: &str,
        images: Result<Vec<Image>, String>,
    ) {
        let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == id) else {
            return;
        };
        let walk = tab.walk.as_mut();
        let read = walk.and_then(|walk| walk.reading.take_if(|(read, _)| read == request));
        let Some((_, numbers)) = read else {
            return;
        };
        match images {
            Ok(images) => tab.input.fill(&numbers, images),
            Err(why) => self.notice = Some(why),
        }
    }

    /// The draft the walk set aside returns to the box.
    pub(super) fn end_walk(&mut self) {
        let tab = &mut self.tabs[self.active];
        if let Some(walk) = tab.walk.take() {
            tab.input = walk.set_aside;
        }
    }
}
