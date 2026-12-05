use crate::app::App;
use crate::source::{Answer, Connection};
use crate::terminal::base64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Report {
    pub state: &'static str,
    pub message: Option<String>,
}

pub(crate) fn report(app: &App) -> Report {
    let tabs = || app.tabs.iter().chain(&app.subagent);
    let asking = tabs()
        .flat_map(|tab| &tab.prompts)
        .chain(app.mailbox.iter().map(|entry| &entry.prompt))
        .find(|prompt| prompt.answer != Answer::Ack);
    let (state, message) = match (&app.connection, asking) {
        (Connection::Lost(reason), _) => ("error", Some(reason.clone())),
        (_, Some(prompt)) => ("blocked", Some(prompt.title.clone())),
        _ if tabs().any(|tab| tab.turn.is_some() || tab.starting) => ("working", None),
        _ => ("idle", None),
    };
    Report { state, message }
}

/// herdr-core (hc 0.1.23) drops a whole title sequence past about 2 KB and a whole status past
/// about 3 KB, so the title and the question are clipped to this many bytes.
const KEPT: usize = 1000;

pub(crate) fn clip(text: &str) -> &str {
    let mut end = text.len().min(KEPT);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[derive(Default)]
pub(crate) struct Shown {
    status: Option<(&'static str, Option<String>)>,
}

impl Shown {
    pub(crate) fn changes(&mut self, report: &Report) -> String {
        let mut out = String::new();
        let status = (report.state, report.message.clone());
        if self.status.as_ref() != Some(&status) {
            out.push_str("\x1b]7501;state=");
            out.push_str(report.state);
            out.push_str(":app=gents");
            if let Some(message) = report.message.as_deref().filter(|m| !m.is_empty()) {
                out.push_str(":msg=");
                out.push_str(&base64(clip(message).as_bytes()));
            }
            out.push_str("\x1b\\");
            self.status = Some(status);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::transcript::Tab;
    use crate::keys::KeySet::Vim;
    use crate::source::{MailboxEntry, Prompt};
    use crate::testing::entry;

    fn asking(id: &str) -> Prompt {
        Prompt {
            answer: Answer::Reply,
            ..entry(id, "gate").prompt
        }
    }

    fn tab(turn: &str) -> Tab {
        let mut tab = Tab::new_session();
        tab.turn = Some(turn.to_string());
        tab
    }

    fn shown(state: &'static str, message: Option<&str>) -> Report {
        Report {
            state,
            message: message.map(str::to_string),
        }
    }

    #[test]
    fn herdr_core_hears_each_change_once() {
        let mut written = Shown::default();
        let working = shown("working", None);
        assert_eq!(
            written.changes(&working),
            "\x1b]7501;state=working:app=gents\x1b\\"
        );
        assert_eq!(written.changes(&working), "", "nothing changed");
        assert_eq!(
            written.changes(&shown("blocked", Some("Which: one? ✓"))),
            "\x1b]7501;state=blocked:app=gents:msg=V2hpY2g6IG9uZT8g4pyT\x1b\\"
        );
        assert_eq!(
            written.changes(&shown("blocked", Some("connection refused"))),
            "\x1b]7501;state=blocked:app=gents:msg=Y29ubmVjdGlvbiByZWZ1c2Vk\x1b\\",
            "another question, same state"
        );
    }

    #[test]
    fn long_text_is_clipped_to_what_herdr_core_keeps() {
        let mut written = Shown::default();
        let question = "Q".repeat(3000);
        assert_eq!(
            written.changes(&shown("blocked", Some(&question))),
            format!(
                "\x1b]7501;state=blocked:app=gents:msg={}\x1b\\",
                base64("Q".repeat(1000).as_bytes())
            )
        );
    }

    #[test]
    fn an_empty_question_sends_no_message() {
        let mut written = Shown::default();
        written.changes(&shown("idle", None));
        assert_eq!(
            written.changes(&shown("blocked", Some(""))),
            "\x1b]7501;state=blocked:app=gents\x1b\\"
        );
    }

    #[test]
    fn herdr_reads_idle_working_and_blocked() {
        let idle = Report {
            state: "idle",
            message: None,
        };
        let mut app = App::new(Vim, 80, 24);
        assert_eq!(report(&app), idle);

        app.mailbox = vec![entry("n1", "finished"), entry("n2", "failed")];
        assert_eq!(report(&app), idle, "a notice asks nothing");

        app.tabs[0].starting = true;
        assert_eq!(report(&app).state, "working");
        app.tabs[0].starting = false;
        app.tabs.push(tab("t1"));
        assert_eq!(
            report(&app).state,
            "working",
            "a tab in the background works"
        );
        app.tabs.truncate(1);
        app.subagent = Some(tab("t2"));
        assert_eq!(report(&app).state, "working", "the subagent works");

        app.mailbox.push(MailboxEntry {
            prompt: asking("q1"),
            ..entry("q1", "gate")
        });
        let blocked = report(&app);
        assert_eq!(
            (blocked.state, blocked.message.as_deref()),
            ("blocked", Some("q1 title"))
        );
        app.tabs[0].prompts.push(asking("q0"));
        assert_eq!(
            report(&app).message.as_deref(),
            Some("q0 title"),
            "tabs before the mailbox"
        );

        app.connection = Connection::Lost("gone".to_string());
        let lost = report(&app);
        assert_eq!(
            (lost.state, lost.message.as_deref()),
            ("error", Some("gone"))
        );
        app.connection = Connection::Ready;
        assert_eq!(
            report(&app).message.as_deref(),
            Some("q0 title"),
            "the question is back"
        );
    }
}
