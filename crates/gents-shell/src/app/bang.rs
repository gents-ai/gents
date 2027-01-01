//! `!` commands: the message box's shell mode, each run's block in its tab's conversation, and
//! the badge that shares a finished run with the agent on the next message.
//!
//! A run is not a line of the transcript, which only the session and your sends write (Lean
//! `ClientOptimisticSend`): its block is drawn after the line that was last when it ran, found
//! again by that line's key whatever the session tells since, else at the end.

mod output;
mod share;
#[cfg(test)]
mod tests;

use std::time::{Duration, Instant};

use ratatui::text::Span;

pub(crate) use output::clean;
pub use output::Output;

use super::input::Lines;
use super::links;
use super::markdown::{Look, Marks};
use super::transcript::{clip, elapsed, Tab, Tool, ToolState};
use super::{App, Pane};
use crate::keys::KeyCtx;
use crate::sample::Tone;
use crate::source::{Intent, ShellEnd};

/// The verb of a run's header, as a tool row's; it spins while the run runs.
pub(crate) const SHELL_VERB: &str = "!";
/// The key that stops a run, named at its header while it runs.
pub(crate) const STOP_KEY: &str = "ctrl-c";
pub(crate) const SHELL_PLACEHOLDER: &str = "Run a shell command";

/// A command the user ran from the box, as its block shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellRun {
    pub id: u64,
    pub command: String,
    pub output: Output,
    /// The key of the transcript line it follows; none before every line.
    pub after: Option<String>,
    /// Its header as a tool row, which spins while it runs.
    head: Tool,
    /// How it ended and how long it took; none while it runs.
    pub ended: Option<(ShellEnd, u64)>,
    stopping: bool,
}

impl ShellRun {
    fn new(id: u64, command: String, after: Option<String>, since: Instant) -> ShellRun {
        let head = Tool {
            verb: SHELL_VERB.to_string(),
            subject: command.clone(),
            state: ToolState::Running,
            since: Some(since),
            reason: None,
        };
        ShellRun {
            id,
            command,
            output: Output::default(),
            after,
            head,
            ended: None,
            stopping: false,
        }
    }

    pub fn running(&self) -> bool {
        self.ended.is_none()
    }

    /// Its header while it runs, for the draw to spin.
    pub(crate) fn ticking(&self) -> Option<&Tool> {
        self.running().then_some(&self.head)
    }

    /// Its rows in `width` columns: `!` and the command; its newest output lines, under how many
    /// came before them; and once it ended, how and how long it took.
    pub(crate) fn rows(&self, width: u16) -> Vec<(String, Tone, Marks)> {
        let width = usize::from(width);
        let first = self.command.trim().lines().next().unwrap_or_default();
        let more = self.command.trim().lines().nth(1).is_some();
        let command = format!("{}{}", first, if more { "…" } else { "" });
        let head = format!("{SHELL_VERB} {}", clip(&command, width.saturating_sub(2)));
        let mut rows = vec![(head, Tone::Plain, vec![(0..1, Look::toned(Tone::Label))])];
        let recent = self.output.recent();
        let earlier = self.output.lines().saturating_sub(recent.len());
        let room = width.saturating_sub(2);
        if earlier > 0 {
            let noun = if earlier == 1 { "line" } else { "lines" };
            let row = clip(&format!("  … {earlier} more {noun}"), width);
            rows.push((row, Tone::Label, Marks::new()));
        }
        for line in recent {
            let row = format!("  {}", clip(&line, room));
            rows.push((row, Tone::Label, Marks::new()));
        }
        if let Some((end, ms)) = &self.ended {
            rows.push(status_row(end, *ms, width));
        }
        for (row, _, marks) in &mut rows {
            marks.extend(links::column_marks(row));
        }
        rows
    }
}

/// `  exit 0 · 1.2s`, its failure in del.
fn status_row(end: &ShellEnd, ms: u64, width: usize) -> (String, Tone, Marks) {
    let took = took(ms);
    let (said, failed) = match end {
        ShellEnd::Exited(Some(0)) => ("exit 0".to_string(), false),
        ShellEnd::Exited(Some(code)) => (format!("exit {code}"), true),
        ShellEnd::Exited(None) => ("ended by a signal".to_string(), true),
        ShellEnd::Stopped => ("stopped".to_string(), false),
        ShellEnd::Failed(why) => {
            let row = clip(&format!("  failed: {why}"), width);
            let cells = 2..Span::raw(row.as_str()).width();
            return (row, Tone::Label, vec![(cells, Look::toned(Tone::Del))]);
        }
    };
    let row = clip(&format!("  {said} · {took}"), width);
    let cells = 2..(2 + said.len()).min(Span::raw(row.as_str()).width());
    let marks = match failed {
        true => vec![(cells, Look::toned(Tone::Del))],
        false => Marks::new(),
    };
    (row, Tone::Label, marks)
}

/// `0.5s` under a minute, else as long-running work reads.
fn took(ms: u64) -> String {
    match ms {
        ..60_000 => format!("{}.{}s", ms / 1000, ms % 1000 / 100),
        _ => elapsed(Duration::from_millis(ms)),
    }
}

impl Tab {
    pub fn shell_running(&self) -> bool {
        self.runs.iter().any(ShellRun::running)
    }

    /// The box holds a message again: the draft set aside comes back, with the badges it took,
    /// and a command typed is dropped.
    pub(super) fn leave_shell(&mut self) {
        if let Some(draft) = self.shell.take() {
            self.input = draft;
        }
    }

    /// The message draft, set aside while the box runs a command.
    pub(super) fn draft(&mut self) -> &mut Lines {
        self.shell.as_mut().unwrap_or(&mut self.input)
    }

    /// Whether the box, or the draft set aside, holds anything.
    pub(crate) fn holds_input(&self) -> bool {
        !self.input.is_empty() || self.shell.as_ref().is_some_and(|draft| !draft.is_empty())
    }
}

/// Whether the box holds nothing but badges and the line breaks after them.
fn only_badges(input: &Lines) -> bool {
    let text = input
        .badges()
        .fold(input.text(), |text, badge| text.replacen(badge, "", 1));
    text.trim().is_empty()
}

impl App {
    /// The active tab's box runs a command.
    pub fn in_shell(&self) -> bool {
        self.tabs[self.active].shell.is_some()
    }

    /// `!` on a box that holds a message, answers nothing, and has nothing typed: it may hold
    /// the badges of commands run before, which wait in the draft set aside.
    pub(crate) fn enters_shell(&self) -> bool {
        let tab = &self.tabs[self.active];
        self.ctx() == KeyCtx::Input
            && self.slash.is_none()
            && tab.shell.is_none()
            && only_badges(&tab.input)
            && tab.editing.is_none()
            && tab.walk.is_none()
    }

    pub(super) fn enter_shell(&mut self) {
        self.focus = Pane::Agent;
        let tab = &mut self.tabs[self.active];
        tab.running_sel = None;
        tab.shell = Some(std::mem::take(&mut tab.input));
    }

    /// Backspace or esc on the box's empty command.
    pub(super) fn leaves_shell(&self) -> bool {
        let tab = &self.tabs[self.active];
        self.focus == Pane::Agent && tab.shell.is_some() && tab.input.is_empty()
    }

    pub(super) fn leave_shell(&mut self) {
        self.tabs[self.active].leave_shell();
    }

    /// Enter on the box's command.
    pub(super) fn runs_shell(&self) -> bool {
        let tab = &self.tabs[self.active];
        self.ctx() == KeyCtx::Input
            && self.focus == Pane::Agent
            && tab.running_sel.is_none()
            && tab.shell.is_some()
    }

    /// The box's command runs as its block's last lines, and the box holds a message again.
    pub(super) fn run_shell(&mut self) {
        let tab = &mut self.tabs[self.active];
        let command = tab.input.sent();
        if command.trim().is_empty() {
            return;
        }
        let id = self.next_run;
        self.next_run += 1;
        let after = tab.lines.iter().rev().find_map(|line| line.item.clone());
        let run = ShellRun::new(id, command.clone(), after, Instant::now());
        tab.runs.push(run);
        tab.scroll = 0;
        tab.leave_shell();
        let tab = tab.id;
        self.emit(Intent::RunShell { tab, id, command });
    }

    /// Stops the active tab's runs not yet asked to stop; false when there are none.
    pub(super) fn stop_shells(&mut self) -> bool {
        let tab = &mut self.tabs[self.active];
        let stops: Vec<u64> = (tab.runs.iter_mut())
            .filter(|run| run.running() && !run.stopping)
            .map(|run| {
                run.stopping = true;
                run.id
            })
            .collect();
        let stopped = !stops.is_empty();
        for id in stops {
            self.emit(Intent::StopShell { id });
        }
        stopped
    }

    /// Stops every run of tab `id`, which no longer shows them.
    pub(super) fn drop_runs(&mut self, id: u64) {
        let Some(tab) = self.tabs.iter().find(|tab| tab.id == id) else {
            return;
        };
        let running = tab.runs.iter().filter(|run| run.running());
        let stops: Vec<u64> = running.map(|run| run.id).collect();
        for id in stops {
            self.emit(Intent::StopShell { id });
        }
    }

    fn run_mut(&mut self, id: u64) -> Option<(&mut Tab, usize)> {
        self.tabs.iter_mut().find_map(|tab| {
            let at = tab.runs.iter().position(|run| run.id == id)?;
            Some((tab, at))
        })
    }

    pub(super) fn shell_output(&mut self, id: u64, bytes: &[u8]) {
        if let Some((tab, at)) = self.run_mut(id) {
            tab.runs[at].output.push(bytes);
        }
    }

    /// The run's block shows how it ended, and a run that ran puts its badge in its tab's
    /// message draft.
    pub(super) fn shell_ended(&mut self, id: u64, cwd: Option<String>, end: ShellEnd, ms: u64) {
        let Some((tab, at)) = self.run_mut(id) else {
            return;
        };
        let run = &mut tab.runs[at];
        run.head.state = match end {
            ShellEnd::Exited(Some(0)) | ShellEnd::Stopped => ToolState::Done,
            _ => ToolState::Failed,
        };
        run.ended = Some((end.clone(), ms));
        if matches!(end, ShellEnd::Failed(_)) {
            return;
        }
        let badge = share::badge(&run.command, &end, run.output.lines());
        let text = share::shared(&share::Ran {
            command: &run.command,
            cwd: cwd.as_deref().unwrap_or_default(),
            end: &end,
            duration_ms: ms,
            output: &run.output,
        });
        tab.draft().share(&badge, text);
    }
}
