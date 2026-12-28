use super::prompt::choices;
use super::{stepped, App};

/// The selected choice and the first body row shown of the panel that asks `item`.
#[derive(Debug, Default)]
pub(super) struct Picks {
    item: String,
    pub(super) selected: usize,
    pub(super) scroll: usize,
    pub(super) number: String,
    pub(super) diff: DiffRead,
}

/// The diff an approval's panel shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) enum DiffRead {
    #[default]
    Hidden,
    Reading,
    Read(Result<String, String>),
}

static UNPICKED: Picks = Picks {
    item: String::new(),
    selected: 0,
    scroll: 0,
    number: String::new(),
    diff: DiffRead::Hidden,
};

impl App {
    /// The picks of the panel that asks `item`: the first selected and the body from its top until
    /// it is picked from or scrolled.
    pub(super) fn picks_of(&self, item: &str) -> &Picks {
        match self.picks.item == item {
            true => &self.picks,
            false => &UNPICKED,
        }
    }

    /// `item`'s picks, starting over where they were another panel's.
    pub(super) fn picks_for(&mut self, item: &str) -> &mut Picks {
        if self.picks.item != item {
            self.picks = Picks {
                item: item.to_string(),
                ..Picks::default()
            };
        }
        &mut self.picks
    }

    /// The diff of approval `item` arrived; one its panel no longer waits for is dropped.
    pub(super) fn approval_diff(&mut self, item: &str, diff: Result<String, String>) {
        if self.picks.item == item && self.picks.diff == DiffRead::Reading {
            self.picks.diff = DiffRead::Read(diff);
        }
    }

    /// The answered panel's selection moves a choice, stopping at either end.
    pub(super) fn step_choice(&mut self, forward: bool) {
        let Some(prompt) = self.answered() else {
            return;
        };
        let (item, last) = (prompt.item.clone(), choices(prompt).len() - 1);
        let picks = self.picks_for(&item);
        picks.selected = stepped(picks.selected, forward, last);
        picks.number.clear();
    }
}
