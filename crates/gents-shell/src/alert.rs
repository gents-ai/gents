use rapidhash::RapidHashSet;

use crate::app::App;
use crate::herdr::{clip, questions};

#[derive(Default)]
pub(crate) struct Alerts {
    alerted: RapidHashSet<String>,
}

impl Alerts {
    /// A question title is model text: its control characters are dropped so it cannot end the
    /// notification early. tmux forwards a sequence to the outer terminal only inside its
    /// passthrough wrapper, with every escape doubled; it handles the bell itself.
    pub(crate) fn changes(&mut self, app: &App, tmux: bool) -> String {
        let mut first = None;
        for prompt in questions(app) {
            if !self.alerted.contains(&prompt.item) {
                self.alerted.insert(prompt.item.clone());
                first.get_or_insert(prompt);
            }
        }
        let Some(prompt) = first else {
            return String::new();
        };
        let title: String = prompt.title.chars().filter(|c| !c.is_control()).collect();
        let notify = format!("\x1b]777;notify;gents;{}\x07", clip(&title));
        if tmux {
            format!("\x07\x1bPtmux;{}\x1b\\", notify.replace('\x1b', "\x1b\x1b"))
        } else {
            format!("\x07{notify}")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::transcript::Tab;
    use crate::keys::KeySet::Vim;
    use crate::source::MailboxEntry;
    use crate::testing::{asking, entry};

    fn mailed(id: &str) -> MailboxEntry {
        MailboxEntry {
            prompt: asking(id),
            ..entry(id, "gate")
        }
    }

    #[test]
    fn a_question_alerts_once_with_a_bell_and_its_title() {
        let mut app = App::new(Vim, 80, 24);
        app.tabs[0].prompts.push(asking("q1"));
        let mut alerts = Alerts::default();
        assert_eq!(
            alerts.changes(&app, false),
            "\x07\x1b]777;notify;gents;q1 title\x07"
        );
        assert_eq!(alerts.changes(&app, false), "", "a redraw");
        app.tabs.push(Tab::new_session());
        app.active = 1;
        assert_eq!(alerts.changes(&app, false), "", "a tab switch");
    }

    #[test]
    fn a_second_question_alerts() {
        let mut app = App::new(Vim, 80, 24);
        app.tabs[0].prompts.push(asking("q1"));
        let mut alerts = Alerts::default();
        alerts.changes(&app, false);
        app.mailbox.push(mailed("q2"));
        assert_eq!(
            alerts.changes(&app, false),
            "\x07\x1b]777;notify;gents;q2 title\x07"
        );
    }

    #[test]
    fn several_new_questions_alert_once_for_the_first() {
        let mut app = App::new(Vim, 80, 24);
        app.tabs[0].prompts.push(asking("q0"));
        app.mailbox.push(mailed("q1"));
        let mut alerts = Alerts::default();
        assert_eq!(
            alerts.changes(&app, false),
            "\x07\x1b]777;notify;gents;q0 title\x07"
        );
        assert_eq!(alerts.changes(&app, false), "");
    }

    #[test]
    fn notices_never_alert() {
        let mut app = App::new(Vim, 80, 24);
        app.mailbox = vec![entry("n1", "finished")];
        assert_eq!(Alerts::default().changes(&app, false), "");
    }

    #[test]
    fn inside_tmux_the_notification_passes_through() {
        let mut app = App::new(Vim, 80, 24);
        app.tabs[0].prompts.push(asking("q1"));
        let mut alerts = Alerts::default();
        assert_eq!(
            alerts.changes(&app, true),
            "\x07\x1bPtmux;\x1b\x1b]777;notify;gents;q1 title\x07\x1b\\"
        );
    }

    #[test]
    fn a_title_cannot_end_its_own_notification() {
        let mut app = App::new(Vim, 80, 24);
        let mut question = asking("q1");
        question.title = "evil\x07\x1b]52;c;aGk=\x07!".to_string();
        app.tabs[0].prompts.push(question);
        assert_eq!(
            Alerts::default().changes(&app, false),
            "\x07\x1b]777;notify;gents;evil]52;c;aGk=!\x07"
        );
    }

    #[test]
    fn a_long_title_is_clipped() {
        let mut app = App::new(Vim, 80, 24);
        let mut question = asking("q1");
        question.title = "Q".repeat(3000);
        app.tabs[0].prompts.push(question);
        assert_eq!(
            Alerts::default().changes(&app, false),
            format!("\x07\x1b]777;notify;gents;{}\x07", "Q".repeat(1000))
        );
    }
}
