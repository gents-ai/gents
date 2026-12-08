use crate::app::App;
use crate::commands::COMMANDS;
use crate::filter::{rank, Rank};
use crate::sample::{MenuId, MENUS, TOOLS_PACK};
use crate::source::{MenuAct, NodeAct, NodeRef};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    Settings,
    Nodes,
    Tabs,
    Sessions,
    Agents,
    Workflows,
    Menus,
    Commands,
}

impl Group {
    pub fn header(self) -> &'static str {
        match self {
            Group::Settings => "SETTINGS",
            Group::Nodes => "NODES",
            Group::Tabs => "TABS",
            Group::Sessions => "SESSIONS",
            Group::Agents => "AGENTS",
            Group::Workflows => "WORKFLOWS",
            Group::Menus => "MENUS",
            Group::Commands => "COMMANDS",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Tab(usize),
    Session(usize),
    /// A position in `App.agents`.
    Agent(usize),
    /// A position in the Workflows menu's rows.
    Workflow(usize),
    Menu(MenuId),
    /// A position in the Nodes menu's rows.
    NodeRow(usize),
    /// The node before the last switch.
    LastNode,
    /// The left pane's Mailbox list.
    Mailbox,
    Command(usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JumpItem {
    pub group: Group,
    pub label: String,
    pub meta: String,
    pub target: Target,
    pub rank: Rank,
}

/// The items matching `query`, of `only` that group when one is given.
pub fn items(app: &App, only: Option<Group>, query: &str) -> Vec<JumpItem> {
    let mut found = Vec::new();
    let mut add = |group, label: String, meta: &str, target, rank: Option<Rank>| {
        let rank = rank.filter(|_| only.is_none_or(|only| only == group));
        if let Some(rank) = rank {
            let meta = meta.to_string();
            found.push(JumpItem {
                group,
                label,
                meta,
                target,
                rank,
            });
        }
    };
    let settings: [(MenuId, &str, &[&str]); 3] = [
        (MenuId::NodeSettings, "this node's configuration", &[]),
        (MenuId::AppSettings, "this computer", &[]),
        (
            MenuId::Nodes,
            "switch or add a node",
            &["local", "switch node", "remote"],
        ),
    ];
    for (id, meta, aliases) in settings {
        let name = id.name();
        let matched = rank(query, name, aliases);
        add(
            Group::Settings,
            name.to_string(),
            meta,
            Target::Menu(id),
            matched,
        );
    }
    let same = |node: &NodeRef, other: &Option<NodeRef>| {
        other.as_ref().is_some_and(|other| other.did == node.did)
    };
    let mut nodes: Vec<(usize, &NodeRef)> = match app.menus.get(&MenuId::Nodes) {
        Some(Ok(rows)) => rows
            .iter()
            .enumerate()
            .filter_map(|(index, row)| match &row.enter {
                Some(MenuAct::Node(NodeAct::Use { node, .. })) => Some((index, node)),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    let last = app
        .last_node
        .as_ref()
        .filter(|last| nodes.iter().any(|(_, node)| node.did == last.did));
    if let Some(last) = last {
        let label = "Switch to last node";
        let matched = rank(query, label, &[]);
        add(
            Group::Nodes,
            label.to_string(),
            &last.name,
            Target::LastNode,
            matched,
        );
    }
    nodes.sort_by_key(|(_, node)| {
        let current = same(node, &app.node);
        (!current, !same(node, &app.last_node), !node.local)
    });
    for (index, node) in nodes {
        let meta = match (same(node, &app.node), node.local) {
            (true, _) => "Current",
            (false, true) => "Local",
            (false, false) => "Remote",
        };
        let matched = rank(query, &node.name, &[]);
        add(
            Group::Nodes,
            node.name.clone(),
            meta,
            Target::NodeRow(index),
            matched,
        );
    }
    for (index, tab) in app.tabs.iter().enumerate() {
        let name = format!("{} · {}", tab.name, tab.agent);
        let matched = rank(query, &name, &[]);
        let label = format!("{} {name}", index + 1);
        add(Group::Tabs, label, "", Target::Tab(index), matched);
    }
    for (index, row) in app.session_rows().iter().enumerate() {
        if !row.name.is_empty() {
            let label = format!("○ {}", row.name);
            let matched = rank(query, &row.name, &[]);
            add(
                Group::Sessions,
                label,
                row.date,
                Target::Session(index),
                matched,
            );
        }
    }
    for (index, agent) in app.agents.iter().enumerate() {
        add(
            Group::Agents,
            agent.name.clone(),
            "open in a new tab",
            Target::Agent(index),
            rank(query, &agent.name, &[]),
        );
    }
    if let Some(Ok(rows)) = app.menus.get(&MenuId::Workflows) {
        let installed = rows
            .iter()
            .enumerate()
            .filter(|(_, row)| row.enter.is_some());
        for (index, row) in installed {
            let label = row.text.trim();
            let matched = rank(query, label, &[]);
            add(
                Group::Workflows,
                label.to_string(),
                "",
                Target::Workflow(index),
                matched,
            );
        }
    }
    for id in MENUS {
        let name = id.name();
        let matched = rank(query, name, &[]);
        add(
            Group::Menus,
            name.to_string(),
            "",
            Target::Menu(id),
            matched,
        );
    }
    add(
        Group::Menus,
        "Mailbox".to_string(),
        "",
        Target::Mailbox,
        rank(query, "Mailbox", &[]),
    );
    let (pack, tools) = TOOLS_PACK;
    add(
        Group::Menus,
        pack.to_string(),
        tools,
        Target::Menu(MenuId::Tools),
        rank(query, pack, &[]),
    );
    for (index, command) in COMMANDS.iter().enumerate().filter(|(_, c)| c.jump) {
        add(
            Group::Commands,
            command.label.to_string(),
            command.about,
            Target::Command(index),
            rank(query, command.label, command.aliases),
        );
    }
    let exact: Vec<Group> = found
        .iter()
        .filter(|item| item.rank == Rank::Exact)
        .map(|item| item.group)
        .collect();
    found.sort_by_key(|item| (!exact.contains(&item.group), item.group, item.rank));
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::layers::LayerKind;
    use crate::app::Mode;
    use crate::commands::Effect;
    use crate::draw::theme;
    use crate::keys::KeySet::{self, Emacs, Regular, Vim};
    use crate::sample::{Tone, View};
    use crate::source::{Intent, MenuAct, MenuRow, NodeAct, NodeRef, Update};
    use crate::testing::{
        buffer, connected, drain, find, kinds, press, screen, session_row, type_text,
        with_right_pane, with_sample_session,
    };

    const ACCOUNTS: LayerKind = LayerKind::Menu(MenuId::Accounts);

    /// The tabs of the pictures: cli ux, flaky and packs.
    fn with_tabs(set: KeySet, width: u16, height: u16) -> App {
        let mut app = App::new(set, width, height);
        for text in ["cli ux", "flaky", "pack registry"] {
            app.open_session(session_row(text));
        }
        app
    }

    #[test]
    fn new_opens_the_picker_and_agent_the_agents_menu() {
        let mut app = App::new(Vim, 132, 36);
        press(&mut app, "esc :");
        type_text(&mut app, "tabnew");
        press(&mut app, "enter");
        assert_eq!(kinds(&app), [LayerKind::Jump, LayerKind::Picker]);
        assert_eq!(app.tabs.len(), 1);

        let mut app = App::new(Vim, 132, 36);
        press(&mut app, "esc :");
        type_text(&mut app, "agent");
        press(&mut app, "enter");
        assert_eq!(
            kinds(&app),
            [LayerKind::Jump, LayerKind::Menu(MenuId::Agents)]
        );
    }

    #[test]
    fn rev_groups_like_the_picture() {
        let app = with_tabs(Vim, 132, 36);
        let found = items(&app, None, "rev");
        let rows: Vec<(Group, &str, &str)> = found
            .iter()
            .map(|item| (item.group, item.label.as_str(), item.meta.as_str()))
            .collect();
        assert_eq!(
            rows,
            [
                (Group::Tabs, "2 flaky · Reviewer", ""),
                (Group::Sessions, "○ flaky recovery test", "today"),
                (Group::Sessions, "○ pack review notes", "yesterday"),
                (Group::Agents, "Reviewer", "open in a new tab"),
                (Group::Menus, "Tools > code review pack", "3 tools"),
            ]
        );
        assert_eq!(found[0].target, Target::Tab(1));
        assert_eq!(found[4].target, Target::Menu(MenuId::Tools));
    }

    #[test]
    fn the_bar_lists_settings_first() {
        let app = App::new(Vim, 132, 36);
        let found = items(&app, None, "");
        assert_eq!(found[0].label, "Node settings");
        assert_eq!(found[0].meta, "this node's configuration");
        assert_eq!(found[0].target, Target::Menu(MenuId::NodeSettings));
        assert_eq!(found[1].label, "App settings");
        assert_eq!(found[1].meta, "this computer");
        assert_eq!(found[1].target, Target::Menu(MenuId::AppSettings));
        assert_eq!(found[0].group, Group::Settings);
        assert_eq!(items(&app, None, "node set")[0].label, "Node settings");
    }

    #[test]
    fn an_empty_query_lists_every_group_in_order() {
        let found = items(&with_tabs(Vim, 132, 36), None, "");
        let mut groups: Vec<Group> = found.iter().map(|item| item.group).collect();
        groups.dedup();
        assert_eq!(
            groups,
            [
                Group::Settings,
                Group::Tabs,
                Group::Sessions,
                Group::Agents,
                Group::Menus,
                Group::Commands
            ]
        );
        assert!(found.iter().all(|item| item.rank == Rank::Match));
        let count = |group| found.iter().filter(|item| item.group == group).count();
        assert_eq!(count(Group::Tabs), 3);
        assert_eq!(count(Group::Sessions), 7);
        assert_eq!(count(Group::Agents), 4);
        assert_eq!(count(Group::Menus), 7);
        assert_eq!(
            count(Group::Commands),
            COMMANDS.iter().filter(|c| c.jump).count()
        );
    }

    #[test]
    fn the_bar_leaves_conversation_commands_to_slash() {
        let app = with_tabs(Vim, 132, 36);
        for query in ["/goal", "/clear", "/jobs", "/dismiss"] {
            assert!(
                items(&app, None, query)
                    .iter()
                    .all(|item| item.label != query),
                "{query}"
            );
        }
        assert_eq!(items(&app, None, "new session")[0].label, "New session");
        assert_eq!(items(&app, None, "/help")[0].label, "/help");
    }

    #[test]
    fn an_exact_match_moves_its_group_first_and_leads_it() {
        let found = items(&with_tabs(Vim, 132, 36), None, "q");
        assert_eq!(found[0].label, "Quit");
        assert_eq!(found[0].group, Group::Commands);

        let found = items(&with_tabs(Vim, 132, 36), None, "reviewer");
        assert_eq!(found[0].label, "Reviewer");
        assert_eq!(found[0].group, Group::Agents);
        assert_eq!(found[1].group, Group::Tabs);

        let found = items(&with_tabs(Vim, 132, 36), None, "tools");
        assert_eq!(found[0].label, "Tools");
        assert_eq!(found[1].label, "Tools > code review pack");
    }

    #[test]
    fn vim_habits_find_quit_through_hidden_aliases() {
        for query in ["q!", "qa", "wq"] {
            let found = items(&with_tabs(Vim, 132, 36), None, query);
            assert_eq!(found[0].label, "Quit", "{query}");
            assert_eq!(found[0].meta, "quit", "{query}");

            let mut app = App::new(Vim, 132, 36);
            press(&mut app, "esc :");
            type_text(&mut app, query);
            press(&mut app, "enter");
            assert!(app.should_quit(), "{query}");
        }
    }

    #[test]
    fn a_stray_character_does_not_reach_quit() {
        let mut app = App::new(Vim, 132, 36);
        press(&mut app, "esc :");
        type_text(&mut app, "!");
        press(&mut app, "enter");
        assert!(!app.should_quit());

        for query in ["!", "a"] {
            let found = items(&with_tabs(Vim, 132, 36), None, query);
            assert!(found.iter().all(|item| item.label != "Quit"), "{query}");
        }
    }

    #[test]
    fn the_bar_draws_its_groups_and_selection() {
        let mut app = with_tabs(Vim, 132, 36);
        press(&mut app, ":");
        type_text(&mut app, "rev");
        let s = screen(&app);
        for shown in [
            " Jump to ",
            " : rev",
            " TABS",
            " SESSIONS",
            " ○ pack review notes",
            "yesterday",
            " AGENTS",
            "open in a new tab",
            " WORKFLOWS",
            " review_changes   Review",
            " MENUS",
            "3 tools",
            " enter jump · ctrl-n/ctrl-p move · esc back",
            "JUMP",
            "type to filter tabs, sessions, agents, menus and commands",
        ] {
            assert!(find(&s, shown).is_some(), "{shown}");
        }
        assert_eq!(find(&s, "COMMANDS"), None);
        let buf = &buffer(&app);
        let lit = |row: u16| (0..132).filter(move |&x| buf[(x, row)].bg == theme::FIELD);
        let (tabs, _) = find(&s, " TABS").expect("the tabs group");
        let selected = "2 flaky · Reviewer";
        assert!(s[usize::from(tabs + 1)].contains(selected));
        assert!(lit(tabs + 1).count() > selected.len(), "the whole row");
        let (sessions, _) = find(&s, " SESSIONS").expect("the sessions group");
        assert_eq!(lit(sessions + 1).count(), 0);

        let mut app = App::new(Emacs, 132, 36);
        press(&mut app, "alt-x");
        let s = screen(&app);
        assert!(find(&s, "move · ctrl-g back").is_some());
        assert_eq!(find(&s, "esc"), None);
    }

    #[test]
    fn the_bar_stays_drawn_under_a_menu() {
        let mut app = App::new(Vim, 132, 36);
        press(&mut app, "esc :");
        type_text(&mut app, "acc");
        press(&mut app, "enter");
        let s = screen(&app);
        for shown in [" Jump to ", " : acc", " Accounts", "gents accounts login"] {
            assert!(find(&s, shown).is_some(), "{shown}");
        }
        assert_eq!(find(&s, "enter jump"), None);
        assert!(s[35].contains("MENU"));
    }

    #[test]
    fn q_quits_in_both_sets() {
        for (set, keys) in [(Vim, "esc : q"), (Emacs, "alt-x q"), (Emacs, "ctrl-x x q")] {
            let mut app = App::new(set, 132, 36);
            press(&mut app, keys);
            assert!(!app.should_quit(), "{keys}");
            press(&mut app, "enter");
            assert!(app.should_quit(), "{keys}");
        }
    }

    #[test]
    fn tabnew_finds_new_tab_with_no_slash_command() {
        let mut app = App::new(Vim, 132, 36);
        press(&mut app, "esc :");
        type_text(&mut app, "tabnew");
        assert_eq!(items(&app, None, "tabnew")[0].label, "New session");
        press(&mut app, "enter");
        assert_eq!(kinds(&app), [LayerKind::Jump, LayerKind::Picker]);
        press(&mut app, "esc");
        assert_eq!(kinds(&app), [LayerKind::Jump]);
        assert!(COMMANDS.iter().all(|c| c.slash != Some("tabnew")));
    }

    #[test]
    fn jumps_close_every_layer() {
        let mut app = with_tabs(Vim, 132, 36);
        app.push_layer(ACCOUNTS);
        press(&mut app, ":");
        type_text(&mut app, "flaky");
        press(&mut app, "enter");
        assert!(app.layers.is_empty());
        assert_eq!(app.active, 1);
        assert_eq!(app.tabs.len(), 3);

        let mut app = with_tabs(Vim, 132, 36);
        app.push_layer(ACCOUNTS);
        press(&mut app, ":");
        type_text(&mut app, "eval");
        press(&mut app, "enter");
        assert!(app.layers.is_empty());
        assert_eq!(app.active, 3);
        assert_eq!(app.tabs[3].name, "eval");
        assert_eq!(app.tabs[3].agent, "Researcher");

        let mut app = with_tabs(Vim, 132, 36);
        app.push_layer(ACCOUNTS);
        press(&mut app, ":");
        type_text(&mut app, "researcher");
        press(&mut app, "enter");
        assert!(app.layers.is_empty());
        assert_eq!(app.active, 3);
        assert_eq!(app.tabs[3].name, "new session");
        assert_eq!(app.tabs[3].agent, "Researcher");
        assert_eq!(app.mode, Mode::Input);
    }

    #[test]
    fn bar_stays_beneath_a_menu_it_opened() {
        let mut app = App::new(Vim, 132, 36);
        press(&mut app, "esc : a c c enter");
        assert_eq!(kinds(&app), [LayerKind::Jump, ACCOUNTS]);
        press(&mut app, "esc");
        assert_eq!(kinds(&app), [LayerKind::Jump]);
        assert_eq!(app.layers[0].filter.text(), "acc");
        press(&mut app, "esc");
        assert!(app.layers.is_empty());

        let mut app = with_tabs(Vim, 132, 36);
        press(&mut app, ":");
        type_text(&mut app, "tools > code");
        press(&mut app, "enter");
        assert_eq!(
            kinds(&app),
            [LayerKind::Jump, LayerKind::Menu(MenuId::Tools)]
        );
    }

    #[test]
    fn bar_opens_again_from_a_menu() {
        let stack = [LayerKind::Jump, ACCOUNTS, LayerKind::Jump];
        let mut app = App::new(Vim, 132, 36);
        press(&mut app, "esc : a c c enter :");
        assert_eq!(kinds(&app), stack);
        assert_eq!(app.chip(), "JUMP");
        assert!(app.layers[2].filter.is_empty());

        let mut app = App::new(Emacs, 132, 36);
        press(&mut app, "alt-x a c c enter alt-x");
        assert_eq!(kinds(&app), stack);

        let mut app = App::new(Emacs, 132, 36);
        press(&mut app, "ctrl-x x a c c enter ctrl-x x");
        assert_eq!(kinds(&app), stack);

        let mut app = App::new(Vim, 60, 16);
        press(&mut app, "esc");
        for _ in 0..19 {
            press(&mut app, ": a c c enter");
            assert!(find(&screen(&app), "sample data").is_some());
        }
        assert_eq!(app.layers.len(), 20);
    }

    #[test]
    fn both_bar_keys_do_nothing_where_text_is_being_typed() {
        for key in ["alt-x", "ctrl-x x"] {
            let mut app = App::new(Emacs, 132, 36);
            press(&mut app, "alt-x");
            press(&mut app, key);
            assert_eq!(kinds(&app), [LayerKind::Jump], "{key}");

            let mut app = App::new(Emacs, 132, 36);
            press(&mut app, "ctrl-x t");
            press(&mut app, key);
            assert_eq!(kinds(&app), [LayerKind::Picker], "{key}");

            let mut app = App::new(Emacs, 132, 36);
            press(&mut app, "ctrl-s");
            press(&mut app, key);
            assert!(app.layers.is_empty(), "{key}");
            assert!(app.search.is_some(), "{key}");
        }
    }

    #[test]
    fn printable_keys_are_filter_text_in_both_sets() {
        for (set, open) in [(Vim, "esc :"), (Emacs, "alt-x")] {
            let mut app = App::new(set, 132, 36);
            press(&mut app, open);
            press(&mut app, "j k");
            assert_eq!(app.layers[0].filter.text(), "jk");
            press(&mut app, "ctrl-c");
            assert!(app.layers[0].filter.is_empty());
            press(&mut app, "ctrl-n down");
            assert_eq!(app.layers[0].selected, 2);
            press(&mut app, "ctrl-p up");
            assert_eq!(app.layers[0].selected, 0);
        }
    }

    #[test]
    fn no_match_enter_is_a_no_op() {
        let mut app = App::new(Vim, 132, 36);
        press(&mut app, "esc :");
        type_text(&mut app, "zzzz");
        press(&mut app, "ctrl-n enter");
        assert_eq!(kinds(&app), [LayerKind::Jump]);
        assert!(find(&screen(&app), "no matches").is_some());
    }

    #[test]
    fn the_session_switcher_lists_only_sessions() {
        let others = [
            Group::Settings,
            Group::Nodes,
            Group::Tabs,
            Group::Agents,
            Group::Workflows,
            Group::Menus,
            Group::Commands,
        ];
        for (set, open) in [(Regular, "ctrl-o"), (Vim, "esc g s"), (Emacs, "ctrl-x b")] {
            for (width, height) in [(45, 21), (132, 36)] {
                let mut app = App::new(set, width, height);
                press(&mut app, open);
                assert_eq!(kinds(&app), [LayerKind::Jump], "{set:?} {width}");
                let s = screen(&app);
                assert!(find(&s, " SESSIONS").is_some(), "{set:?} {width}");
                assert!(find(&s, "○ cli ux redesign").is_some(), "{set:?} {width}");
                assert!(find(&s, " Switch session ").is_some(), "{set:?} {width}");
                assert_eq!(find(&s, "Jump to"), None, "{set:?} {width}");
                let status = &s[usize::from(height - 1)];
                assert!(status.starts_with(" SESSIONS "), "{set:?} {width}");
                if width == 132 {
                    assert!(status.contains("type to filter sessions"), "{set:?}");
                }
                for other in others {
                    let header = format!(" {}", other.header());
                    assert_eq!(find(&s, &header), None, "{set:?} {width} {header}");
                }
                type_text(&mut app, "pack review");
                press(&mut app, "enter");
                let shown = app.tabs[app.active].session.as_deref();
                assert_eq!(shown, Some("pack review notes"), "{set:?} {width}");
                assert!(app.layers.is_empty(), "{set:?} {width}");

                press(&mut app, open);
                press(&mut app, "enter");
                let shown = app.tabs[app.active].session.as_deref();
                assert_eq!(shown, Some("cli ux redesign"), "{set:?} {width}");

                press(&mut app, open);
                type_text(&mut app, "settings");
                let s = screen(&app);
                assert!(find(&s, "no matches").is_some(), "{set:?} {width}");
            }
        }
    }

    #[test]
    fn long_lists_keep_the_selection_visible() {
        let mut app = App::new(Vim, 60, 16);
        press(&mut app, "esc :");
        assert!(find(&screen(&app), " SETTINGS").is_some());
        for _ in 0..50 {
            press(&mut app, "ctrl-n");
        }
        let last = items(&app, None, "").len() - 1;
        assert_eq!(app.layers[0].selected, last);
        let s = screen(&app);
        let (row, column) = find(&s, "Sidebar: Background agents").expect("the last item");
        assert!(row < 13, "above the footer");
        assert_eq!(buffer(&app)[(column, row)].bg, theme::FIELD);
        assert!(find(&s, "enter jump").is_some());

        press(&mut app, "ctrl-n enter");
        assert_eq!(app.view, View::Agents);
    }

    #[test]
    fn unicode_filter_does_not_panic() {
        let mut app = App::new(Vim, 60, 16);
        press(&mut app, "esc :");
        type_text(&mut app, "日本語");
        assert!(find(&screen(&app), "no matches").is_some());
        press(&mut app, "bs bs");
        assert_eq!(app.layers[0].filter.text(), "日");
        screen(&app);
        type_text(&mut app, &"日".repeat(100));
        screen(&app);
    }

    #[test]
    fn switch_key_set_while_running() {
        let mut app = App::new(Vim, 132, 36);
        press(&mut app, "esc :");
        type_text(&mut app, "switch key");
        press(&mut app, "enter down down enter");
        assert_eq!(app.keymap.set(), Emacs);
        assert_eq!(app.chip(), "EMACS");
        assert!(app.layers.is_empty());
        press(&mut app, "alt-x");
        assert_eq!(kinds(&app), [LayerKind::Jump]);
        press(&mut app, "esc");

        app.open_session(session_row("flaky"));
        press(&mut app, "alt-x");
        type_text(&mut app, "vim");
        press(&mut app, "enter down enter");
        assert_eq!(app.keymap.set(), Vim);
        assert_eq!(app.mode, Mode::Normal);
        assert_eq!(app.chip(), "NORMAL");

        let mut app = App::new(Regular, 132, 36);
        press(&mut app, "esc");
        assert_eq!(app.mode, Mode::Normal);
        press(&mut app, "ctrl-p");
        type_text(&mut app, "switch key");
        press(&mut app, "enter down enter");
        assert_eq!(app.keymap.set(), Vim);
        assert_eq!(app.mode, Mode::Input);
        assert_eq!(app.chip(), "INPUT");
    }

    #[test]
    fn sidebar_views_from_the_bar() {
        let mut app = with_right_pane(with_sample_session(App::new(Vim, 132, 36)));
        press(&mut app, "esc ctrl-w l ctrl-w l enter :");
        assert_eq!(app.diff, Some(2));
        type_text(&mut app, "work");
        press(&mut app, "enter");
        assert_eq!(app.view, View::Workflows);
        assert_eq!(app.diff, None);
        assert!(app.layers.is_empty());

        let mut app = with_right_pane(App::new(Vim, 132, 36));
        press(&mut app, "esc ctrl-w ] esc :");
        assert!(!app.wanted().sidebar);
        type_text(&mut app, "background");
        press(&mut app, "enter");
        assert_eq!(app.view, View::Agents);
        assert!(app.wanted().sidebar);

        let mut app = with_right_pane(with_sample_session(App::new(Vim, 70, 24)));
        press(&mut app, "esc :");
        type_text(&mut app, "work");
        press(&mut app, "enter");
        assert_eq!(app.view, View::Workflows);
        assert_eq!(kinds(&app), [LayerKind::Sidebar]);
        assert!(find(&screen(&app), "2 running").is_some());
    }

    #[test]
    fn the_jump_bar_lists_installed_workflows_and_enter_inserts_the_prompt() {
        let (mut app, _intended) = crate::testing::connected(Vim, 132, 36);
        press(&mut app, "esc :");
        let prompt = "use the review_changes workflow: ";
        let row = MenuRow {
            text: " review_changes   Review a diff".to_string(),
            tone: Tone::Plain,
            enter: Some(MenuAct::Insert {
                text: prompt.to_string(),
            }),
            d: None,
            more: Vec::new(),
        };
        app.apply(Update::Menu {
            menu: MenuId::Workflows,
            rows: Ok(vec![row]),
        });
        let s = screen(&app);
        assert!(find(&s, " WORKFLOWS").is_some());
        assert!(find(&s, "review_changes").is_some());

        type_text(&mut app, "review");
        press(&mut app, "enter");
        assert_eq!(app.tabs[0].input.text(), prompt);
        assert_eq!(app.mode, Mode::Input);
        assert!(app.layers.is_empty());
        type_text(&mut app, "x");
        assert_eq!(
            app.tabs[0].input.text(),
            format!("{prompt}x"),
            "the cursor is at the end"
        );
    }

    #[test]
    fn a_workflow_is_put_in_front_of_the_draft() {
        let mut app = App::new(Vim, 132, 36);
        type_text(&mut app, "the flaky test in ci");
        press(&mut app, "esc :");
        type_text(&mut app, "review_c");
        press(&mut app, "enter");
        let typed = "use the review_changes workflow: the flaky test in ci";
        assert_eq!(app.tabs[0].input.text(), typed);
        assert_eq!(app.mode, Mode::Input);
        assert!(app.layers.is_empty());
        type_text(&mut app, "!");
        assert_eq!(
            app.tabs[0].input.text(),
            format!("{typed}!"),
            "the cursor is at the end"
        );
    }

    #[test]
    fn effects_clear_the_layers_except_those_that_stack() {
        let mut app = App::new(Vim, 132, 36);
        app.push_layer(ACCOUNTS);
        app.run_effect(Effect::OpenKeys);
        assert_eq!(kinds(&app), [ACCOUNTS, LayerKind::Keys]);
        app.run_effect(Effect::OpenPicker);
        assert_eq!(kinds(&app), [ACCOUNTS, LayerKind::Keys, LayerKind::Picker]);

        let mut app = with_tabs(Vim, 132, 36);
        app.tabs[app.active].scroll = 3;
        app.push_layer(ACCOUNTS);
        app.run_effect(Effect::ClearTab);
        assert!(app.layers.is_empty());
        assert!(app.tabs[app.active].lines.is_empty());
        assert_eq!(app.tabs[app.active].scroll, 0);
        assert_eq!(app.mode, Mode::Input);

        let mut app = App::new(Vim, 132, 36);
        app.push_layer(ACCOUNTS);
        app.run_effect(Effect::Quit);
        assert!(app.layers.is_empty());
        assert!(app.should_quit());
    }

    #[test]
    fn local_finds_the_nodes_menu() {
        let app = App::new(Vim, 132, 36);
        for query in ["local", "switch node", "remote", "nodes"] {
            let first = &items(&app, None, query)[0];
            assert_eq!(
                (
                    first.group,
                    first.label.as_str(),
                    first.meta.as_str(),
                    first.target
                ),
                (
                    Group::Settings,
                    "Nodes",
                    "switch or add a node",
                    Target::Menu(MenuId::Nodes)
                ),
                "{query}"
            );
        }
    }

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

    /// The Nodes menu read as one `Use` row per name.
    fn nodes_read(app: &mut App, names: &[&str]) {
        let rows = names
            .iter()
            .map(|name| MenuRow {
                text: format!(" {name}"),
                tone: Tone::Plain,
                enter: Some(use_node(name, false)),
                d: None,
                more: Vec::new(),
            })
            .collect();
        app.apply(Update::Menu {
            menu: MenuId::Nodes,
            rows: Ok(rows),
        });
    }

    fn node_rows(app: &App) -> Vec<(String, String)> {
        items(app, None, "")
            .into_iter()
            .filter(|item| item.group == Group::Nodes)
            .map(|item| (item.label, item.meta))
            .collect()
    }

    #[test]
    fn each_node_is_a_jump_row_current_then_last_used() {
        let (mut app, intended) = connected(Vim, 132, 36);
        app.apply(Update::Node(node("studio")));
        app.apply(Update::Node(node("rack-7")));
        nodes_read(&mut app, &["studio", "rack-7", "lab"]);
        let pair = |label: &str, meta: &str| (label.to_string(), meta.to_string());
        assert_eq!(
            node_rows(&app),
            [
                pair("Switch to last node", "studio"),
                pair("rack-7", "Current"),
                pair("studio", "Local"),
                pair("lab", "Remote"),
            ]
        );

        press(&mut app, "esc :");
        type_text(&mut app, "studio");
        drain(&intended);
        press(&mut app, "enter");
        let switch = Intent::Act {
            menu: MenuId::Nodes,
            act: use_node("studio", true),
        };
        assert_eq!(drain(&intended), [switch]);
    }

    #[test]
    fn switch_to_last_node_needs_a_previous_node() {
        let (mut app, intended) = connected(Vim, 132, 36);
        let last = |app: &App| {
            node_rows(app)
                .iter()
                .any(|(label, _)| label == "Switch to last node")
        };
        app.apply(Update::Node(node("studio")));
        nodes_read(&mut app, &["studio", "rack-7"]);
        assert!(!last(&app), "no previous node");

        app.apply(Update::Node(node("rack-7")));
        nodes_read(&mut app, &["rack-7", "lab"]);
        assert!(!last(&app), "studio is no longer listed");

        nodes_read(&mut app, &["studio", "rack-7"]);
        assert!(last(&app));
        type_text(&mut app, "draft");
        press(&mut app, "esc :");
        type_text(&mut app, "switch to last node");
        drain(&intended);
        press(&mut app, "enter");
        assert_eq!(app.menu_title(MenuId::Ask), "Switch active node?");
        let rows = app.menu_rows(MenuId::Ask).0;
        let switch_row = rows.iter().position(|row| row.text == " Switch node");
        press(&mut app, &"j ".repeat(switch_row.expect("Switch node")));
        press(&mut app, "enter");
        let switch = Intent::Act {
            menu: MenuId::Nodes,
            act: use_node("studio", true),
        };
        assert_eq!(drain(&intended), [switch]);
    }
}
