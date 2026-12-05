use crate::app::App;
use crate::source::{Answer, Connection};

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
