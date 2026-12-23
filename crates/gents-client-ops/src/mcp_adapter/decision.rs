//! Lean `McpAdapter`.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Token {
    Absent,
    Wrong,
    Held,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Admission {
    Refuse,
    Dispatch,
}

pub(super) fn admit(token: Token) -> Admission {
    match token {
        Token::Held => Admission::Dispatch,
        Token::Absent | Token::Wrong => Admission::Refuse,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum WaitStep {
    Reply,
    Hold,
    Progress,
}

pub(super) fn wait_step(ended: bool, budget_left: bool) -> WaitStep {
    if ended {
        WaitStep::Reply
    } else if budget_left {
        WaitStep::Hold
    } else {
        WaitStep::Progress
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Close {
    pub interrupt: bool,
    pub archive: bool,
}

pub(super) fn closing(turn_active: bool, archive: bool) -> Close {
    Close {
        interrupt: turn_active,
        archive,
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Log {
    pub oldest: u64,
    pub next: u64,
}

impl Log {
    pub(super) fn append(self, capacity: u64) -> Self {
        Self {
            oldest: self.oldest.max((self.next + 1).saturating_sub(capacity)),
            next: self.next + 1,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Resume {
    Since,
    Restart,
}

pub(super) fn resume(same_log: bool, cursor: u64, log: Log) -> Resume {
    if same_log && log.oldest <= cursor && cursor <= log.next {
        Resume::Since
    } else {
        Resume::Restart
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Turn {
    None,
    Active,
    Ended,
    Superseded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Event {
    Started,
    Ended,
}

pub(super) fn change(before: Turn, after: Turn) -> Option<Event> {
    match after {
        Turn::None => None,
        Turn::Active => (before != Turn::Active).then_some(Event::Started),
        Turn::Ended => (before != Turn::Ended).then_some(Event::Ended),
        Turn::Superseded => (before == Turn::Active).then_some(Event::Ended),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_lean_vocab::families;

    #[test]
    fn a_call_is_admitted_as_lean_decides() {
        families::mcp_adapter_admit::replay(|i| admit(i.token));
    }

    #[test]
    fn a_wait_steps_as_lean_decides() {
        families::mcp_adapter_wait_step::replay(|i| wait_step(i.ended, i.budget_left));
    }

    #[test]
    fn a_close_acts_as_lean_decides() {
        families::mcp_adapter_closing::replay(|i| {
            let close = closing(i.turn_active, i.archive);
            families::mcp_adapter_closing::Close {
                interrupt: close.interrupt,
                archive: close.archive,
            }
        });
    }

    #[test]
    fn a_cursor_resumes_as_lean_decides() {
        families::mcp_adapter_cursors::replay(|i| {
            let log = Log {
                oldest: i.log.oldest,
                next: i.log.next,
            };
            resume(i.same_log, i.cursor, log)
        });
    }

    #[test]
    fn the_log_retains_what_lean_retains() {
        families::mcp_adapter_appends::replay(|i| {
            let log = (0..i.events).fold(Log::default(), |log, _| log.append(i.capacity));
            families::mcp_adapter_appends::Log {
                oldest: log.oldest,
                next: log.next,
            }
        });
    }

    #[test]
    fn a_turn_change_is_reported_as_lean_decides() {
        families::mcp_adapter_change::replay(|i| change(i.before, i.after));
    }
}
