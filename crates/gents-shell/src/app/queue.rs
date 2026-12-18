//! Changes to the person's queued messages: an edit in the box, and the changes the source makes.

use super::{Action, App, Pane};
use crate::source::{Intent, QueueChange};

impl App {
    /// The queued message goes into the box to edit, the draft set aside until enter saves the
    /// edit or esc drops it.
    pub(super) fn edit_queued(&mut self, request_doc_id: String) {
        let tab = &mut self.tabs[self.active];
        let mut queued = tab.queued.iter();
        let Some(entry) = queued.find(|entry| entry.request_doc_id == request_doc_id) else {
            return;
        };
        let text = entry.text.clone();
        tab.leave_shell();
        let draft = std::mem::take(&mut tab.input);
        tab.editing = Some((request_doc_id, draft));
        tab.input.set(&text);
        tab.running_sel = None;
        self.act(Action::EnterInput);
    }

    /// Whether enter saves the box's edit of a queued message instead of sending.
    pub(super) fn saves_edit(&self) -> bool {
        self.focus == Pane::Agent && self.tabs[self.active].editing.is_some()
    }

    /// The source rewrites the message as the box holds it, and the draft comes back.
    pub(super) fn save_edit(&mut self) {
        let tab = &mut self.tabs[self.active];
        let Some((request_doc_id, draft)) = tab.editing.take() else {
            return;
        };
        let text = std::mem::replace(&mut tab.input, draft).sent();
        self.slash = None;
        self.change_queued(request_doc_id, QueueChange::Rewrite(text));
    }

    /// The edit is dropped and the draft comes back.
    pub(super) fn drop_edit(&mut self) {
        let tab = &mut self.tabs[self.active];
        if let Some((_, draft)) = tab.editing.take() {
            tab.input = draft;
        }
        self.slash = None;
    }

    /// Asks the source to change a queued message of the active tab's session.
    pub(super) fn change_queued(&mut self, request_doc_id: String, change: QueueChange) {
        let tab = &self.tabs[self.active];
        let Some(session) = tab.session.clone() else {
            return;
        };
        let tab = tab.id;
        self.emit(Intent::ChangeQueued {
            tab,
            session,
            request_doc_id,
            change,
        });
    }

    /// A change the source did not make says why, and a rewrite comes back to its tab's box after
    /// what is there, so the edit is not lost.
    pub(super) fn queue_change_failed(&mut self, tab: u64, change: QueueChange, message: String) {
        let back = self.tabs.iter_mut().find(|shown| shown.id == tab);
        if let (QueueChange::Rewrite(text), Some(tab)) = (change, back) {
            let draft = tab.draft();
            let text = match draft.is_empty() {
                true => text,
                false => format!("{}\n{text}", draft.sent()),
            };
            draft.set(&text);
        }
        self.notice = Some(message);
    }
}
