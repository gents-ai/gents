//! The running strip as drawn: the rows the source tells, with finished workers folded into one.

use super::layers::LayerKind;
use super::transcript::{clip, Tab};
use super::App;
use crate::layout::{inside, layer_rect};
use crate::sample::{MenuId, Opens, RunState, Running, Tone, View};
use crate::source::{MenuAct, MenuRow, QueueChange, Queued};
use rapidhash::RapidHashSet;
use ratatui::text::Span;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unsent {
    pub request: String,
    pub text: String,
    pub reason: String,
}

/// A row of the strip as drawn, top to bottom.
pub(crate) enum StripRow<'a> {
    Running(&'a Running),
    /// The folded workers, in told order: done ones and settled failures.
    Finished(Vec<&'a Running>),
    /// A message the runtime holds, and whether it runs next.
    Queued(&'a Queued, bool),
    Unsent(&'a Unsent),
}

/// What a strip row is, held across updates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StripKey {
    Running(Opens),
    Finished,
    /// A queued message, by its request's document.
    Queued(String),
    /// A message that was not sent, by its request.
    Unsent(String),
}

impl StripRow<'_> {
    pub(crate) fn key(&self) -> StripKey {
        match self {
            StripRow::Running(row) => StripKey::Running(row.opens.clone()),
            StripRow::Finished(_) => StripKey::Finished,
            StripRow::Queued(entry, _) => StripKey::Queued(entry.request_doc_id.clone()),
            StripRow::Unsent(message) => StripKey::Unsent(message.request.clone()),
        }
    }

    /// Whether this row shows what `key` named: its own row, or a worker folded into it.
    fn holds(&self, key: &StripKey) -> bool {
        match (self, key) {
            (StripRow::Running(row), StripKey::Running(opens)) => row.opens == *opens,
            (StripRow::Finished(_), StripKey::Finished) => true,
            (StripRow::Finished(rows), StripKey::Running(opens)) => {
                rows.iter().any(|row| row.opens == *opens)
            }
            (StripRow::Queued(entry, _), StripKey::Queued(doc)) => entry.request_doc_id == *doc,
            (StripRow::Queued(entry, _), StripKey::Unsent(request)) => entry.request_id == *request,
            (StripRow::Unsent(message), StripKey::Unsent(request)) => message.request == *request,
            _ => false,
        }
    }

    /// What Enter on this row does, as the status row says it.
    pub(crate) fn enter_hint(&self) -> &'static str {
        match self {
            StripRow::Finished(_) => "list",
            StripRow::Running(row) if asks(row) => "open, dismiss",
            StripRow::Running(_) => "open",
            StripRow::Queued(..) => "edit, steer, remove",
            StripRow::Unsent(..) => "retry, discard",
        }
    }
}

impl Tab {
    /// The told rows with the folded ones taken out, then one Finished row when any folded, then
    /// the queued messages in the order they run, then those not sent.
    pub(crate) fn strip(&self) -> Vec<StripRow<'_>> {
        let (folded, shown): (Vec<_>, Vec<_>) = self
            .running
            .iter()
            .partition(|row| folds(row, &self.settled));
        let mut strip: Vec<_> = shown.into_iter().map(StripRow::Running).collect();
        if !folded.is_empty() {
            strip.push(StripRow::Finished(folded));
        }
        let queued = self.queued.iter().enumerate();
        strip.extend(queued.map(|(at, entry)| StripRow::Queued(entry, at == 0)));
        strip.extend(self.unsent.iter().map(StripRow::Unsent));
        strip
    }

    pub(crate) fn strip_len(&self) -> usize {
        self.strip().len()
    }

    pub(crate) fn selected_row(&self) -> Option<StripRow<'_>> {
        self.running_sel
            .and_then(|row| self.strip().into_iter().nth(row))
    }

    /// After the rows or `settled` changed: `key`'s row stays selected; a row that folded hands
    /// the selection to the Finished row; a message that left selects nothing, so no key acts on
    /// another; otherwise the old index is kept in range; with no rows, nothing is selected.
    pub(crate) fn reselect(&mut self, key: Option<StripKey>) {
        let strip = self.strip();
        let message = matches!(key, Some(StripKey::Queued(_) | StripKey::Unsent(_)));
        let kept = key.and_then(|key| strip.iter().position(|row| row.holds(&key)));
        let last = strip.len().checked_sub(1);
        let clamped = self.running_sel.zip(last).map(|(sel, last)| sel.min(last));
        self.running_sel = kept.or(clamped.filter(|_| !message));
    }

    /// Forgets settled sessions that no longer have a failed row, so one that reruns and fails
    /// shows again.
    pub(super) fn forget_unfailed(&mut self) {
        let failed = |session: &String| {
            self.running.iter().any(|row| {
                row.state == RunState::Failed
                    && matches!(&row.opens, Opens::Agent(failed) if failed == session)
            })
        };
        self.settled.retain(failed);
    }
}

impl App {
    /// Enter or a tap on the selected strip row: a live row opens, an unsettled failure asks open
    /// or dismiss, and the Finished row lists the folded workers.
    pub(crate) fn activate_running(&mut self) {
        let room = self.finished_room();
        let row = match self.tabs[self.active].selected_row() {
            Some(StripRow::Running(row)) => row.clone(),
            Some(StripRow::Finished(folded)) => {
                let rows = folded.into_iter().filter_map(|row| folded_row(row, room));
                return self.ask("Finished".to_string(), rows.collect());
            }
            Some(StripRow::Queued(entry, _)) => {
                return self.ask(clip(first_line(&entry.text), room), queued_rows(entry));
            }
            Some(StripRow::Unsent(message)) => {
                let request = message.request.clone();
                let rows = vec![
                    menu_row(
                        " retry",
                        Tone::Plain,
                        MenuAct::RetrySend {
                            request: request.clone(),
                        },
                    ),
                    menu_row(" discard", Tone::Plain, MenuAct::DiscardSend { request }),
                ];
                return self.ask(clip(first_line(&message.text), room), rows);
            }
            None => return,
        };
        let asks = asks(&row);
        match (row.opens, asks) {
            (Opens::Agent(session), true) => {
                let title = match row.job.is_empty() {
                    true => row.name.clone(),
                    false => format!("{} · {}", row.name, row.job),
                };
                let open = MenuAct::OpenSubagent {
                    session: session.clone(),
                    name: row.name,
                };
                let dismiss = MenuAct::DismissSubagent { session };
                let rows = vec![
                    menu_row(" open", Tone::Plain, open),
                    menu_row(" dismiss", Tone::Plain, dismiss),
                ];
                self.ask(title, rows);
            }
            (Opens::Agent(session), false) => self.open_subagent(session, row.name),
            (Opens::Workflow(address), _) => {
                self.show_beside(View::Workflows);
                self.select_job(&address);
            }
        }
    }

    /// The room a Finished menu row has before `ask` wraps it: the question layer's inside at its
    /// usual width.
    fn finished_room(&self) -> usize {
        let Some(panes) = self.panes() else {
            return usize::MAX;
        };
        let area = panes.above_status(self.size.0);
        let depth = self.layers.len() as u16;
        let layer = layer_rect(LayerKind::Menu(MenuId::Ask), area, depth, true, 0);
        usize::from(inside(layer).width)
    }

    /// Adds `session` to the active tab's `settled` and reselects, so a selected row that folds
    /// hands the selection to the Finished row.
    pub(super) fn settle_subagent(&mut self, session: &str) {
        let tab = &mut self.tabs[self.active];
        let key = tab.selected_row().map(|row| row.key());
        tab.settled.insert(session.to_string());
        tab.forget_unfailed();
        tab.reselect(key);
    }
}

fn menu_row(text: &str, tone: Tone, enter: MenuAct) -> MenuRow {
    MenuRow {
        text: text.to_string(),
        tone,
        enter: Some(enter),
        d: None,
        more: Vec::new(),
    }
}

/// A queued message's menu: edit, steer now unless it already steers, and remove.
fn queued_rows(entry: &Queued) -> Vec<MenuRow> {
    let request_doc_id = || entry.request_doc_id.clone();
    let change = |change| MenuAct::ChangeQueued {
        request_doc_id: request_doc_id(),
        change,
    };
    let edit = MenuAct::EditQueued {
        request_doc_id: request_doc_id(),
    };
    let mut rows = vec![menu_row(" edit", Tone::Plain, edit)];
    if !entry.steering {
        rows.push(menu_row(
            " steer now",
            Tone::Plain,
            change(QueueChange::SteerNow),
        ));
    }
    rows.push(menu_row(
        " remove",
        Tone::Plain,
        change(QueueChange::Remove),
    ));
    rows
}

pub(crate) fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or_default()
}

/// A failed subagent's row asks open or dismiss instead of opening.
fn asks(row: &Running) -> bool {
    matches!((&row.opens, row.state), (Opens::Agent(_), RunState::Failed))
}

/// A folded worker in the Finished menu, on one line of `room`: its mark, name, task and status,
/// the task cut to fit. Enter opens it.
fn folded_row(row: &Running, room: usize) -> Option<MenuRow> {
    let Opens::Agent(session) = &row.opens else {
        return None;
    };
    let (mark, tone) = match row.state {
        RunState::Failed => ('✗', Tone::Del),
        _ => ('✓', Tone::Label),
    };
    let (head, tail) = (format!(" {mark} {}", row.name), format!("  {}", row.status));
    let cells = |text: &str| Span::raw(text).width();
    let job = match room.saturating_sub(cells(&head) + cells(&tail) + 2) {
        0 => String::new(),
        left => format!("  {}", clip(&row.job, left)),
    };
    let text = clip(&format!("{head}{job}{tail}"), room);
    let open = MenuAct::OpenSubagent {
        session: session.clone(),
        name: row.name.clone(),
    };
    Some(menu_row(&text, tone, open))
}

/// A done subagent, or a failed one in `settled`. Jobs never fold.
fn folds(row: &Running, settled: &RapidHashSet<String>) -> bool {
    match (&row.opens, row.state) {
        (Opens::Agent(_), RunState::Done) => true,
        (Opens::Agent(session), RunState::Failed) => settled.contains(session),
        _ => false,
    }
}
