use ratatui::layout::Rect;
use ratatui::text::Span;

use super::input::LineInput;
use super::transcript::wrap;
use super::work::{in_range, item};
use super::{first_selectable, step_row, stepped, App};
use crate::commands::COMMANDS;
use crate::draw::layers::{jump_rows, key_texts};
use crate::draw::list;
use crate::draw::setup::list_rows;
use crate::draw::theme::Theme;
use crate::filter::subsequence;
use crate::jump::{self, Group, Target};
use crate::keys::{Action, Dir, KeyCtx, KeySet};
pub use crate::layout::LayerKind;
use crate::layout::{inside, keys_rows_area, layer_rect, sessions_can_dock, sidebar_can_dock};
use crate::sample::{empty, menu, note, MenuId, RowAction, SidebarRow, Tone};
use crate::source::{Agent, Connection, FormRef, Intent, MenuAct, MenuRow, NodeAct, NodeRef};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layer {
    pub kind: LayerKind,
    pub filter: LineInput,
    pub selected: usize,
    /// The jump bar's one group, when it lists only that.
    pub only: Option<Group>,
}

impl App {
    /// The settings menus are the shell's own; every other menu shows its rows as last read.
    /// A lost source drops the reads still out, so a menu not read by then says why; it still
    /// reads Nodes.
    pub fn menu_rows(&self, id: MenuId) -> (Vec<SidebarRow>, &'static str) {
        let (rows, footer) = menu(id);
        let notes = || {
            empty(id)
                .iter()
                .map(|text| note(text, Tone::Label))
                .collect()
        };
        let failed = |why: &str| {
            let text = format!(" could not read: {why}");
            vec![item(text, Tone::Warn, RowAction::None)]
        };
        let rows = match (id, self.menus.get(&id), &self.connection) {
            (MenuId::NodeSettings | MenuId::AppSettings, ..) => rows.to_vec(),
            (MenuId::General, ..) => {
                let keys = format!(" Keys      {}", self.keymap.set().name());
                let theme = format!(" Theme     {}", self.theme.name());
                let motion = format!(" Motion    {}", if self.motion { "on" } else { "off" });
                let shown = if self.sessions_wanted {
                    "shown"
                } else {
                    "hidden"
                };
                let sessions = format!(" Sessions sidebar  {shown}");
                vec![
                    item(keys, Tone::Plain, RowAction::OpenMenu(MenuId::KeySets)),
                    item(theme, Tone::Plain, RowAction::OpenMenu(MenuId::Themes)),
                    item(motion, Tone::Plain, RowAction::ToggleMotion),
                    item(sessions, Tone::Plain, RowAction::ToggleSessionsSidebar),
                ]
            }
            (MenuId::Themes, ..) => [Theme::Dark, Theme::Light]
                .into_iter()
                .map(|theme| {
                    let mark = if theme == self.theme { '●' } else { ' ' };
                    let text = format!(" {mark} {}", theme.name());
                    item(text, Tone::Plain, RowAction::UseTheme(theme))
                })
                .collect(),
            (MenuId::KeySets, ..) => [KeySet::Regular, KeySet::Vim, KeySet::Emacs]
                .into_iter()
                .map(|set| {
                    let mark = if set == self.keymap.set() { '●' } else { ' ' };
                    let text = format!(" {mark} {}", set.name());
                    item(text, Tone::Plain, RowAction::UseKeys(set))
                })
                .collect(),
            (MenuId::Developer | MenuId::Experimental, ..) => notes(),
            (_, Some(Err(why)), _) => failed(why),
            (_, None, Connection::Lost(why)) if self.source_closed || id != MenuId::Nodes => {
                failed(why)
            }
            (_, None, _) => vec![note(" reading…", Tone::Label)],
            (_, Some(Ok(read)), _) if read.is_empty() => notes(),
            (_, Some(Ok(read)), _) => read
                .iter()
                .enumerate()
                .map(|(index, row)| item(row.text.clone(), row.tone, RowAction::MenuRow(index)))
                .collect(),
        };
        (rows, footer)
    }

    /// The layer showing the menu, on top or beneath, keeps its selection in range; rows read
    /// for another menu move nothing. A menu is in the stack at most once.
    pub(super) fn set_menu(&mut self, id: MenuId, rows: Result<Vec<MenuRow>, String>) {
        if self.for_another_agent(id, &rows) {
            return;
        }
        self.menus.insert(id, rows);
        let shown = self.menu_rows(id).0;
        let showing = self
            .layers
            .iter_mut()
            .find(|layer| layer.kind == LayerKind::Menu(id));
        if let Some(layer) = showing {
            layer.selected = in_range(&shown, layer.selected);
        }
    }

    /// A Profiles answer names its agent only in its rows' acts, so one for an agent chosen
    /// before this one is late.
    fn for_another_agent(&self, id: MenuId, rows: &Result<Vec<MenuRow>, String>) -> bool {
        let (MenuId::Profiles, Ok(rows)) = (id, rows) else {
            return false;
        };
        rows.iter().any(|row| match &row.enter {
            Some(MenuAct::SetAgentProfile { agent, .. }) => {
                self.profiles_of.as_ref() != Some(agent)
            }
            _ => false,
        })
    }

    /// A lost source reads no more intents but the Nodes menu's, so another menu says why at
    /// once.
    pub(super) fn read_menu(&mut self, id: MenuId) {
        let intent = match (id, &self.profiles_of) {
            (MenuId::Profiles, Some(agent)) => Intent::ReadProfiles {
                agent: agent.clone(),
            },
            _ => Intent::ReadMenu(id),
        };
        match &self.connection {
            Connection::Lost(why) if id != MenuId::Nodes => self.set_menu(id, Err(why.clone())),
            _ => self.emit(intent),
        }
    }

    /// Enter, or with `d` the `d` key, on the menu's `row`th row as read. A row without that act
    /// does nothing. More, Profiles and Ask close as they choose, and More's choice acts on the
    /// menu it was opened over.
    pub(super) fn run_row(&mut self, menu: MenuId, row: usize, d: bool) {
        let Some(Ok(rows)) = self.menus.get(&menu) else {
            return;
        };
        let Some(act) = rows
            .get(row)
            .and_then(|row| if d { &row.d } else { &row.enter }.clone())
        else {
            return;
        };
        if matches!(menu, MenuId::More | MenuId::Profiles | MenuId::Ask) {
            self.layers
                .retain(|layer| layer.kind != LayerKind::Menu(menu));
        }
        let menu = match (menu, &self.more) {
            (MenuId::More, Some((over, _))) => *over,
            _ => menu,
        };
        match act {
            MenuAct::OpenSetup => self.push_layer(LayerKind::Setup),
            MenuAct::Insert { text } => {
                self.layers.clear();
                self.act(Action::EnterInput);
                self.slash = None;
                self.leave_shell();
                self.tabs[self.active].input.put_first(&text);
            }
            MenuAct::Open(form) => self.open_form(form),
            MenuAct::ConfirmDelete {
                doc,
                id,
                label,
                name,
            } => self.confirm_delete(doc, id, label, name),
            MenuAct::ChooseProfile { agent, .. } => {
                self.profiles_of = Some(agent);
                self.menus.remove(&MenuId::Profiles);
                self.push_layer(LayerKind::Menu(MenuId::Profiles));
            }
            MenuAct::Node(NodeAct::Use { node, confirmed }) => self.use_node(node, confirmed),
            act @ MenuAct::Node(_) => self.emit(Intent::Act { menu, act }),
            MenuAct::Cancel => {}
            MenuAct::OpenSubagent { session, name } if !self.says_lost() => {
                self.settle_subagent(&session);
                self.open_subagent(session, name);
            }
            MenuAct::DismissSubagent { session } => self.settle_subagent(&session),
            MenuAct::EditQueued { request_doc_id } => self.edit_queued(request_doc_id),
            MenuAct::ChangeQueued {
                request_doc_id,
                change,
            } => self.change_queued(request_doc_id, change),
            MenuAct::RetrySend { request } => self.retry_request(&request),
            MenuAct::DiscardSend { request } => self.discard_request(&request),
            act if !self.says_lost() => self.emit(Intent::Act { menu, act }),
            _ => {}
        }
    }

    /// The current node only closes the layers. Unconfirmed, a draft in any tab asks first.
    pub(super) fn use_node(&mut self, node: NodeRef, confirmed: bool) {
        let current = self.node.as_ref();
        if current.is_some_and(|current| current.did == node.did) {
            self.layers.clear();
            return;
        }
        if !confirmed && self.tabs.iter().any(|tab| tab.holds_input()) {
            let from = current.map_or("", |current| current.name.as_str());
            let says = format!(
                " Your draft stays with {from}. New messages and configuration will use {}.",
                node.name
            );
            let row = |text: &str, tone, enter| MenuRow {
                text: text.to_string(),
                tone,
                enter,
                d: None,
                more: Vec::new(),
            };
            let switch = MenuAct::Node(NodeAct::Use {
                node,
                confirmed: true,
            });
            let rows = vec![
                row(&says, Tone::Label, None),
                row(" Switch node", Tone::Plain, Some(switch)),
                row(" Keep current node", Tone::Plain, Some(MenuAct::Cancel)),
            ];
            self.ask("Switch active node?".to_string(), rows);
            return;
        }
        self.switching_node = true;
        let act = MenuAct::Node(NodeAct::Use {
            node,
            confirmed: true,
        });
        self.emit(Intent::Act {
            menu: MenuId::Nodes,
            act,
        });
    }

    /// `.` on the menu's `row`th row as read: its further acts, titled with the row.
    fn open_more(&mut self, menu: MenuId, row: usize) {
        let Some(Ok(rows)) = self.menus.get(&menu) else {
            return;
        };
        let Some(row) = rows.get(row).filter(|row| !row.more.is_empty()) else {
            return;
        };
        let title = row.text.trim().to_string();
        let choices = row
            .more
            .iter()
            .map(|(label, act)| MenuRow {
                text: format!(" {label}"),
                tone: Tone::Plain,
                enter: Some(act.clone()),
                d: None,
                more: Vec::new(),
            })
            .collect();
        self.more = Some((menu, title));
        self.set_menu(MenuId::More, Ok(choices));
        self.push_layer(LayerKind::Menu(MenuId::More));
    }

    /// The source's question, on top. Each opens fresh, so no cursor left on an earlier question
    /// answers this one. Each row wraps to the layer, keeping its indent.
    pub(super) fn ask(&mut self, title: String, rows: Vec<MenuRow>) {
        self.asked = title;
        let ask = LayerKind::Menu(MenuId::Ask);
        self.layers.retain(|layer| layer.kind != ask);
        self.push_layer(ask);
        let inner = self.top_layer_rect();
        let inner = inner.map_or(usize::MAX, |rect| usize::from(inside(rect).width));
        let rows = rows.into_iter().flat_map(|row| {
            let indent = row.text.len() - row.text.trim_start().len();
            let lines = wrap(&row.text[indent..], inner.saturating_sub(indent));
            lines.into_iter().map(move |line| MenuRow {
                text: format!("{}{line}", &row.text[..indent]),
                ..row.clone()
            })
        });
        self.set_menu(MenuId::Ask, Ok(rows.collect()));
    }

    /// More is titled with the row it was opened for, and Ask with its question.
    pub fn menu_title(&self, id: MenuId) -> &str {
        match (id, &self.more) {
            (MenuId::More, Some((_, title))) => title,
            (MenuId::Ask, _) => &self.asked,
            _ => id.name(),
        }
    }

    pub fn picker_matches(&self, query: &str) -> Vec<&Agent> {
        self.agents
            .iter()
            .filter(|agent| subsequence(query, &agent.name))
            .collect()
    }

    /// A kind already in the stack comes to the top. The bar looks only at the top, because
    /// opening it again over a menu is how depth grows. A menu is read again as it comes up,
    /// and the bar reads the installed workflows.
    pub fn push_layer(&mut self, kind: LayerKind) {
        if kind == LayerKind::Sidebar {
            self.expanded = false;
        }
        let from = match kind {
            LayerKind::Jump => self.layers.len().saturating_sub(1),
            _ => 0,
        };
        let found = self.layers[from..].iter().position(|l| l.kind == kind);
        if let Some(offset) = found {
            let layer = self.layers.remove(from + offset);
            self.layers.push(layer);
        } else {
            let selected = match kind {
                LayerKind::Menu(id) => first_selectable(&self.menu_rows(id).0),
                _ => 0,
            };
            self.layers.push(Layer {
                kind,
                filter: LineInput::default(),
                selected,
                only: None,
            });
        }
        match kind {
            LayerKind::Menu(
                MenuId::NodeSettings
                | MenuId::AppSettings
                | MenuId::More
                | MenuId::Ask
                | MenuId::General
                | MenuId::KeySets
                | MenuId::Themes
                | MenuId::Developer
                | MenuId::Experimental,
            ) => {}
            LayerKind::Menu(id) => self.read_menu(id),
            LayerKind::Jump => {
                self.read_menu(MenuId::Workflows);
                self.read_menu(MenuId::Nodes);
            }
            LayerKind::Setup if found.is_none() => self.open_setup(),
            _ => {}
        }
    }

    pub(super) fn toggle_layer(&mut self, kind: LayerKind) {
        match self.layers.iter().position(|layer| layer.kind == kind) {
            Some(index) => {
                self.layers.remove(index);
            }
            None => self.push_layer(kind),
        }
    }

    pub fn top_layer_rect(&self) -> Option<Rect> {
        let area = self.panes()?.above_status(self.size.0);
        let top = self.layers.last()?;
        let depth = (self.layers.len() - 1) as u16;
        Some(self.layer_rect(top, area, depth, true))
    }

    /// Where `layer` draws in `area` at `depth`: the right pane's across all of it while expanded.
    pub(crate) fn layer_rect(&self, layer: &Layer, area: Rect, depth: u16, on_top: bool) -> Rect {
        if layer.kind == LayerKind::Sidebar && self.expanded {
            return area;
        }
        layer_rect(layer.kind, area, depth, on_top, self.layer_widest(layer))
    }

    /// The widest row, in cells, that `layer` lists: every agent for the picker, every item for
    /// the jump bar and every model for setup, so their boxes keep their size while the filter
    /// narrows the list.
    pub(crate) fn layer_widest(&self, layer: &Layer) -> u16 {
        let cells = |text: &str| Span::raw(text).width();
        let widest = |rows: Vec<SidebarRow>| rows.iter().map(|row| cells(&row.text)).max();
        let widest = match layer.kind {
            LayerKind::Menu(id) => widest(self.menu_rows(id).0),
            LayerKind::Picker => self.agents.iter().map(|agent| cells(&agent.text)).max(),
            LayerKind::Sessions => widest(self.session_rows()),
            LayerKind::Sidebar => widest(self.view_rows(self.view)),
            LayerKind::Jump => {
                let rows = jump_rows(self, layer.only, "");
                rows.iter().map(|row| cells(&row.0)).max()
            }
            LayerKind::Keys => {
                let rows = key_texts(self.keymap.set());
                rows.iter().map(|row| cells(row)).max()
            }
            LayerKind::Setup => self
                .setup
                .as_ref()
                .and_then(|setup| widest(list_rows(setup, true).0)),
            LayerKind::Form => None,
        };
        u16::try_from(widest.unwrap_or_default()).unwrap_or(u16::MAX)
    }

    pub(super) fn act_on_layer(&mut self, action: Action) {
        let took = match self.layers.last().map(|top| top.kind) {
            Some(LayerKind::Setup) => self.act_on_setup(action),
            Some(LayerKind::Form) => self.act_on_form(action),
            _ => false,
        };
        if took {
            return;
        }
        let width = self.size.0;
        let answers = self.layer_answers();
        let reads_diff = self.d_reads_diff();
        let editing = (self.layers.iter())
            .any(|layer| matches!(layer.kind, LayerKind::Form | LayerKind::Setup));
        let Some(top) = self.layers.last_mut() else {
            return;
        };
        match action {
            _ if action.edits_line() => {
                top.filter.edit(action);
                if action.changes_line() {
                    top.selected = 0;
                }
            }
            Action::SecondAct if reads_diff => self.toggle_approval_diff(),
            Action::Submit if answers => self.enter_panel(),
            Action::Choose(n) if answers => self.choose_digit(n),
            Action::Submit => self.submit_layer(),
            Action::Back => self.back(),
            Action::Interrupt => {
                if !top.filter.is_empty() {
                    top.selected = 0;
                }
                self.interrupt();
            }
            Action::NextPane | Action::PrevPane
                if matches!(top.kind, LayerKind::Sessions | LayerKind::Sidebar) =>
            {
                self.step_pane(action == Action::NextPane);
            }
            Action::MoveFocus(Dir::Left | Dir::Up) | Action::PrevPane => self.layers.rotate_left(1),
            Action::MoveFocus(_) | Action::NextPane => self.layers.rotate_right(1),
            Action::Next => self.step_layer(true),
            Action::Prev => self.step_layer(false),
            Action::PageUp | Action::PageDown if top.kind == LayerKind::Sidebar => {
                self.scroll_subagent(action == Action::PageUp, super::By::Page);
            }
            Action::Stop if top.kind == LayerKind::Sidebar => self.act(action),
            Action::Sideways(_) | Action::SidewaysEdge(_) | Action::Expand
                if top.kind == LayerKind::Sidebar =>
            {
                self.act(action)
            }
            Action::SecondAct | Action::More => {
                if let LayerKind::Menu(id) = top.kind {
                    let selected = top.selected;
                    let on = self.menu_rows(id).0.get(selected).map(|row| row.action);
                    match (on, action) {
                        (Some(RowAction::MenuRow(row)), Action::More) => self.open_more(id, row),
                        (Some(RowAction::MenuRow(row)), _) => self.run_row(id, row, true),
                        _ => {}
                    }
                }
            }
            Action::ClosePane => {
                self.layers.pop();
            }
            Action::ToggleSessions | Action::Bracket(false) if !sessions_can_dock(width) => {
                self.toggle_layer(LayerKind::Sessions);
            }
            Action::ToggleSidebar | Action::Bracket(true) if !sidebar_can_dock(width) => {
                self.toggle_sidebar();
            }
            Action::OpenBar if self.ctx() == KeyCtx::Menu => self.push_layer(LayerKind::Jump),
            Action::NewSession => self.push_layer(LayerKind::Picker),
            Action::OpenKeys => self.push_layer(LayerKind::Keys),
            // Clears every layer, and with it what an open form holds.
            Action::SwitchSession if editing => {}
            Action::SwitchSession => self.switch_session(),
            Action::Quit => self.quit = true,
            _ => {}
        }
    }

    pub(super) fn submit_layer(&mut self) {
        let Some(top) = self.layers.last() else {
            return;
        };
        match top.kind {
            LayerKind::Picker => {
                let matches = self.picker_matches(top.filter.text());
                let picked = matches
                    .get(top.selected)
                    .and_then(|picked| self.agents.iter().position(|agent| agent.id == picked.id));
                if let Some(agent) = picked {
                    self.open_tab_with_agent(agent);
                }
            }
            LayerKind::Menu(id) => {
                match self.menu_rows(id).0.get(top.selected).map(|row| row.action) {
                    Some(RowAction::OpenMenu(next)) => self.push_layer(LayerKind::Menu(next)),
                    Some(RowAction::MenuRow(row)) => self.run_row(id, row, false),
                    Some(RowAction::NodeForm) => self.open_form(FormRef::Node),
                    Some(RowAction::UseKeys(set)) => {
                        self.layers.pop();
                        self.use_keys(set);
                    }
                    Some(RowAction::UseTheme(theme)) => {
                        self.layers.pop();
                        self.theme = theme;
                        self.save_prefs();
                    }
                    Some(RowAction::ToggleMotion) => {
                        self.motion = !self.motion;
                        self.save_prefs();
                    }
                    Some(RowAction::ToggleSessionsSidebar) => {
                        self.sessions_wanted = !self.sessions_wanted;
                        self.sessions_start = self.sessions_wanted;
                        self.recheck_focus();
                        self.save_prefs();
                    }
                    Some(RowAction::NotWired) => self.not_wired(),
                    _ => {}
                }
            }
            LayerKind::Sessions => self.activate_session_row(),
            LayerKind::Sidebar => self.activate_view_row(),
            LayerKind::Jump => self.submit_jump(top.selected),
            LayerKind::Setup => self.submit_setup(),
            LayerKind::Keys | LayerKind::Form => {}
        }
    }

    fn submit_jump(&mut self, selected: usize) {
        let Some(item) = self.jump_items().into_iter().nth(selected) else {
            return;
        };
        match item.target {
            Target::Session(row) => self.open_session(row),
            Target::Agent(agent) => self.open_tab_with_agent(agent),
            Target::Menu(id) => self.push_layer(LayerKind::Menu(id)),
            Target::Workflow(row) => self.run_row(MenuId::Workflows, row, false),
            Target::NodeRow(row) => self.run_row(MenuId::Nodes, row, false),
            Target::LastNode => {
                if let Some(last) = self.last_node.clone() {
                    self.use_node(last, false);
                }
            }
            Target::Command(index) => self.run_effect(COMMANDS[index].effect),
        }
    }

    pub(super) fn jump_items(&self) -> Vec<jump::JumpItem> {
        let top = self.layers.last();
        let query = top.map_or("", |top| top.filter.text());
        jump::items(self, top.and_then(|top| top.only), query)
    }

    /// The jump bar with only its sessions.
    pub(super) fn switch_session(&mut self) {
        self.push_layer(LayerKind::Jump);
        if let Some(top) = self.layers.last_mut() {
            top.only = Some(Group::Sessions);
            top.selected = 0;
        }
    }

    pub(super) fn step_layer(&mut self, forward: bool) {
        let rect = self.top_layer_rect();
        let Some(top) = self.layers.last_mut() else {
            return;
        };
        match top.kind {
            LayerKind::Picker => {
                let query = top.filter.text().to_string();
                let max = self.picker_matches(&query).len().saturating_sub(1);
                if let Some(top) = self.layers.last_mut() {
                    top.selected = stepped(top.selected, forward, max);
                }
            }
            LayerKind::Menu(id) => {
                let rows = self.menu_rows(id).0;
                if let Some(top) = self.layers.last_mut() {
                    top.selected = step_row(&rows, top.selected, forward);
                }
            }
            LayerKind::Keys => {
                if let Some(rect) = rect {
                    let rows = keys_rows_area(rect);
                    let lines = list::lines(&key_texts(self.keymap.set()), rows.width);
                    let max = lines.len().saturating_sub(usize::from(rows.height));
                    top.selected = stepped(top.selected, forward, max);
                }
            }
            LayerKind::Sessions => self.step_session(forward),
            LayerKind::Sidebar => self.step_sidebar(forward),
            LayerKind::Setup => {
                if let Some(setup) = &mut self.setup {
                    setup.step_row(forward);
                }
            }
            LayerKind::Jump => {
                let max = self.jump_items().len().saturating_sub(1);
                if let Some(top) = self.layers.last_mut() {
                    top.selected = stepped(top.selected, forward, max);
                }
            }
            LayerKind::Form => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::Receiver;

    use super::*;
    use crate::app::{Mode, Pane};
    use crate::draw::theme;
    use crate::keys::KeySet::{Emacs, Regular, Vim};
    use crate::layout::{EDGE, KEYS_FULL_W};
    use crate::sample::{self, MENUS};
    use crate::source::{
        Day, Doc, EditedChoice, FormRef, NodeAct, NodeRef, PackAct, Prefs, Session, SessionState,
        Update,
    };
    use crate::testing::{
        buffer, connected, drain, find, kinds, press, screen, shows_words, type_text,
        with_right_pane, with_sample_session,
    };
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::Event;
    use ratatui::Terminal;

    const ACCOUNTS: LayerKind = LayerKind::Menu(MenuId::Accounts);
    const TOOLS: LayerKind = LayerKind::Menu(MenuId::Tools);
    const TASKS: LayerKind = LayerKind::Menu(MenuId::Tasks);
    const SKILLS: LayerKind = LayerKind::Menu(MenuId::Skills);
    const MORE: LayerKind = LayerKind::Menu(MenuId::More);
    const APP: LayerKind = LayerKind::Menu(MenuId::AppSettings);

    fn menu_row(text: &str, enter: Option<MenuAct>, d: Option<MenuAct>) -> MenuRow {
        MenuRow {
            text: text.to_string(),
            tone: Tone::Plain,
            enter,
            d,
            more: Vec::new(),
        }
    }

    fn with_more(text: &str, more: &[(&str, MenuAct)]) -> MenuRow {
        let more = more
            .iter()
            .map(|(label, act)| (label.to_string(), act.clone()))
            .collect();
        MenuRow {
            more,
            ..menu_row(text, None, None)
        }
    }

    fn plain(texts: &[&str]) -> Vec<MenuRow> {
        texts
            .iter()
            .map(|text| menu_row(text, None, None))
            .collect()
    }

    fn read(app: &mut App, menu: MenuId, rows: Vec<MenuRow>) {
        app.apply(Update::Menu {
            menu,
            rows: Ok(rows),
        });
    }

    fn shown(app: &App, id: MenuId) -> Vec<(String, Tone)> {
        let rows = app.menu_rows(id).0;
        rows.iter()
            .map(|row| (row.text.to_string(), row.tone))
            .collect()
    }

    fn selected_text(app: &App, id: MenuId) -> String {
        let top = app.layers.last().expect("a layer");
        app.menu_rows(id).0[top.selected].text.to_string()
    }

    fn top(app: &App) -> LayerKind {
        app.layers.last().expect("a layer").kind
    }

    const NODE: LayerKind = LayerKind::Menu(MenuId::NodeSettings);

    fn row_named(id: MenuId, name: &str) -> usize {
        menu(id)
            .0
            .iter()
            .position(|row| row.text.trim() == name)
            .expect(name)
    }

    #[test]
    fn the_bar_opens_both_settings_menus() {
        let mut app = App::new(Vim, 132, 36);
        press(&mut app, "ctrl-p enter");
        assert_eq!(top(&app), NODE);
        press(&mut app, "esc ctrl-n enter");
        assert_eq!(top(&app), LayerKind::Menu(MenuId::AppSettings));
    }

    #[test]
    fn node_settings_lists_every_desktop_section() {
        let mut app = App::new(Vim, 132, 36);
        app.push_layer(NODE);
        let s = screen(&app);
        for text in [
            " CONFIGURE ",
            " Node ",
            " Agents ",
            " Skills ",
            " Providers ",
            " AUTOMATION ",
            " Tasks ",
            " Triggers ",
            " Schedules ",
            " Event sources ",
            " Workflows ",
            " TOOLS ",
            " Tools ",
            " Remote Tools ",
            " Allowed folders ",
            " PACKS ",
            " Packs ",
            " UX Plugins ",
        ] {
            assert!(find(&s, text).is_some(), "{text}");
        }
    }

    #[test]
    fn node_settings_lists_sharing_after_providers() {
        let texts: Vec<_> = menu(MenuId::NodeSettings)
            .0
            .iter()
            .map(|row| row.text.to_string())
            .collect();
        let providers = texts.iter().position(|text| text == " Providers");
        assert_eq!(
            texts
                .get(providers.expect("Providers") + 1)
                .map(String::as_str),
            Some(" Sharing")
        );

        let (mut app, intended) = connected(Vim, 132, 36);
        app.push_layer(NODE);
        assert!(find(&screen(&app), " UX Plugins ").is_some());
        app.layers[0].selected = row_named(MenuId::NodeSettings, "Sharing");
        press(&mut app, "enter");
        assert_eq!(top(&app), LayerKind::Menu(MenuId::Sharing));
        assert_eq!(drain(&intended), [Intent::ReadMenu(MenuId::Sharing)]);
    }

    #[test]
    fn app_settings_lists_its_three_sections() {
        let mut app = App::new(Vim, 132, 36);
        app.push_layer(LayerKind::Menu(MenuId::AppSettings));
        let s = screen(&app);
        for text in ["General", "Developer", "Experimental features"] {
            assert!(find(&s, text).is_some(), "{text}");
        }
    }

    #[test]
    fn a_section_with_a_menu_stacks_it() {
        for (name, opens) in [
            ("Agents", MenuId::Agents),
            ("Providers", MenuId::Accounts),
            ("Tasks", MenuId::Tasks),
            ("Tools", MenuId::Tools),
        ] {
            let mut app = App::new(Vim, 132, 36);
            app.push_layer(NODE);
            app.layers[0].selected = row_named(MenuId::NodeSettings, name);
            press(&mut app, "enter");
            assert_eq!(kinds(&app), [NODE, LayerKind::Menu(opens)]);
            press(&mut app, "esc");
            assert_eq!(kinds(&app), [NODE]);
        }
    }

    #[test]
    fn node_settings_rows_open_their_sections() {
        for (name, id) in [
            ("Skills", MenuId::Skills),
            ("Triggers", MenuId::Triggers),
            ("Schedules", MenuId::Schedules),
            ("Event sources", MenuId::EventSources),
            ("Remote Tools", MenuId::RemoteTools),
            ("Allowed folders", MenuId::AllowedFolders),
            ("Packs", MenuId::Packs),
            ("UX Plugins", MenuId::UxPlugins),
        ] {
            let (mut app, intended) = connected(Vim, 132, 36);
            app.push_layer(NODE);
            app.layers[0].selected = row_named(MenuId::NodeSettings, name);
            press(&mut app, "enter");
            assert_eq!(kinds(&app), [NODE, LayerKind::Menu(id)], "{name}");
            assert_eq!(drain(&intended), [Intent::ReadMenu(id)], "{name}");
            assert!(find(&screen(&app), &format!(" {} ", id.name())).is_some());
        }

        let (mut app, intended) = connected(Vim, 132, 36);
        app.push_layer(NODE);
        app.layers[0].selected = row_named(MenuId::NodeSettings, "Node");
        press(&mut app, "enter");
        assert_eq!(kinds(&app), [NODE, LayerKind::Form]);
        let node = Intent::OpenForm {
            form: FormRef::Node,
            opening: 1,
        };
        assert_eq!(drain(&intended), [node]);
    }

    #[test]
    fn an_empty_section_says_what_the_desktop_says() {
        let (mut app, _intended) = connected(Vim, 132, 36);
        app.push_layer(LayerKind::Menu(MenuId::AllowedFolders));
        read(&mut app, MenuId::AllowedFolders, Vec::new());
        assert_eq!(
            shown(&app, MenuId::AllowedFolders),
            [
                (" None added.".to_string(), Tone::Label),
                (
                    " The working folder is always readable. Other paths are asked about."
                        .to_string(),
                    Tone::Label
                ),
            ]
        );
        let s = screen(&app);
        assert!(find(&s, "None added.").is_some());
        assert!(find(&s, "The working folder is always readable.").is_some());
        assert_eq!(find(&s, " none"), None);
    }

    #[test]
    fn a_section_menu_shows_the_desktops_copy_uncut() {
        for (set, back) in [(Vim, "esc back"), (Emacs, "ctrl-g back")] {
            let (mut app, _intended) = connected(set, 132, 36);
            app.push_layer(LayerKind::Menu(MenuId::AllowedFolders));
            read(&mut app, MenuId::AllowedFolders, Vec::new());
            let s = screen(&app);
            let note = " The working folder is always readable. Other paths are asked about.";
            let footer = format!(" d read only or read and write · . more · {back}");
            assert!(find(&s, note).is_some(), "{set:?}");
            assert!(find(&s, &footer).is_some(), "{set:?}");
        }
    }

    #[test]
    fn a_profiles_answer_for_another_agent_is_dropped() {
        let (mut app, intended) = connected(Vim, 132, 36);
        app.push_layer(LayerKind::Menu(MenuId::Agents));
        let choose = MenuAct::ChooseProfile {
            agent: "a1".to_string(),
            name: "Engineer".to_string(),
        };
        let rows = vec![with_more(" Engineer", &[("Inference profile…", choose)])];
        read(&mut app, MenuId::Agents, rows);
        press(&mut app, ". enter");
        intended.try_iter().for_each(drop);
        let profile = |agent: &str| {
            let set = MenuAct::SetAgentProfile {
                agent: agent.to_string(),
                name: agent.to_string(),
                profile: "opus".to_string(),
                label: "Claude Opus".to_string(),
            };
            vec![menu_row(&format!("   Opus for {agent}"), Some(set), None)]
        };
        let reading = [(" reading…".to_string(), Tone::Label)];

        read(&mut app, MenuId::Profiles, profile("a2"));
        assert_eq!(shown(&app, MenuId::Profiles), reading);

        app.apply(Update::Menu {
            menu: MenuId::Profiles,
            rows: Err("gone".to_string()),
        });
        let why = (" could not read: gone".to_string(), Tone::Warn);
        assert_eq!(shown(&app, MenuId::Profiles), [why]);

        read(&mut app, MenuId::Profiles, profile("a1"));
        let rows = [("   Opus for a1".to_string(), Tone::Plain)];
        assert_eq!(shown(&app, MenuId::Profiles), rows);
    }

    #[test]
    fn dot_opens_the_rows_more_menu_and_runs_its_choice() {
        let (mut app, intended) = connected(Vim, 132, 36);
        app.push_layer(SKILLS);
        let duplicate = MenuAct::Duplicate(Doc::Skill, "s1".to_string());
        let rows = vec![
            with_more(" Code review", &[("Duplicate", duplicate.clone())]),
            menu_row(" bare", None, None),
        ];
        read(&mut app, MenuId::Skills, rows);
        intended.try_iter().for_each(drop);

        press(&mut app, ".");
        assert_eq!(kinds(&app), [SKILLS, MORE]);
        assert_eq!(drain(&intended), [], "More reads nothing");
        let rect = app.top_layer_rect().expect("More");
        let s = screen(&app);
        assert!(s[usize::from(rect.y + 1)].contains(" Code review "));
        assert!(find(&s, " Duplicate").is_some());
        assert!(find(&s, " enter choose · esc back").is_some());

        press(&mut app, "enter");
        let act = Intent::Act {
            menu: MenuId::Skills,
            act: duplicate,
        };
        assert_eq!(drain(&intended), [act]);
        assert_eq!(kinds(&app), [SKILLS]);

        press(&mut app, "j .");
        assert_eq!(kinds(&app), [SKILLS], "a row without more ignores it");
        assert_eq!(drain(&intended), []);
    }

    #[test]
    fn delete_from_more_asks_for_the_name() {
        let (mut app, intended) = connected(Vim, 132, 36);
        app.push_layer(SKILLS);
        let delete = MenuAct::ConfirmDelete {
            doc: Doc::Skill,
            id: "s1".to_string(),
            label: "Review".to_string(),
            name: "review".to_string(),
        };
        let rows = vec![with_more(" Review", &[("Delete skill…", delete)])];
        read(&mut app, MenuId::Skills, rows);
        intended.try_iter().for_each(drop);

        press(&mut app, ". enter");
        assert_eq!(kinds(&app), [SKILLS, LayerKind::Form]);
        assert!(find(&screen(&app), " Delete Review? ").is_some());
        assert_eq!(drain(&intended), []);
    }

    #[test]
    fn p_is_gone_and_profiles_come_from_more() {
        let (mut app, intended) = connected(Vim, 132, 36);
        let agents = LayerKind::Menu(MenuId::Agents);
        let profiles = LayerKind::Menu(MenuId::Profiles);
        app.push_layer(agents);
        let choose = |agent: &str, name: &str| {
            let (agent, name) = (agent.to_string(), name.to_string());
            [("Inference profile…", MenuAct::ChooseProfile { agent, name })]
        };
        let rows = vec![
            with_more(" Engineer", &choose("a1", "Engineer")),
            with_more(" Reviewer", &choose("a2", "Reviewer")),
        ];
        read(&mut app, MenuId::Agents, rows);
        intended.try_iter().for_each(drop);

        press(&mut app, "p");
        assert_eq!(kinds(&app), [agents]);
        assert_eq!(drain(&intended), []);

        press(&mut app, ". enter");
        assert_eq!(kinds(&app), [agents, profiles]);
        let agent = "a1".to_string();
        assert_eq!(drain(&intended), [Intent::ReadProfiles { agent }]);
        assert!(find(&screen(&app), " Inference profile ").is_some());

        let set = MenuAct::SetAgentProfile {
            agent: "a1".to_string(),
            name: "Engineer".to_string(),
            profile: "opus".to_string(),
            label: "Claude Opus".to_string(),
        };
        let rows = vec![
            menu_row(" ● Claude Sonnet", None, None),
            menu_row("   Claude Opus", Some(set.clone()), None),
        ];
        read(&mut app, MenuId::Profiles, rows);
        press(&mut app, "j enter");
        let act = Intent::Act {
            menu: MenuId::Profiles,
            act: set,
        };
        assert_eq!(drain(&intended), [act]);
        assert_eq!(kinds(&app), [agents]);

        press(&mut app, "j . enter");
        let agent = "a2".to_string();
        assert_eq!(drain(&intended), [Intent::ReadProfiles { agent }]);
        assert_eq!(
            shown(&app, MenuId::Profiles),
            [(" reading…".to_string(), Tone::Label)],
            "another agent's profiles are not shown for this one"
        );
    }

    #[test]
    fn app_settings_saves_the_key_set() {
        let (mut app, intended) = connected(Vim, 132, 36);
        let (general, sets) = (
            LayerKind::Menu(MenuId::General),
            LayerKind::Menu(MenuId::KeySets),
        );
        app.push_layer(APP);
        app.layers[0].selected = row_named(MenuId::AppSettings, "General");
        press(&mut app, "enter");
        assert_eq!(kinds(&app), [APP, general]);
        assert_eq!(drain(&intended), [], "General reads nothing");
        let s = screen(&app);
        assert!(find(&s, " Keys      vim").is_some());
        assert!(find(&s, " enter change · esc back").is_some());

        press(&mut app, "enter");
        assert_eq!(kinds(&app), [APP, general, sets]);
        press(&mut app, "down down enter");
        assert_eq!(app.keymap.set(), Emacs);
        assert_eq!(
            drain(&intended),
            [Intent::SavePrefs(Prefs {
                keys: Emacs,
                theme: Theme::Dark,
                motion: true,
                sessions: true,
                side: None,
            })]
        );
        assert_eq!(kinds(&app), [APP, general]);
        assert!(find(&screen(&app), " Keys      emacs").is_some());
    }

    #[test]
    fn general_sets_the_theme_and_saves_every_pref() {
        let (mut app, intended) = connected(Regular, 132, 36);
        app.push_layer(LayerKind::Menu(MenuId::General));
        assert!(shows_words(&screen(&app), "Theme dark"));
        press(&mut app, "down enter");
        assert_eq!(
            kinds(&app),
            [
                LayerKind::Menu(MenuId::General),
                LayerKind::Menu(MenuId::Themes)
            ]
        );
        assert_eq!(
            shown(&app, MenuId::Themes),
            [
                (" ● dark".to_string(), Tone::Plain),
                ("   light".to_string(), Tone::Plain)
            ]
        );
        press(&mut app, "down enter");
        assert_eq!(app.theme, Theme::Light);
        let saved = Prefs {
            keys: Regular,
            theme: Theme::Light,
            motion: true,
            sessions: true,
            side: None,
        };
        assert_eq!(drain(&intended), [Intent::SavePrefs(saved)]);
        assert!(shows_words(&screen(&app), "Theme light"));
    }

    #[test]
    fn the_motion_row_turns_motion_off_and_saves_it() {
        let (mut app, intended) = connected(Regular, 132, 36);
        app.push_layer(LayerKind::Menu(MenuId::General));
        assert!(shows_words(&screen(&app), "Motion on"));
        press(&mut app, "down down enter");
        assert!(!app.motion);
        let saved = Prefs {
            keys: Regular,
            theme: Theme::Dark,
            motion: false,
            sessions: true,
            side: None,
        };
        assert_eq!(drain(&intended), [Intent::SavePrefs(saved)]);
        assert_eq!(kinds(&app), [LayerKind::Menu(MenuId::General)]);
        assert!(shows_words(&screen(&app), "Motion off"));
    }

    fn with_a_session(prefs: Prefs) -> (App, Receiver<Intent>) {
        let (mut app, intended) = connected(Regular, 132, 36);
        app.apply_prefs(prefs);
        app.apply(Update::Sessions(vec![Session {
            id: "s1".to_string(),
            name: "earlier work".to_string(),
            tab: "earlier".to_string(),
            agent: "a1".to_string(),
            day: Day::Today,
            state: SessionState::Idle,
        }]));
        (app, intended)
    }

    fn lists_sessions(app: &App) -> bool {
        find(&screen(app), "earlier work").is_some()
    }

    #[test]
    fn a_shell_saved_with_the_sidebar_hidden_starts_without_it() {
        let shown = connected(Regular, 132, 36).0.prefs();
        assert!(lists_sessions(&with_a_session(shown).0));

        let hidden = Prefs {
            sessions: false,
            ..shown
        };
        let (mut app, intended) = with_a_session(hidden);
        assert!(!lists_sessions(&app));
        press(&mut app, "ctrl-b");
        assert!(lists_sessions(&app));
        assert_eq!(drain(&intended), [], "ctrl-b saves nothing");
    }

    #[test]
    fn the_sessions_sidebar_row_hides_it_here_and_in_the_next_shell() {
        let start = connected(Regular, 132, 36).0.prefs();
        let (mut app, intended) = with_a_session(start);
        app.push_layer(LayerKind::Menu(MenuId::General));
        assert!(shows_words(&screen(&app), "Sessions sidebar shown"));
        press(&mut app, "down down down enter");
        assert!(shows_words(&screen(&app), "Sessions sidebar hidden"));
        let saved = Prefs {
            sessions: false,
            ..start
        };
        assert_eq!(drain(&intended), [Intent::SavePrefs(saved)]);
        press(&mut app, "esc");
        assert!(!lists_sessions(&app));
        assert!(!lists_sessions(&with_a_session(saved).0));
    }

    #[test]
    fn a_later_save_keeps_the_saved_sidebar_choice_over_a_ctrl_b() {
        let start = connected(Regular, 132, 36).0.prefs();
        let (mut app, intended) = with_a_session(start);
        press(&mut app, "ctrl-b");
        assert!(!lists_sessions(&app));
        app.push_layer(LayerKind::Menu(MenuId::General));
        assert!(shows_words(&screen(&app), "Sessions sidebar hidden"));
        press(&mut app, "down down enter");
        let saved = Prefs {
            motion: false,
            ..start
        };
        assert_eq!(drain(&intended), [Intent::SavePrefs(saved)]);
    }

    #[test]
    fn switching_nodes_keeps_the_sidebar_as_it_is() {
        let node = |did: &str| NodeRef {
            did: did.to_string(),
            name: did.to_string(),
            local: false,
        };
        let start = connected(Regular, 132, 36).0.prefs();
        let (mut app, _intended) = with_a_session(start);
        app.apply(Update::Node(node("did:key:a")));
        press(&mut app, "ctrl-b");
        app.apply(Update::Node(node("did:key:b")));
        assert!(!app.sessions_wanted);
        assert_eq!(app.prefs(), start);
    }

    #[test]
    fn switching_keys_from_the_bar_lists_each_set() {
        let (mut app, intended) = connected(Regular, 132, 36);
        press(&mut app, "ctrl-p");
        intended.try_iter().for_each(drop);
        type_text(&mut app, "Switch key set");
        press(&mut app, "enter");
        assert_eq!(kinds(&app), [LayerKind::Menu(MenuId::KeySets)]);
        let s = screen(&app);
        for row in [" ● regular", "   vim", "   emacs", " enter use · esc back"] {
            assert!(find(&s, row).is_some(), "{row}");
        }
        assert_eq!(drain(&intended), [], "the list reads nothing");

        press(&mut app, "down enter");
        assert_eq!(app.keymap.set(), Vim);
        assert_eq!(
            drain(&intended),
            [Intent::SavePrefs(Prefs {
                keys: Vim,
                theme: Theme::Dark,
                motion: true,
                sessions: true,
                side: None,
            })]
        );
        assert!(app.layers.is_empty());
    }

    #[test]
    fn developer_and_experimental_say_there_is_nothing_here() {
        for (name, id) in [
            ("Developer", MenuId::Developer),
            ("Experimental features", MenuId::Experimental),
        ] {
            let (mut app, intended) = connected(Vim, 132, 36);
            app.push_layer(APP);
            app.layers[0].selected = row_named(MenuId::AppSettings, name);
            press(&mut app, "enter");
            assert_eq!(kinds(&app), [APP, LayerKind::Menu(id)], "{name}");
            let s = screen(&app);
            assert!(find(&s, " Nothing to set up here on this computer.").is_some());
            assert!(find(&s, &format!(" {} ", id.name())).is_some());
            assert_eq!(drain(&intended), [], "{name}");
        }
    }

    #[test]
    fn every_settings_row_can_be_reached_at_60_by_16() {
        let mut app = App::new(Vim, 60, 16);
        app.push_layer(NODE);
        let rows = menu(MenuId::NodeSettings).0;
        for row in rows.iter().filter(|row| row.selectable()) {
            assert!(
                find(&screen(&app), row.text.trim()).is_some(),
                "{}",
                row.text
            );
            press(&mut app, "j");
        }
        assert_eq!(app.layers[0].selected, rows.len() - 1);
    }

    #[test]
    fn undocked_toggle_opens_a_layer_and_leaves_wanted() {
        let mut app = with_right_pane(App::new(Vim, 70, 24));
        press(&mut app, "esc ctrl-w [");
        assert_eq!(top(&app), LayerKind::Sessions);
        assert!(app.wanted().sessions);
        let s = screen(&app);
        assert!(find(&s, "TODAY").is_some());
        assert_eq!(find(&s, "esc close   j/k move"), Some((22, 2)));
        press(&mut app, "esc");
        assert!(app.layers.is_empty());

        let mut app = with_right_pane(App::new(Vim, 104, 30));
        press(&mut app, "esc ctrl-w ]");
        assert_eq!(top(&app), LayerKind::Sidebar);
        assert!(app.wanted().sidebar);
        press(&mut app, "ctrl-w ]");
        assert!(app.layers.is_empty());

        let mut app = with_right_pane(App::new(Emacs, 70, 24));
        press(&mut app, "ctrl-x ]");
        assert_eq!(top(&app), LayerKind::Sidebar);
        press(&mut app, "ctrl-x ]");
        assert!(app.layers.is_empty());
    }

    #[test]
    fn a_wanted_flag_set_off_still_opens_the_layer() {
        let mut app = with_right_pane(App::new(Vim, 132, 36));
        press(&mut app, "esc ctrl-w ]");
        app.handle(Event::Resize(104, 30));
        press(&mut app, "ctrl-w ]");
        assert_eq!(top(&app), LayerKind::Sidebar);
        assert!(!app.wanted().sidebar);
    }

    #[test]
    fn ctrl_w_with_nothing_on_that_side_opens_the_layer() {
        let mut app = with_right_pane(App::new(Vim, 70, 24));
        press(&mut app, "esc ctrl-w h");
        assert_eq!(top(&app), LayerKind::Sessions);
        assert_eq!(app.focus, Pane::Agent);

        let mut app = with_right_pane(App::new(Vim, 70, 24));
        press(&mut app, "esc ctrl-w l");
        assert_eq!(top(&app), LayerKind::Sidebar);

        let mut app = with_right_pane(App::new(Vim, 104, 30));
        press(&mut app, "esc ctrl-w l");
        assert_eq!(top(&app), LayerKind::Sidebar);

        let mut app = with_right_pane(App::new(Vim, 132, 36));
        press(&mut app, "esc ctrl-w ]");
        press(&mut app, "ctrl-w l");
        assert!(app.layers.is_empty());
        assert_eq!(app.focus, Pane::Agent);

        let mut app = with_right_pane(App::new(Vim, 110, 30));
        press(&mut app, "esc ctrl-w [");
        press(&mut app, "ctrl-w h");
        assert!(app.layers.is_empty());
    }

    #[test]
    fn widening_closes_the_layer_and_docks_if_wanted() {
        let mut app = App::new(Vim, 70, 24);
        press(&mut app, "esc ctrl-w [");
        app.handle(Event::Resize(132, 36));
        assert!(app.layers.is_empty());
        assert_eq!(find(&screen(&app), "TODAY"), Some((1, 3)));

        let mut app = App::new(Vim, 132, 36);
        press(&mut app, "esc ctrl-w [");
        app.handle(Event::Resize(70, 24));
        press(&mut app, "ctrl-w [");
        assert_eq!(top(&app), LayerKind::Sessions);
        app.handle(Event::Resize(132, 36));
        assert!(app.layers.is_empty());
        assert_eq!(find(&screen(&app), "TODAY"), None);

        let mut app = App::new(Vim, 70, 24);
        press(&mut app, "esc ctrl-w [");
        app.push_layer(ACCOUNTS);
        app.handle(Event::Resize(132, 36));
        assert_eq!(kinds(&app), [ACCOUNTS]);

        let mut app = App::new(Vim, 70, 24);
        press(&mut app, "esc ctrl-w ]");
        app.handle(Event::Resize(104, 30));
        assert_eq!(top(&app), LayerKind::Sidebar);
        app.handle(Event::Resize(120, 30));
        assert!(app.layers.is_empty());
    }

    #[test]
    fn top_layer_owns_the_keyboard_and_movement_cycles() {
        for (set, cycle) in [(Vim, "ctrl-w l"), (Emacs, "ctrl-x o")] {
            let mut app = App::new(set, 132, 36);
            app.push_layer(ACCOUNTS);
            app.push_layer(TOOLS);
            press(&mut app, "esc");
            assert_eq!(kinds(&app), [ACCOUNTS]);
            app.push_layer(TOOLS);
            press(&mut app, cycle);
            assert_eq!(kinds(&app), [TOOLS, ACCOUNTS]);
            press(&mut app, cycle);
            assert_eq!(kinds(&app), [ACCOUNTS, TOOLS]);
        }

        let mut app = App::new(Vim, 132, 36);
        app.push_layer(ACCOUNTS);
        app.push_layer(TOOLS);
        press(&mut app, "ctrl-w h");
        assert_eq!(app.focus, Pane::Agent);
        assert_eq!(kinds(&app), [TOOLS, ACCOUNTS]);

        let mut app = App::new(Emacs, 132, 36);
        app.push_layer(ACCOUNTS);
        type_text(&mut app, "x");
        assert!(app.tabs[0].input.is_empty());
    }

    #[test]
    fn three_layers_cycle_both_ways() {
        let mut app = App::new(Vim, 132, 36);
        let status = LayerKind::Menu(MenuId::Status);
        app.push_layer(ACCOUNTS);
        app.push_layer(TOOLS);
        app.push_layer(status);
        press(&mut app, "ctrl-w l");
        assert_eq!(kinds(&app), [status, ACCOUNTS, TOOLS]);
        press(&mut app, "ctrl-w h");
        assert_eq!(kinds(&app), [ACCOUNTS, TOOLS, status]);
        press(&mut app, "ctrl-w k");
        assert_eq!(kinds(&app), [TOOLS, status, ACCOUNTS]);
        press(&mut app, "ctrl-w j");
        assert_eq!(kinds(&app), [ACCOUNTS, TOOLS, status]);
    }

    #[test]
    fn toggles_at_a_docking_width_wait_while_a_layer_is_open() {
        let mut app = with_right_pane(App::new(Vim, 132, 36));
        app.push_layer(ACCOUNTS);
        press(&mut app, "ctrl-w ]");
        assert!(app.wanted().sidebar);
        assert_eq!(kinds(&app), [ACCOUNTS]);
    }

    #[test]
    fn close_pane_closes_the_top_layer() {
        let mut app = App::new(Vim, 132, 36);
        app.push_layer(ACCOUNTS);
        press(&mut app, "ctrl-w q");
        assert!(app.layers.is_empty());
        assert_eq!(app.tabs.len(), 1);
    }

    #[test]
    fn a_layer_on_top_of_itself_does_not_stack() {
        let mut app = App::new(Emacs, 132, 36);
        press(&mut app, "ctrl-x t ctrl-x t");
        assert_eq!(kinds(&app), [LayerKind::Picker]);
        press(&mut app, "ctrl-x ?");
        assert_eq!(kinds(&app), [LayerKind::Picker, LayerKind::Keys]);
    }

    #[test]
    fn a_kind_in_the_stack_comes_to_the_top_instead_of_stacking() {
        let mut app = App::new(Emacs, 132, 36);
        press(&mut app, "ctrl-x t");
        type_text(&mut app, "re");
        press(&mut app, "ctrl-x ? ctrl-x t");
        assert_eq!(kinds(&app), [LayerKind::Keys, LayerKind::Picker]);
        assert_eq!(app.layers[1].filter.text(), "re");
        press(&mut app, "ctrl-x ? ctrl-x t ctrl-x ?");
        assert_eq!(kinds(&app), [LayerKind::Picker, LayerKind::Keys]);

        let mut app = App::new(Vim, 132, 36);
        app.push_layer(ACCOUNTS);
        app.push_layer(TOOLS);
        app.push_layer(ACCOUNTS);
        assert_eq!(kinds(&app), [TOOLS, ACCOUNTS]);
    }

    #[test]
    fn only_the_bar_grows_the_stack() {
        let mut app = App::new(Vim, 132, 36);
        app.push_layer(ACCOUNTS);
        app.push_layer(LayerKind::Jump);
        app.push_layer(ACCOUNTS);
        app.push_layer(LayerKind::Jump);
        assert_eq!(kinds(&app), [LayerKind::Jump, ACCOUNTS, LayerKind::Jump]);
        app.push_layer(LayerKind::Jump);
        assert_eq!(app.layers.len(), 3);
    }

    #[test]
    fn d_does_nothing_outside_a_menu() {
        for kind in [LayerKind::Keys, LayerKind::Sessions, LayerKind::Sidebar] {
            let mut app = App::new(Vim, 70, 24);
            app.push_layer(kind);
            press(&mut app, "d");
            assert_eq!(app.notice, None, "{kind:?}");
        }
    }

    #[test]
    fn a_sample_menu_row_takes_no_act() {
        let mut app = App::new(Vim, 132, 36);
        app.push_layer(ACCOUNTS);
        assert!(find(&screen(&app), "signed in").is_some());
        press(&mut app, "j");
        assert_eq!(app.layers[0].selected, 1);
        for key in ["enter", "d"] {
            press(&mut app, key);
            assert_eq!(app.notice, None, "{key}");
            assert_eq!(kinds(&app), [ACCOUNTS]);
        }
    }

    #[test]
    fn menu_rows_skip_headers_and_clamp() {
        let mut app = App::new(Vim, 132, 36);
        app.push_layer(NODE);
        assert_eq!(
            app.layers[0].selected,
            row_named(MenuId::NodeSettings, "Node")
        );
        press(&mut app, "j j j j j");
        assert_eq!(
            app.layers[0].selected,
            row_named(MenuId::NodeSettings, "Tasks")
        );
        press(&mut app, "k");
        assert_eq!(
            app.layers[0].selected,
            row_named(MenuId::NodeSettings, "Sharing")
        );
        press(&mut app, "k k k k k");
        assert_eq!(
            app.layers[0].selected,
            row_named(MenuId::NodeSettings, "Node")
        );
        for _ in 0..20 {
            press(&mut app, "j");
        }
        let last = menu(MenuId::NodeSettings).0.len() - 1;
        assert_eq!(app.layers[0].selected, last);
    }

    #[test]
    fn every_menu_shows_its_rows_and_footer() {
        for (id, text, footer) in [
            (
                MenuId::Accounts,
                "Claude    subscription",
                " gents accounts login",
            ),
            (MenuId::Agents, "+ New agent", " enter make default"),
            (MenuId::Tools, "code review pack   3 tools", " esc back"),
            (MenuId::Tasks, "nightly eval     02:00", " enter run now"),
            (MenuId::Status, "runtime    not connected", " esc back"),
        ] {
            let mut app = App::new(Vim, 60, 16);
            app.push_layer(LayerKind::Menu(id));
            let s = screen(&app);
            let above_status = &s[..s.len() - 2];
            assert!(find(&s, id.name()).is_some(), "{id:?}");
            assert!(find(&s, text).is_some(), "{id:?}");
            assert!(find(above_status, footer).is_some(), "{id:?}");
        }
    }

    #[test]
    fn footers_name_the_active_key_set() {
        let mut app = App::new(Vim, 132, 36);
        app.push_layer(ACCOUNTS);
        assert!(find(&screen(&app), "signs in · esc back").is_some());

        let mut app = App::new(Emacs, 132, 36);
        app.push_layer(ACCOUNTS);
        let s = screen(&app);
        assert!(find(&s, "signs in · ctrl-g back").is_some());
        assert_eq!(find(&s, "esc"), None);
    }

    #[test]
    fn dims_the_shell_beneath() {
        let mut app = App::new(Vim, 132, 36);
        app.push_layer(ACCOUNTS);
        let buf = buffer(&app);
        let s = screen(&app);
        let (row, column) = find(&s, "flaky recovery test").expect("sessions row");
        assert_eq!(buf[(column, row)].fg, theme::FAINT);
        assert_eq!(buf[(column, row)].bg, theme::PANEL);
        let (row, column) = find(&s, "Accounts").expect("layer title");
        assert_ne!(buf[(column, row)].fg, theme::FAINT);
        assert!(find(&s, "sample data").is_some());
        assert_eq!(find(&s, "esc back one layer"), Some((34, 28)));
        let (row, column) = find(&s, "sample data").expect("status");
        assert_eq!(buf[(column, row)].fg, theme::SUBTLE);
    }

    #[test]
    fn only_the_top_layer_is_lit_and_has_a_focus_bar() {
        let mut app = App::new(Vim, 132, 36);
        app.push_layer(ACCOUNTS);
        app.push_layer(TOOLS);
        let buf = buffer(&app);
        let s = screen(&app);
        let chevron = |row: u16, column: u16| {
            let y = (row..36).find(|&y| buf[(column - 1, y)].symbol() == "›");
            &buf[(column - 1, y.expect("the chosen row"))]
        };
        let (row, column) = find(&s, "Tools").expect("top title");
        assert_eq!(buf[(column - 2, row)].symbol(), crate::draw::FOCUS_BAR);
        assert_eq!(buf[(column - 2, row)].fg, theme::BRAND);
        assert_eq!(buf[(column, row)].fg, theme::HEADING);
        assert_eq!(chevron(row, column).fg, theme::BRAND);
        let (row, column) = find(&s, "Accounts").expect("lower title");
        assert_eq!(buf[(column - 2, row)].symbol(), " ");
        assert_eq!(buf[(column - 2, row)].bg, theme::FIELD);
        assert_eq!(buf[(column, row)].fg, theme::FAINT);
        assert_eq!(chevron(row, column).fg, theme::FAINT);
    }

    #[test]
    fn a_layer_hides_what_is_beneath_it() {
        let mut app = App::new(Vim, 132, 36);
        app.tabs[0].lines = crate::app::transcript::sample_chat();
        press(&mut app, "esc ?");
        let s = screen(&app);
        assert_eq!(find(&s, "Moving them"), None);
        assert!(find(&s, "under one parent.").is_some());
    }

    #[test]
    fn no_cursor_while_a_layer_is_open() {
        let mut app = App::new(Emacs, 132, 36);
        app.push_layer(ACCOUNTS);
        let mut terminal = Terminal::new(TestBackend::new(132, 36)).unwrap();
        terminal
            .draw(|frame| crate::draw::draw(&app, frame))
            .unwrap();
        assert!(!terminal.backend().cursor_visible());
    }

    #[test]
    fn a_filter_layer_draws_its_cursor_at_the_display_column() {
        for (depth, kind, x, y) in [
            (0, LayerKind::Jump, 34, 8),
            (1, LayerKind::Jump, 38, 10),
            (0, LayerKind::Picker, 37, 10),
        ] {
            let mut app = App::new(Emacs, 132, 36);
            if depth == 1 {
                app.push_layer(ACCOUNTS);
            }
            app.push_layer(kind);
            let mut terminal = Terminal::new(TestBackend::new(132, 36)).unwrap();
            let mut at = |app: &App, column: u16| {
                terminal
                    .draw(|frame| crate::draw::draw(app, frame))
                    .unwrap();
                assert!(terminal.backend().cursor_visible(), "{kind:?}");
                terminal
                    .backend_mut()
                    .assert_cursor_position((x + column, y));
            };
            at(&app, 0);
            type_text(&mut app, "a日本");
            at(&app, 5);
            press(&mut app, "left");
            at(&app, 3);
            press(&mut app, "home");
            at(&app, 0);
            press(&mut app, "end");
            at(&app, 5);
        }
    }

    #[test]
    fn a_long_filter_keeps_the_cursor_inside_the_prompt() {
        let mut app = App::new(Vim, 132, 36);
        app.push_layer(LayerKind::Jump);
        type_text(&mut app, &"x".repeat(200));
        let mut terminal = Terminal::new(TestBackend::new(132, 36)).unwrap();
        terminal
            .draw(|frame| crate::draw::draw(&app, frame))
            .unwrap();
        terminal.backend_mut().assert_cursor_position((100, 8));
    }

    #[test]
    fn hints_follow_the_layer_and_key_set() {
        for (set, kind, hint) in [
            (Regular, ACCOUNTS, "esc back one layer   F6 cycles layers"),
            (
                Vim,
                ACCOUNTS,
                "esc back one layer   ctrl-w h/j/k/l cycles layers",
            ),
            (
                Emacs,
                ACCOUNTS,
                "ctrl-g back one layer   ctrl-x o cycles layers",
            ),
            (
                Vim,
                LayerKind::Picker,
                "each session keeps its own agent, side by side",
            ),
            (
                Emacs,
                LayerKind::Picker,
                "each session keeps its own agent, side by side",
            ),
            (Vim, LayerKind::Keys, "j/k scroll   esc close"),
            (
                Emacs,
                LayerKind::Keys,
                "ctrl-n/ctrl-p scroll   ctrl-g close",
            ),
            (
                Vim,
                LayerKind::Sessions,
                "esc close   j/k move   enter open",
            ),
            (
                Emacs,
                LayerKind::Sidebar,
                "ctrl-g close   ctrl-n/ctrl-p move   enter open",
            ),
        ] {
            let mut app = App::new(set, 132, 36);
            app.push_layer(kind);
            assert_eq!(find(&screen(&app), hint), Some((34, 28)), "{kind:?}");
        }
    }

    #[test]
    fn picker_opens_a_tab_and_back_cancels() {
        let mut app = App::new(Emacs, 132, 36);
        press(&mut app, "ctrl-x t");
        assert!(find(&screen(&app), "New session · pick an agent").is_some());
        type_text(&mut app, "rev");
        press(&mut app, "enter");
        assert_eq!(app.tabs.len(), 2);
        assert_eq!(app.active, 1);
        assert_eq!(app.tabs[1].name, "new session");
        assert_eq!(app.tabs[1].agent, "Reviewer");
        assert!(app.layers.is_empty());

        let mut app = App::new(Emacs, 132, 36);
        press(&mut app, "ctrl-x t esc");
        assert_eq!(app.tabs.len(), 1);
        assert!(app.layers.is_empty());

        let mut app = App::new(Vim, 132, 36);
        press(&mut app, "esc");
        app.push_layer(LayerKind::Picker);
        press(&mut app, "ctrl-n enter");
        assert_eq!(app.tabs.len(), 2);
        assert_eq!(app.tabs[1].agent, "Reviewer");
        assert_eq!(app.focus, Pane::Agent);
        assert_eq!(app.mode, Mode::Input);
    }

    #[test]
    fn picker_lists_the_agents_and_filters_them() {
        let mut app = App::new(Vim, 132, 36);
        app.push_layer(LayerKind::Picker);
        let s = screen(&app);
        assert!(find(&s, "Engineer     default").is_some());
        assert!(find(&s, "Researcher   signed out").is_some());
        assert!(find(&s, "enter open · esc back").is_some());
        assert_eq!(find(&s, " > "), Some((10, 34)));

        type_text(&mut app, "rev");
        let s = screen(&app);
        assert!(find(&s, " > rev").is_some());
        assert!(find(&s, "Reviewer     ").is_some());
        assert_eq!(find(&s, "Engineer     default"), None);
    }

    #[test]
    fn picker_selection_clamps_and_a_new_filter_goes_back_to_the_first_row() {
        let mut app = App::new(Vim, 132, 36);
        app.push_layer(LayerKind::Picker);
        press(&mut app, "ctrl-n ctrl-n ctrl-n ctrl-n ctrl-n");
        assert_eq!(app.layers[0].selected, 2);
        press(&mut app, "up");
        assert_eq!(app.layers[0].selected, 1);
        type_text(&mut app, "e");
        assert_eq!(app.layers[0].selected, 0);
    }

    #[test]
    fn filter_layers_take_unicode_text() {
        let mut app = App::new(Vim, 132, 36);
        app.push_layer(LayerKind::Picker);
        type_text(&mut app, "日本");
        press(&mut app, "bs");
        assert_eq!(app.layers[0].filter.text(), "日");
        assert!(find(&screen(&app), "no matches").is_some());
        press(&mut app, "enter");
        assert_eq!(kinds(&app), [LayerKind::Picker]);
        assert_eq!(app.tabs.len(), 1);
    }

    #[test]
    fn keys_overlay_at_each_width() {
        let sets = [
            (Regular, "?", "ctrl-f, enter / shift-enter"),
            (Vim, "esc ?", "ctrl-w h/j/k/l"),
            (Emacs, "ctrl-x ?", "ctrl-x o"),
        ];
        for (set, open, moves) in sets {
            let mut app = App::new(set, 132, 36);
            press(&mut app, open);
            assert_eq!(top(&app), LayerKind::Keys);
            let s = screen(&app);
            let texts = [
                "Move between panes",
                moves,
                set.name(),
                "New line",
                "shift-enter · alt-enter · ctrl-j",
                "Text editing",
                "opt/ctrl-arrows word · cmd-arrows line",
                "ctrl-c twice",
                "Switch node",
            ];
            for text in texts {
                assert!(find(&s, text).is_some(), "{set:?} {text}");
            }
            assert!(
                find(&s, "Open or close the last run").is_some()
                    && find(&s, "ctrl-l, or click a run line").is_some(),
                "{set:?}"
            );
            for (other, _, others) in sets.iter().filter(|(other, ..)| *other != set) {
                assert_eq!(find(&s, others), None, "{set:?} shows {other:?}'s keys");
            }
            assert!(find(&s, "Sample bindings to react to. Switch sets").is_some());
            // The vim list runs past 36 rows: its last row is a scroll away.
            let down = if set == Vim { "j" } else { "down" };
            press(&mut app, &format!("{down} ").repeat(40));
            let s = screen(&app);
            assert!(
                find(&s, "stops a command, then clears, then stops the turn").is_some(),
                "{set:?}"
            );
        }

        let mut app = App::new(Vim, 60, 16);
        press(&mut app, "esc ?");
        let s = screen(&app);
        assert!(find(&s, "ctrl-w h/j/k/l").is_some());
        assert_eq!(find(&s, "ctrl-x o"), None);
        assert_eq!(find(&s, "Quit"), None);
        assert!(find(&s, "jump").is_some());
        for _ in 0..40 {
            press(&mut app, "j");
        }
        let s = screen(&app);
        assert!(find(&s, "Quit").is_some());
        assert!(shows_words(
            &s,
            "stops a command, then clears, then stops the turn"
        ));
        assert_eq!(find(&s, "ctrl-w h/j/k/l"), None);
        press(&mut app, &"k ".repeat(8));
        assert!(find(&screen(&app), "Open or close the last run").is_some());

        let mut app = App::new(Emacs, 60, 16);
        press(&mut app, "ctrl-x ?");
        let s = screen(&app);
        assert!(find(&s, "ctrl-x o").is_some());
        assert_eq!(find(&s, "ctrl-w h/j/k/l"), None);
    }

    #[test]
    fn a_question_mark_opens_the_keys_only_from_an_empty_box_in_regular() {
        let mut app = App::new(Regular, 132, 36);
        type_text(&mut app, "why?");
        assert_eq!(app.tabs[0].input.text(), "why?");
        assert!(app.layers.is_empty());
        press(&mut app, "ctrl-u ?");
        assert_eq!(kinds(&app), [LayerKind::Keys]);

        let mut app = App::new(Emacs, 132, 36);
        type_text(&mut app, "?");
        assert_eq!(app.tabs[0].input.text(), "?");
        assert!(app.layers.is_empty());
    }

    #[test]
    fn the_keys_hint_says_the_hidden_row_is_a_scroll_away() {
        let sets = [
            (Regular, "?", "down"),
            (Vim, "esc ?", "j"),
            (Emacs, "ctrl-x ?", "ctrl-n"),
        ];
        for (set, open, down) in sets {
            let height = sample::key_rows(set).len() as u16 + 9;
            let mut app = App::new(set, KEYS_FULL_W + 2 * EDGE, height);
            press(&mut app, open);
            let last = "stops a command, then clears, then stops the turn";
            assert_eq!(find(&screen(&app), last), None);
            press(&mut app, down);
            assert!(find(&screen(&app), last).is_some());
        }
    }

    #[test]
    fn the_keys_footnote_warns_about_ctrl_w_only_in_vim() {
        let warning = "ctrl-w deletes a word";
        for (width, height) in [(132, 36), (60, 16)] {
            let mut app = App::new(Vim, width, height);
            press(&mut app, "esc ?");
            assert!(find(&screen(&app), warning).is_some(), "{width}");

            let mut app = App::new(Emacs, width, height);
            press(&mut app, "ctrl-x ?");
            assert_eq!(find(&screen(&app), warning), None, "{width}");
        }
    }

    #[test]
    fn the_keys_layer_fits_its_longest_row_in_a_narrow_window() {
        let mut app = App::new(Emacs, 60, 16);
        press(&mut app, "ctrl-x ?");
        for _ in 0..40 {
            press(&mut app, "ctrl-n");
        }
        let s = screen(&app);
        assert!(shows_words(
            &s,
            "stops a command, then clears, then stops the turn"
        ));
        assert!(find(&s, "ctrl-x ctrl-c").is_some());
    }

    #[test]
    fn keys_layer_scrolls_back_at_once_after_the_window_grows() {
        let mut app = App::new(Vim, 60, 16);
        press(&mut app, "esc ?");
        for _ in 0..30 {
            press(&mut app, "j");
        }
        app.handle(Event::Resize(132, 36));
        press(&mut app, "k");
        assert_eq!(app.layers[0].selected, 0);
    }

    #[test]
    fn resize_through_too_small_keeps_state() {
        let mut app = App::new(Vim, 132, 36);
        type_text(&mut app, "hi");
        app.push_layer(ACCOUNTS);
        app.handle(Event::Resize(40, 10));
        assert!(find(&screen(&app), "Window too small").is_some());
        press(&mut app, "esc");
        assert!(app.layers.is_empty());
        app.handle(Event::Resize(132, 36));
        assert!(app.layers.is_empty());
        assert_eq!(app.tabs[0].input.text(), "hi");

        let mut app = App::new(Emacs, 132, 36);
        app.push_layer(ACCOUNTS);
        app.handle(Event::Resize(40, 10));
        press(&mut app, "ctrl-x ctrl-c");
        assert!(app.should_quit());

        let mut app = App::new(Vim, 132, 36);
        app.push_layer(ACCOUNTS);
        app.handle(Event::Resize(1, 1));
        screen(&app);
    }

    #[test]
    fn vim_quits_on_the_too_small_screen() {
        let mut app = App::new(Vim, 132, 36);
        app.handle(Event::Resize(40, 10));
        press(&mut app, "esc : q enter");
        assert!(app.should_quit());

        let mut app = App::new(Vim, 132, 36);
        press(&mut app, "esc");
        app.push_layer(ACCOUNTS);
        app.handle(Event::Resize(40, 10));
        press(&mut app, "esc : q enter");
        assert!(app.should_quit());
    }

    #[test]
    fn a_resize_that_drops_a_layer_cancels_a_held_chord() {
        let mut app = App::new(Vim, 70, 24);
        type_text(&mut app, "draft");
        press(&mut app, "esc ctrl-w [ ctrl-w");
        assert_eq!(app.keymap.pending(), Some("ctrl-w ..."));
        app.handle(Event::Resize(132, 36));
        assert!(app.layers.is_empty());
        assert_eq!(app.keymap.pending(), None);
        press(&mut app, "q");
        assert_eq!(app.tabs[0].input.text(), "draft");

        let mut app = App::new(Vim, 132, 36);
        app.push_layer(ACCOUNTS);
        press(&mut app, "ctrl-w");
        app.handle(Event::Resize(70, 24));
        assert_eq!(app.keymap.pending(), Some("ctrl-w ..."));
    }

    #[test]
    fn a_layer_survives_a_short_stop_at_too_small() {
        for through in [(40, 10), (100, 10)] {
            let mut app = App::new(Vim, 70, 24);
            press(&mut app, "esc ctrl-w [");
            app.handle(Event::Resize(through.0, through.1));
            assert_eq!(top(&app), LayerKind::Sessions);
            app.handle(Event::Resize(70, 24));
            assert_eq!(top(&app), LayerKind::Sessions);
        }
    }

    #[test]
    fn sessions_layer_opens_a_session() {
        let mut app = App::new(Vim, 70, 24);
        press(&mut app, "esc ctrl-w [");
        assert!(find(&screen(&app), "TODAY").is_some());
        let start = app.sessions_sel;
        for (index, row) in app.session_rows().into_iter().enumerate() {
            app.sessions_sel = index;
            let shown = find(&screen(&app), row.text.trim()).is_some();
            assert!(row.text.is_empty() || shown, "{}", row.text);
        }
        app.sessions_sel = start;
        press(&mut app, "j enter");
        assert!(app.layers.is_empty());
        assert_eq!(app.tabs.len(), 1);
        assert_eq!(app.tabs[0].name, "flaky");
    }

    #[test]
    fn sidebar_layer_opens_a_diff_and_back_closes_the_diff_first() {
        let mut app = with_sample_session(App::new(Vim, 104, 30));
        press(&mut app, "esc ctrl-w ]");
        assert!(find(&screen(&app), "3 files   +").is_some());
        press(&mut app, "enter");
        assert!(find(&screen(&app), "+pub fn run() {").is_some());
        press(&mut app, "esc");
        assert_eq!(app.diff, None);
        assert_eq!(kinds(&app), [LayerKind::Sidebar]);
        assert!(find(&screen(&app), "3 files   +").is_some());
        press(&mut app, "esc");
        assert!(app.layers.is_empty());
    }

    #[test]
    fn sidebar_layer_reaches_a_tall_diffs_last_row() {
        let mut app = with_sample_session(App::new(Vim, 60, 16));
        press(&mut app, "esc ctrl-w ]");
        press(&mut app, "j j enter");
        assert_eq!(find(&screen(&app), "esc back to files"), None);
        press(&mut app, "j j j j j j");
        assert!(find(&screen(&app), "esc back to files").is_some());
    }

    #[test]
    fn back_order_with_nothing_above_a_docked_diff() {
        let mut app = with_right_pane(with_sample_session(App::new(Vim, 132, 36)));
        press(&mut app, "esc ctrl-w l ctrl-w l enter");
        app.push_layer(ACCOUNTS);
        press(&mut app, "esc");
        assert!(app.layers.is_empty());
        assert_eq!(app.diff, Some(2));
        press(&mut app, "esc");
        assert_eq!(app.diff, None);
    }

    #[test]
    fn ctrl_c_in_a_filter_clears_it_then_explains() {
        let mut app = App::new(Vim, 132, 36);
        app.push_layer(LayerKind::Picker);
        type_text(&mut app, "rev");
        press(&mut app, "ctrl-n");
        press(&mut app, "ctrl-c");
        assert!(app.layers[0].filter.is_empty());
        assert_eq!(app.layers[0].selected, 0);
        assert_eq!(kinds(&app), [LayerKind::Picker]);
        assert_eq!(app.notice, None);
        press(&mut app, "ctrl-c");
        assert_eq!(app.notice.as_deref(), Some("ctrl-c again to quit"));
        assert_eq!(kinds(&app), [LayerKind::Picker]);
    }

    #[test]
    fn ctrl_c_in_a_menu_keeps_the_draft() {
        let mut app = App::new(Emacs, 132, 36);
        type_text(&mut app, "hi");
        app.push_layer(ACCOUNTS);
        press(&mut app, "ctrl-c");
        assert_eq!(app.tabs[0].input.text(), "hi");
        assert_eq!(app.notice.as_deref(), Some("ctrl-c again to quit"));
    }

    #[test]
    fn opening_a_menu_asks_the_source_for_it() {
        let (mut app, intended) = connected(Vim, 132, 36);
        app.push_layer(TASKS);
        let sent: Vec<_> = intended.try_iter().collect();
        assert_eq!(sent, [Intent::ReadMenu(MenuId::Tasks)]);

        app.push_layer(NODE);
        assert!(intended.try_recv().is_err(), "Node settings reads nothing");

        app.layers.clear();
        press(&mut app, "ctrl-p");
        assert_eq!(kinds(&app), [LayerKind::Jump]);
        let sent: Vec<_> = intended.try_iter().collect();
        assert_eq!(
            sent,
            [
                Intent::ReadMenu(MenuId::Workflows),
                Intent::ReadMenu(MenuId::Nodes)
            ]
        );
    }

    #[test]
    fn a_menu_shows_reading_then_its_rows_or_why_not() {
        let (mut app, _intended) = connected(Vim, 132, 36);
        app.push_layer(TASKS);
        assert_eq!(
            shown(&app, MenuId::Tasks),
            [(" reading…".to_string(), Tone::Label)]
        );
        let s = screen(&app);
        assert!(find(&s, " reading…").is_some());
        assert!(find(&s, " enter run now · d on/off · esc back").is_some());

        read(&mut app, MenuId::Tasks, Vec::new());
        assert_eq!(
            shown(&app, MenuId::Tasks),
            [(" none".to_string(), Tone::Label)]
        );

        let why = " could not read: jobs and the mailbox are off: x";
        app.apply(Update::Menu {
            menu: MenuId::Tasks,
            rows: Err("jobs and the mailbox are off: x".to_string()),
        });
        assert_eq!(shown(&app, MenuId::Tasks), [(why.to_string(), Tone::Warn)]);
        assert!(find(&screen(&app), why).is_some());
    }

    #[test]
    fn enter_and_d_run_the_rows_acts() {
        let (mut app, intended) = connected(Vim, 132, 36);
        app.push_layer(TASKS);
        let run = MenuAct::RunTask {
            task: "t".to_string(),
        };
        let off = MenuAct::SetEnabled {
            doc: Doc::Task,
            id: "t".to_string(),
            label: "T".to_string(),
            enabled: false,
        };
        let rows = vec![
            menu_row(" t     02:00", Some(run.clone()), Some(off.clone())),
            menu_row(" u      idle", None, None),
        ];
        read(&mut app, MenuId::Tasks, rows);
        intended.try_iter().for_each(drop);

        let act = |act| Intent::Act {
            menu: MenuId::Tasks,
            act,
        };
        press(&mut app, "enter");
        assert_eq!(intended.try_iter().collect::<Vec<_>>(), [act(run)]);
        press(&mut app, "d");
        assert_eq!(intended.try_iter().collect::<Vec<_>>(), [act(off)]);

        press(&mut app, "j");
        for key in ["enter", "d"] {
            press(&mut app, key);
            assert!(intended.try_recv().is_err(), "{key}");
            assert_eq!(app.notice, None, "{key}");
            assert_eq!(kinds(&app), [TASKS], "{key}");
        }
    }

    #[test]
    fn node_settings_workflows_opens_the_installed_list() {
        let mut app = App::new(Vim, 132, 36);
        app.push_layer(NODE);
        app.layers[0].selected = row_named(MenuId::NodeSettings, "Workflows");
        press(&mut app, "enter");
        assert_eq!(kinds(&app), [NODE, LayerKind::Menu(MenuId::Workflows)]);
    }

    #[test]
    fn a_menu_on_a_lost_shell_says_why_without_asking() {
        let (mut app, intended) = connected(Vim, 132, 36);
        app.apply(Update::Connection(Connection::Lost("gone".to_string())));
        app.push_layer(LayerKind::Menu(MenuId::Status));
        assert!(intended.try_recv().is_err());
        assert!(find(&screen(&app), " could not read: gone").is_some());
    }

    #[test]
    fn the_nodes_menu_stays_usable_while_lost() {
        let (mut app, intended) = connected(Vim, 132, 36);
        app.apply(Update::Connection(Connection::Lost("gone".to_string())));
        app.push_layer(NODES);
        assert_eq!(drain(&intended), [Intent::ReadMenu(MenuId::Nodes)]);
        assert_eq!(
            shown(&app, MenuId::Nodes),
            [(" reading…".to_string(), Tone::Label)]
        );
        let add = Some(MenuAct::Open(FormRef::AddNode));
        let rows = vec![
            menu_row(" ● studio", Some(use_node("studio", false)), None),
            menu_row("   rack-7", Some(use_node("rack-7", false)), None),
            menu_row(" + Add node", add, None),
        ];
        read(&mut app, MenuId::Nodes, rows);
        press(&mut app, "j enter");
        let switch = Intent::Act {
            menu: MenuId::Nodes,
            act: use_node("rack-7", true),
        };
        assert_eq!(drain(&intended), [switch]);

        press(&mut app, "j enter");
        let open = Intent::OpenForm {
            form: FormRef::AddNode,
            opening: 1,
        };
        assert_eq!(drain(&intended), [open]);
        app.layers.clear();
        app.push_layer(TASKS);
        assert_eq!(drain(&intended), []);
        assert!(find(&screen(&app), " could not read: gone").is_some());

        let (mut app, intended) = connected(Vim, 132, 36);
        app.open_form(FormRef::AddNode);
        let address = crate::source::FormField {
            key: "address".to_string(),
            label: "Node server address".to_string(),
            kind: crate::source::FieldKind::Text,
            value: "rack.example".to_string(),
            placeholder: String::new(),
            help: None,
            when: None,
        };
        let form = crate::source::Form {
            form: FormRef::AddNode,
            title: "Add node".to_string(),
            note: Vec::new(),
            fields: vec![address],
            actions: Vec::new(),
        };
        app.apply(Update::Form {
            form: FormRef::AddNode,
            opening: 1,
            result: Ok(form),
        });
        let status = app.form.as_ref().expect("the form").status.clone();
        app.apply(Update::Connection(Connection::Lost("gone".to_string())));
        assert_eq!(app.form.as_ref().expect("the form").status, status);
        intended.try_iter().for_each(drop);
        press(&mut app, "ctrl-s");
        assert!(
            matches!(
                drain(&intended).as_slice(),
                [Intent::SaveForm {
                    form: FormRef::AddNode,
                    ..
                }]
            ),
            "the save is sent"
        );
    }

    #[test]
    fn rows_for_another_menu_leave_the_open_one_alone() {
        let (mut app, _intended) = connected(Vim, 132, 36);
        app.push_layer(TASKS);
        read(&mut app, MenuId::Tasks, plain(&[" a", " b", " c"]));
        press(&mut app, "j");
        assert_eq!(selected_text(&app, MenuId::Tasks), " b");

        read(&mut app, MenuId::Skills, plain(&[" m"]));
        assert_eq!(kinds(&app), [TASKS]);
        assert_eq!(app.layers[0].selected, 1);
        assert_eq!(selected_text(&app, MenuId::Tasks), " b");
        assert_eq!(app.menus.get(&MenuId::Skills), Some(&Ok(plain(&[" m"]))));
    }

    #[test]
    fn a_reread_with_fewer_rows_keeps_the_selection_in_range() {
        let (mut app, _intended) = connected(Vim, 132, 36);
        app.push_layer(TASKS);
        read(&mut app, MenuId::Tasks, plain(&[" a", " b", " c"]));
        press(&mut app, "j j");
        assert_eq!(selected_text(&app, MenuId::Tasks), " c");

        read(&mut app, MenuId::Tasks, plain(&[" a"]));
        assert_eq!(app.layers[0].selected, 0);
        assert_eq!(selected_text(&app, MenuId::Tasks), " a");
    }

    #[test]
    fn a_menu_beneath_the_bar_keeps_its_selection_in_range() {
        let (mut app, intended) = connected(Vim, 132, 36);
        app.push_layer(SKILLS);
        read(&mut app, MenuId::Skills, plain(&[" a", " b", " c", " d"]));
        press(&mut app, "j j j :");
        assert_eq!(kinds(&app), [SKILLS, LayerKind::Jump]);

        let off = MenuAct::SetEnabled {
            doc: Doc::Skill,
            id: "a".into(),
            label: "a".into(),
            enabled: false,
        };
        let left = menu_row(" a", None, Some(off.clone()));
        read(&mut app, MenuId::Skills, vec![left]);
        assert_eq!(app.layers[0].selected, 0);
        screen(&app);
        press(&mut app, "esc");
        assert_eq!(kinds(&app), [SKILLS]);
        intended.try_iter().for_each(drop);

        press(&mut app, "d");
        let sent: Vec<_> = intended.try_iter().collect();
        let act = Intent::Act {
            menu: MenuId::Skills,
            act: off,
        };
        assert_eq!(sent, [act]);
        press(&mut app, "k j");
        assert_eq!(selected_text(&app, MenuId::Skills), " a");
    }

    #[test]
    fn a_read_still_out_when_the_connection_is_lost_says_why() {
        let (mut app, intended) = connected(Vim, 132, 36);
        app.push_layer(LayerKind::Menu(MenuId::Status));
        let sent: Vec<_> = intended.try_iter().collect();
        assert_eq!(sent, [Intent::ReadMenu(MenuId::Status)]);

        let lost = Connection::Lost("no runtime".to_string());
        app.apply(Update::Connection(lost));
        let why = " could not read: no runtime";
        assert_eq!(shown(&app, MenuId::Status), [(why.to_string(), Tone::Warn)]);
        assert!(find(&screen(&app), why).is_some());
    }

    #[test]
    fn sample_menus_keep_their_rows() {
        for id in MENUS {
            let mut app = App::new(Vim, 132, 36);
            app.push_layer(LayerKind::Menu(id));
            let rows = app.menu_rows(id).0;
            let first = &menu(id).0[0];
            assert_eq!(rows[0].text, first.text, "{id:?}");
            assert_eq!(rows[0].action, RowAction::MenuRow(0), "{id:?}");
            assert!(find(&screen(&app), first.text.trim()).is_some(), "{id:?}");
        }

        let mut app = App::new(Vim, 132, 36);
        press(&mut app, "ctrl-p");
        type_text(&mut app, "review_c");
        let s = screen(&app);
        let (header, _) = find(&s, " WORKFLOWS").expect("the group");
        let listed = find(&s, "review_changes").map(|(row, _)| row);
        assert_eq!(listed, Some(header + 1));

        let act = Intent::Act {
            menu: MenuId::Tasks,
            act: MenuAct::RunTask {
                task: "t".to_string(),
            },
        };
        assert_eq!(
            sample::answer(&act),
            vec![Update::Notice("not wired yet".to_string())]
        );
    }

    const PACKS: LayerKind = LayerKind::Menu(MenuId::Packs);
    const ASK: LayerKind = LayerKind::Menu(MenuId::Ask);

    fn allow(pack: &str) -> MenuAct {
        MenuAct::Pack(PackAct::Install {
            pack: pack.to_string(),
            edited: EditedChoice::Refuse,
            grant: true,
            slots: Vec::new(),
        })
    }

    /// The source's question for an install of `pack` that asks for authority.
    fn install_question(pack: &str) -> Update {
        let refusal = " plugin acme/http asks for HTTP to api.example.com; install it with --grant-authority to allow that";
        let rows = vec![
            MenuRow {
                tone: Tone::Warn,
                ..menu_row(refusal, None, None)
            },
            MenuRow {
                tone: Tone::Label,
                ..menu_row(" Allow it?", None, None)
            },
            menu_row(" Allow", Some(allow(pack)), None),
        ];
        let title = format!("Install {pack}");
        Update::Ask { title, rows }
    }

    /// Packs, and over it the question for installing acme/git.
    fn asked() -> (App, Receiver<Intent>) {
        let (mut app, intended) = connected(Vim, 132, 36);
        app.push_layer(PACKS);
        intended.try_iter().for_each(drop);
        app.apply(install_question("acme/git"));
        (app, intended)
    }

    #[test]
    fn an_ask_opens_over_the_menu_and_enter_runs_the_row() {
        let (mut app, intended) = asked();

        assert_eq!(kinds(&app), [PACKS, ASK]);
        assert_eq!(drain(&intended), [], "an Ask reads nothing");
        let rect = app.top_layer_rect().expect("the Ask");
        let s = screen(&app);
        assert!(s[usize::from(rect.y + 1)].contains(" Install acme/git "));
        assert!(find(&s, " enter choose · esc cancel").is_some());
        let rows = shown(&app, MenuId::Ask);
        let warn = |text: &str| (text.to_string(), Tone::Warn);
        assert_eq!(
            rows[..2],
            [
                warn(" plugin acme/http asks for HTTP to api.example.com; install it with"),
                warn(" --grant-authority to allow that"),
            ],
            "the refusal wraps inside the layer"
        );
        let allow_row = rows.iter().position(|(text, _)| text == " Allow");

        press(&mut app, &"j ".repeat(allow_row.expect("Allow")));
        press(&mut app, "enter");
        let act = Intent::Act {
            menu: MenuId::Ask,
            act: allow("acme/git"),
        };
        assert_eq!(drain(&intended), [act]);
        assert_eq!(kinds(&app), [PACKS]);
    }

    #[test]
    fn a_second_ask_replaces_the_first_with_its_cursor_on_top() {
        let (mut app, intended) = asked();
        press(&mut app, "j j j");
        assert_eq!(selected_text(&app, MenuId::Ask), " Allow");

        app.apply(install_question("acme/ocr"));

        assert_eq!(kinds(&app), [PACKS, ASK]);
        assert_eq!(app.layers[1].selected, 0);
        let rect = app.top_layer_rect().expect("the Ask");
        assert!(screen(&app)[usize::from(rect.y + 1)].contains(" Install acme/ocr "));
        press(&mut app, "enter");
        assert_eq!(
            drain(&intended),
            [],
            "acme/git's cursor does not allow acme/ocr"
        );
    }

    #[test]
    fn esc_leaves_an_ask_without_acting() {
        let (mut app, intended) = asked();

        press(&mut app, "enter");
        assert_eq!(kinds(&app), [PACKS, ASK], "the refusal is no choice");
        press(&mut app, "esc");

        assert_eq!(kinds(&app), [PACKS]);
        assert_eq!(drain(&intended), []);
    }

    const NODES: LayerKind = LayerKind::Menu(MenuId::Nodes);

    fn node(name: &str) -> NodeRef {
        NodeRef {
            did: format!("did:key:{name}"),
            name: name.to_string(),
            local: name == "studio",
        }
    }

    fn use_node(name: &str, confirmed: bool) -> MenuAct {
        MenuAct::Node(NodeAct::Use {
            node: node(name),
            confirmed,
        })
    }

    /// On studio with `draft` in the first tab, and the Nodes menu open on studio then rack-7.
    fn on_nodes(draft: &str) -> (App, Receiver<Intent>) {
        let (mut app, intended) = connected(Vim, 132, 36);
        app.apply(Update::Node(node("studio")));
        type_text(&mut app, draft);
        app.push_layer(NODES);
        let rows = vec![
            menu_row(" ● studio", Some(use_node("studio", false)), None),
            menu_row("   rack-7", Some(use_node("rack-7", false)), None),
        ];
        read(&mut app, MenuId::Nodes, rows);
        intended.try_iter().for_each(drop);
        (app, intended)
    }

    #[test]
    fn a_draft_asks_before_switching_nodes() {
        let (mut app, intended) = on_nodes("hello");
        press(&mut app, "j enter");

        assert_eq!(top(&app), ASK);
        assert_eq!(app.menu_title(MenuId::Ask), "Switch active node?");
        let texts: Vec<_> = shown(&app, MenuId::Ask)
            .into_iter()
            .map(|(text, _)| text)
            .collect();
        let said = texts[..texts.len() - 2].join("");
        assert_eq!(
            said,
            " Your draft stays with studio. New messages and configuration will use rack-7."
        );
        assert_eq!(
            texts[texts.len() - 2..],
            [" Switch node", " Keep current node"]
        );
        assert_eq!(drain(&intended), []);

        press(&mut app, &"j ".repeat(texts.len() - 2));
        assert_eq!(selected_text(&app, MenuId::Ask), " Switch node");
        press(&mut app, "enter");
        let switch = Intent::Act {
            menu: MenuId::Nodes,
            act: use_node("rack-7", true),
        };
        assert_eq!(drain(&intended), [switch]);
    }

    #[test]
    fn keep_current_node_switches_nothing() {
        let (mut app, intended) = on_nodes("hello");
        press(&mut app, "j enter");
        let rows = shown(&app, MenuId::Ask).len();
        press(&mut app, &"j ".repeat(rows - 1));
        assert_eq!(selected_text(&app, MenuId::Ask), " Keep current node");
        press(&mut app, "enter");
        assert_eq!(kinds(&app), [NODES]);
        assert_eq!(drain(&intended), []);
        assert_eq!(app.tabs[0].input.text(), "hello");
    }

    #[test]
    fn choosing_the_current_node_only_closes_the_menu() {
        let (mut app, intended) = on_nodes("");
        press(&mut app, "enter");
        assert!(app.layers.is_empty());
        assert_eq!(drain(&intended), []);
        assert_eq!(app.notice, None);
    }

    #[test]
    fn a_node_switch_ask_opens_with_no_answer_selected() {
        let (mut app, intended) = on_nodes("hello");
        press(&mut app, "j enter");
        assert_eq!(app.menu_title(MenuId::Ask), "Switch active node?");

        press(&mut app, "enter");
        assert_eq!(top(&app), ASK);
        assert_eq!(drain(&intended), []);
    }
}
