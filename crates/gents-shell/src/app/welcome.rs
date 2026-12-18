use ratatui::text::Span;

use super::markdown::{Look, Marks};
use super::transcript::clip;
use super::{App, UNAVAILABLE_REASON_COLUMNS};
use crate::draw::logo::MARK;
use crate::draw::status;
use crate::layout::{HEADER_FULL_W, NARROW_W, SHORT_H};
use crate::sample::Tone;
use crate::source::{Agent, Readiness};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const TRY: [&str; 2] = [
    "explain how this repo is laid out",
    "add a --verbose flag to the CLI",
];
const SWITCH: &str = "Messages go to the agent picked above. ";

type Parts = Vec<(String, Tone)>;
type Row = ((String, Tone), Marks);

fn part(text: &str, tone: Tone) -> (String, Tone) {
    (text.to_string(), tone)
}

fn width(parts: &Parts) -> usize {
    parts.iter().map(|(text, _)| Span::raw(text).width()).sum()
}

/// A row of `parts`, each part not plain marked in its tone.
fn row(parts: Parts) -> Row {
    let (mut text, mut marks) = (String::new(), Marks::new());
    for (part, tone) in parts {
        let start = Span::raw(&text).width();
        text.push_str(&part);
        if tone != Tone::Plain {
            marks.push((start..Span::raw(&text).width(), Look::toned(tone)));
        }
    }
    ((text, Tone::Plain), marks)
}

fn blank() -> Row {
    row(Vec::new())
}

fn padded(mut parts: Parts, to: usize) -> Parts {
    parts.push((" ".repeat(to.saturating_sub(width(&parts))), Tone::Plain));
    parts
}

/// What an agent's row says about it after its name.
fn standing(agent: &Agent, with_account: bool) -> Parts {
    let account = agent.account.as_deref().filter(|_| with_account);
    match &agent.ready {
        Readiness::Ready => {
            let model = agent.model.as_deref().unwrap_or_default();
            let via = account.map(|account| format!("  via {account}"));
            vec![
                part(model, Tone::Plain),
                part(&via.unwrap_or_default(), Tone::Label),
            ]
        }
        Readiness::SignedOut => {
            let of = account.map(|account| format!(" of {account}"));
            vec![part(
                &format!("signed out{}", of.unwrap_or_default()),
                Tone::Warn,
            )]
        }
        Readiness::Unavailable(why) => {
            vec![part(&clip(why, UNAVAILABLE_REASON_COLUMNS), Tone::Warn)]
        }
    }
}

impl App {
    /// The rows that open a conversation on a tab that began new, each with how it styles its
    /// text. The welcome is the first item in the conversation and scrolls away like any.
    pub(crate) fn welcome_rows(&self) -> Vec<((String, Tone), Marks)> {
        let tab = &self.tabs[self.active];
        if !tab.welcome {
            return Vec::new();
        }
        let (wide, rich) = (self.size.0 >= HEADER_FULL_W, self.size.0 >= NARROW_W);
        let mark = |at: usize| part(MARK[at], Tone::Heading);
        let mut top = vec![
            mark(0),
            part("  ", Tone::Plain),
            part("gents", Tone::Heading),
        ];
        top.push(part(&format!(" {VERSION}"), Tone::Label));
        let mut place = vec![mark(1)];
        if let Some(folder) = &self.folder {
            place.push(part(&format!("  {folder}"), Tone::Label));
            if let Some(branch) = &self.branch {
                place.extend([part("  on ", Tone::Label), part(branch, Tone::Plain)]);
            }
        }
        let mut rows = vec![row(top), row(place), row(vec![mark(2)]), blank()];
        rows.push(row(vec![part("YOUR AGENTS", Tone::Label)]));

        let names = self
            .agents
            .iter()
            .map(|agent| Span::raw(&agent.name).width());
        let name_w = names.max().unwrap_or(0) + 3;
        let standings: Vec<Parts> = (self.agents.iter())
            .map(|agent| standing(agent, rich))
            .collect();
        let standing_w = standings.iter().map(width).max().unwrap_or(0) + if wide { 6 } else { 2 };
        let roles = self.agents.iter().filter_map(|agent| agent.role.as_deref());
        let role_w = roles.map(|role| Span::raw(role).width()).max().unwrap_or(0) + 2;
        let jump = status::jump(self.keymap.set(), self.mode);
        for (agent, standing) in self.agents.iter().zip(standings) {
            let mine = agent.id == tab.agent_id;
            let name = part(&agent.name, if mine { Tone::Heading } else { Tone::Plain });
            let mark = part(if mine { "› " } else { "  " }, Tone::Heading);
            let mut parts = padded(vec![mark, name], name_w + 2);
            parts.extend(padded(standing, standing_w));
            if let Some(role) = agent.role.as_deref().filter(|_| wide) {
                parts.extend(padded(vec![part(role, Tone::Label)], role_w));
            }
            if agent.ready == Readiness::SignedOut && rich {
                parts.extend([part(jump, Tone::Plain), part(" sign in", Tone::Label)]);
            }
            rows.push(row(parts));
        }
        rows.push(blank());
        if self.sessions.is_empty() {
            if self.size.1 >= SHORT_H {
                rows.push(row(vec![part("TRY", Tone::Label)]));
                rows.extend(TRY.map(|line| row(vec![part(&format!("  {line}"), Tone::Plain)])));
                let other = self
                    .agents
                    .iter()
                    .find(|other| other.id != tab.agent_id && other.ready == Readiness::Ready);
                let check = other.map(|other| format!(", then have {} check it", other.name));
                let fix = format!("  fix the flaky recovery test{}", check.unwrap_or_default());
                rows.push(row(vec![part(&fix, Tone::Plain)]));
            }
        } else {
            let mut switches = vec![part(SWITCH, Tone::Label)];
            if tab.session.is_none() {
                switches.extend([part("tab", Tone::Plain), part(" switches it.", Tone::Label)]);
            }
            rows.push(row(switches));
        }
        rows.push(blank());
        rows
    }
}
