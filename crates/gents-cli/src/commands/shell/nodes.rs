use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;

use edge::Edge as Handle;
use gents_observe::client_projection::query::{load_active_node_snapshot_on, SnapshotReadError};
use gents_protocol::client_access::{ClientAccessReceipt, ClientAccessState};
use gents_protocol::runtime_connection::RuntimeConnection;
use gents_shell::sample::{MenuId, Tone};
use gents_shell::source::{
    FieldKind, Form, FormError, FormRef, FormValues, Input, Intent, MenuAct, MenuRow, NodeAct,
    NodeRef, Update,
};
use gents_store::client_error::{BridgeError, BridgeErrorCode};
use gents_store::client_journal::runtime_access::{self, AccessStatus};
use gents_store::client_journal::runtime_directory::RuntimeDirectory;
use gents_store::config_client::ConfigAccess;
use nuclei::sync::mpsc;

use super::source::{self, Opening};
use super::{bang, forms, work};

pub(super) fn intent_channel(
    _runtime: &Handle,
) -> (Sender<Intent>, mpsc::UnboundedReceiver<Intent>) {
    let (intents, intended) = std::sync::mpsc::channel::<Intent>();
    let (forward, bridged) = nuclei::sync::mpsc::unbounded_channel();
    // Ends when the App drops its sender.
    nuclei::task::spawn_blocking(move || {
        while let Ok(intent) = intended.recv() {
            if forward.send(intent).is_err() {
                return;
            }
        }
    })
    .detach();
    (intents, bridged)
}

/// Runs the shell's source on `first`'s node, then on each node a switch names, telling the
/// shell each node before its run starts; a remote's run has no branch or working tree. Ends
/// once the shell closes.
pub(super) async fn drive(
    first: Opening,
    mut intents: mpsc::UnboundedReceiver<Intent>,
    updates: Sender<Input>,
    runtime: Handle,
) {
    let (home, local) = (first.home.clone(), first.local.clone());
    let (tree, launch) = (first.tree.clone(), first.launch.clone());
    let groups = first.groups.clone();
    let mut opening = first;
    let _ = updates.send(Input::Runtime(Update::Node(opening.node.clone())));
    loop {
        let run = source::run(opening, &mut intents, updates.clone(), runtime.clone());
        let Some(node) = run.await else {
            return;
        };
        opening = if node.did == local.did {
            let work = work::work_for(&home).await;
            opening_on(node, &local, work, &home, (tree.clone(), launch.clone()))
        } else {
            let work = match find(&home, &node.did).await {
                Ok(record) => work::work_for_remote(&home, &record).await,
                Err(why) => Err(why),
            };
            opening_on(node, &local, work, &home, (None, None))
        };
        opening.groups = groups.clone();
        let (sender, receiver) = intent_channel(&runtime);
        intents = receiver;
        let graphql = opening
            .work
            .as_ref()
            .map(|work| work.endpoint.url().to_string())
            .unwrap_or_default();
        if updates
            .send(Input::SwitchNode(opening.node.clone(), graphql, sender))
            .is_err()
        {
            return;
        }
    }
}

/// What reads or writes this computer's home answers while the shell is on a remote.
const ONLY_HERE: &str = "Only on this computer.";

/// The answer to `intent` on a remote when it reads or writes this computer's home.
pub(super) fn only_here(intent: &Intent) -> Option<Update> {
    match intent {
        Intent::ReadMenu(
            menu @ (MenuId::Workflows
            | MenuId::AllowedFolders
            | MenuId::UxPlugins
            | MenuId::Packs
            | MenuId::Status
            | MenuId::Usage),
        ) => Some(Update::Menu {
            menu: *menu,
            rows: Ok(vec![MenuRow {
                text: format!(" {ONLY_HERE}"),
                tone: Tone::Label,
                enter: None,
                d: None,
                more: Vec::new(),
            }]),
        }),
        Intent::Act {
            act: MenuAct::RefreshUsage | MenuAct::Pack(_),
            ..
        } => Some(Update::Notice(ONLY_HERE.to_string())),
        _ => None,
    }
}

/// What a lost source still answers: the Nodes menu, its acts, the node forms, and image reads
/// and `!` commands, which need no node.
pub(super) fn answered_while_lost(intent: &Intent) -> bool {
    match intent {
        Intent::ReadMenu(menu) => *menu == MenuId::Nodes,
        Intent::ReadImage { .. } | Intent::RunShell { .. } | Intent::StopShell { .. } => true,
        Intent::Act { act, .. } => matches!(act, MenuAct::Node(_)),
        Intent::OpenForm { form, .. } | Intent::SaveForm { form, .. } => {
            matches!(form, FormRef::AddNode | FormRef::RenameNode(_))
        }
        _ => false,
    }
}

/// A run on `node` after a switch: what `gents` was opened with belongs to the first run only.
fn opening_on(
    node: NodeRef,
    local: &NodeRef,
    work: Result<work::Work, String>,
    home: &Path,
    (tree, launch): (Option<PathBuf>, Option<String>),
) -> Opening {
    Opening {
        node,
        local: local.clone(),
        agent: None,
        prompt: None,
        session: None,
        unrestricted_agent: None,
        work,
        home: home.to_path_buf(),
        tree,
        launch,
        groups: bang::Groups::default(),
    }
}

/// The Nodes menu: this computer, each node saved in this terminal's own directory, then
/// ` + Add node`. `current` is the DID of the node the shell is on.
pub(super) async fn rows(
    home: &Path,
    local: &NodeRef,
    current: &str,
) -> Result<Vec<MenuRow>, String> {
    let saved = saved(home).await.map_err(|error| format!("{error:#}"))?;
    Ok(shown(local, current, &saved))
}

/// The connections this terminal saved, read without taking the directory's writer lease.
async fn saved(home: &Path) -> anyhow::Result<Vec<RuntimeConnection>> {
    let paths = gents_service::home_state::cli_identity_paths(home)?;
    let path = paths.runtime_directory_path();
    Ok(gents_store::client_journal::runtime_directory::load_runtime_connections(path).await?)
}

fn shown(local: &NodeRef, current: &str, saved: &[RuntimeConnection]) -> Vec<MenuRow> {
    let mut rows = vec![row(local, "On this device", current, None)];
    for record in saved.iter().filter(|record| record.node_did != local.did) {
        let node = NodeRef {
            did: record.node_did.clone(),
            name: record.label.clone(),
            local: false,
        };
        let enter = match record.access_state {
            Some(ClientAccessState::Approved) => None,
            Some(ClientAccessState::Pending) | None if record.access_request.is_some() => {
                Some(ask(&node))
            }
            Some(ClientAccessState::Pending) | None => Some(again(&node)),
            Some(ClientAccessState::Rejected | ClientAccessState::Revoked) => Some(again(&node)),
        };
        let word = if matches!(record.access_state, None | Some(ClientAccessState::Pending))
            && record.access_request.is_none()
        {
            Some("Request access".into())
        } else {
            waiting(record.access_state, &node.name)
        };
        let mut row = row(&node, word.as_deref().unwrap_or("Remote"), current, enter);
        row.more = more(&node);
        rows.push(row);
    }
    rows.push(MenuRow {
        text: " + Add node".to_string(),
        tone: Tone::Plain,
        enter: Some(MenuAct::Open(FormRef::AddNode)),
        d: None,
        more: Vec::new(),
    });
    rows
}

/// `node`'s row; `enter` is what a node not yet admitted does instead of switching.
fn row(node: &NodeRef, word: &str, current: &str, enter: Option<MenuAct>) -> MenuRow {
    let here = node.did == current;
    let (mark, tone) = match (&enter, here) {
        (_, true) => ('●', Tone::Plain),
        (Some(_), false) => ('○', Tone::Label),
        (None, false) => (' ', Tone::Plain),
    };
    let name = &node.name;
    MenuRow {
        text: format!(" {mark} {name:<16} {word:<32} {}", short(&node.did)),
        tone,
        enter: enter.or_else(|| {
            Some(MenuAct::Node(NodeAct::Use {
                node: node.clone(),
                confirmed: false,
            }))
        }),
        d: None,
        more: Vec::new(),
    }
}

fn ask(node: &NodeRef) -> MenuAct {
    MenuAct::Node(NodeAct::Status { node: node.clone() })
}

fn again(node: &NodeRef) -> MenuAct {
    MenuAct::Node(NodeAct::RequestAgain { node: node.clone() })
}

/// What `.` offers on a saved node.
fn more(node: &NodeRef) -> Vec<(String, MenuAct)> {
    vec![
        (
            "Rename".to_string(),
            MenuAct::Open(FormRef::RenameNode(node.did.clone())),
        ),
        (
            "Check connection".to_string(),
            MenuAct::Node(NodeAct::Check { node: node.clone() }),
        ),
        (
            "Remove connection".to_string(),
            MenuAct::Node(NodeAct::Remove {
                node: node.clone(),
                confirmed: false,
            }),
        ),
    ]
}

/// The desktop's Add node dialog (`AgentsScreen.tsx:345-425`), showing the DID this terminal
/// asks with.
pub(super) async fn add_form(home: &Path) -> Result<Form, String> {
    let cli = gents_service::home_state::client_identity_for(home).await;
    let cli = cli.map_err(|error| format!("{error:#}"))?;
    let address = forms::hinted(
        forms::field("address", "Node server address", FieldKind::Text, ""),
        "https://your-node.example",
    );
    let client = forms::field(
        "client",
        "This terminal",
        FieldKind::Fixed,
        short(cli.did()),
    );
    Ok(Form {
        form: FormRef::AddNode,
        title: "Add node".to_string(),
        note: vec![
            "Enter a Gents server address. Its administrator reviews your access request."
                .to_string(),
        ],
        fields: vec![
            forms::helped(
                address,
                "host:port, a URL, or the endpoint line `gents status` prints on that node",
            ),
            forms::helped(client, "The node's administrator approves this DID."),
        ],
        actions: Vec::new(),
    })
}

/// Requests access at the address `values` holds; a failure shows under it.
pub(super) async fn add(home: &Path, values: &FormValues) -> Result<String, FormError> {
    let address = forms::value(&values.0, "address").trim();
    request(home, address)
        .await
        .map_err(|why| forms::problem("address", &why))
}

/// What the Nodes menu's acts say; `None` when the rows say it, and for a switch or a confirmed
/// remove, which the source runs itself.
pub(super) async fn act(home: &Path, act: &NodeAct) -> Option<String> {
    match act {
        NodeAct::Status { node } => status(home, node).await,
        NodeAct::RequestAgain { node } => Some(match find(home, &node.did).await {
            Ok(record) => request(home, &record.graphql)
                .await
                .unwrap_or_else(|why| why),
            Err(why) => why,
        }),
        NodeAct::Check { node } => {
            let name = &node.name;
            let checked = match find(home, &node.did).await {
                Ok(record) => probe(home, &record).await,
                Err(why) => return Some(format!("Couldn't check {name}: {why}")),
            };
            Some(match checked {
                Ok(()) => format!("Connected to {name}"),
                Err(error) if error.refused() => format!("{name} doesn’t accept this app"),
                Err(error) => format!("Couldn't check {name}: {error}"),
            })
        }
        NodeAct::Use { .. } | NodeAct::Remove { .. } => None,
    }
}

/// `PeerList`'s remove (`AgentsScreen.tsx:302-340`): the question asked first.
pub(super) fn confirm_remove(node: NodeRef) -> Update {
    let title = format!("Remove {}?", node.name);
    let note = " This removes the saved connection from this terminal. It does not delete the \
                remote node or change its access grants.";
    let line = |text: &str, tone, enter| MenuRow {
        text: text.to_string(),
        tone,
        enter,
        d: None,
        more: Vec::new(),
    };
    let remove = MenuAct::Node(NodeAct::Remove {
        node,
        confirmed: true,
    });
    let rows = vec![
        line(note, Tone::Label, None),
        line(" Remove connection", Tone::Plain, Some(remove)),
        line(" Keep connection", Tone::Plain, Some(MenuAct::Cancel)),
    ];
    Update::Ask { title, rows }
}

/// Forgets `node_did`'s saved connection: the desktop's toast, or why it could not.
pub(super) async fn remove(home: &Path, node_did: &str) -> Result<String, String> {
    let removed = async {
        directory(home)
            .await?
            .remove(node_did)
            .await
            .map_err(anyhow::Error::from)
    };
    match removed.await {
        Ok(_) => Ok("Connection removed".to_string()),
        Err(error) => Err(format!("Couldn’t remove the connection: {error:#}")),
    }
}

/// The desktop's Rename node dialog (`AgentsScreen.tsx:265-273`) on `node_did`'s saved label.
pub(super) async fn rename_form(home: &Path, node_did: &str) -> Result<Form, String> {
    let record = find(home, node_did).await?;
    Ok(Form {
        form: FormRef::RenameNode(node_did.to_string()),
        title: "Rename node".to_string(),
        note: vec![
            "The saved label on this terminal; the node's own name does not change.".to_string(),
        ],
        fields: vec![forms::field(
            "label",
            "Label",
            FieldKind::Text,
            &record.label,
        )],
        actions: Vec::new(),
    })
}

pub(super) async fn rename(
    home: &Path,
    node_did: &str,
    values: &FormValues,
) -> Result<String, FormError> {
    let label = forms::value(&values.0, "label");
    let renamed = async { runtime_access::rename(&directory(home).await?, node_did, label).await };
    match renamed.await {
        Ok(()) => Ok("Renamed".to_string()),
        Err(error) => Err(forms::problem("label", &format!("{error:#}"))),
    }
}

/// Why a remote is lost in the desktop's words (`ComposerReason.tsx:101-104`), from one probe
/// of its saved connection; `why` when it answers or none is saved.
pub(super) async fn lost_words(home: &Path, node: &NodeRef, why: String) -> String {
    let Ok(record) = find(home, &node.did).await else {
        return why;
    };
    match probe(home, &record).await {
        Ok(()) => why,
        Err(error) if error.refused() => format!("{} doesn't accept this app", record.label),
        Err(_) => format!("{} is offline", record.label),
    }
}

/// One signed snapshot read of the saved node as this terminal's CLI User; nothing is stored.
async fn probe(home: &Path, node: &RuntimeConnection) -> Result<(), SnapshotReadError> {
    let (did, graphql) = (&node.node_did, &node.graphql);
    let endpoint = gents_service::home_state::remote_graphql_endpoint(home, did, graphql).await?;
    let access = ConfigAccess::Graphql(endpoint);
    load_active_node_snapshot_on(&access, did).await.map(drop)
}

/// `node_did`'s saved connection, read without the writer lease.
async fn find(home: &Path, node_did: &str) -> Result<RuntimeConnection, String> {
    let saved = saved(home).await.map_err(|error| format!("{error:#}"))?;
    let record = saved.into_iter().find(|record| record.node_did == node_did);
    record.ok_or_else(|| "runtime connection is not configured".to_string())
}

/// The desktop's add (`AgentsScreen.tsx:345-425`): the runtime `address` serves, saved with a
/// new request to it. Answers the desktop's toast, or `Couldn't request access: <reason>`.
async fn request(home: &Path, address: &str) -> Result<String, String> {
    let requested = async {
        let connection = gents_observe::client_runtime::runtime_connection_at(address).await?;
        let (node, graphql) = (&connection.node_did, &connection.graphql);
        let endpoint = gents_service::home_state::remote_graphql_endpoint(home, node, graphql);
        let endpoint = endpoint
            .await
            .map_err(BridgeError::classify_transport_error)?;
        let directory = directory(home)
            .await
            .map_err(BridgeError::classify_transport_error)?;
        if let Some(saved) = directory
            .records()
            .into_iter()
            .find(|saved| saved.node_did == *node)
        {
            match saved.access_state {
                Some(ClientAccessState::Approved) => {
                    return Ok(format!("{} is already connected", saved.label));
                }
                Some(ClientAccessState::Pending) | None if saved.access_request.is_some() => {
                    return Ok(format!("Waiting for access to {}", saved.label));
                }
                _ => {}
            }
        }
        runtime_access::request_access(&directory, &endpoint, connection)
            .await
            .map(|receipt| sent(&receipt))
            .map_err(BridgeError::classify_transport_error)
    };
    match requested.await {
        Ok(message) => Ok(message),
        Err(error) => Err(format!("Couldn't request access: {}", reason(&error))),
    }
}

/// Asks `node` about this terminal's retained request once, as the desktop's status call does.
/// An approved node says nothing: its row turns switchable.
async fn status(home: &Path, node: &NodeRef) -> Option<String> {
    let asked = async {
        let directory = directory(home).await?;
        let saved = runtime_access::saved(&directory, &node.did)?;
        let (did, graphql) = (&saved.node_did, &saved.graphql);
        let endpoint = gents_service::home_state::remote_graphql_endpoint(home, did, graphql);
        runtime_access::access_status(&directory, &endpoint.await?, saved).await
    };
    match asked.await {
        Ok(AccessStatus::RequestedAgain(receipt)) => Some(sent(&receipt)),
        Ok(AccessStatus::Answered { receipt, .. }) => waiting(Some(receipt.state), &node.name),
        Err(error) => Some(reason(&BridgeError::classify_transport_error(error))),
    }
}

/// This terminal's directory of saved connections, as its one writer.
async fn directory(home: &Path) -> anyhow::Result<RuntimeDirectory> {
    let paths = gents_service::home_state::cli_identity_paths(home)?;
    Ok(RuntimeDirectory::open(paths.runtime_directory_path()).await?)
}

/// The desktop's toast for a sent request.
fn sent(receipt: &ClientAccessReceipt) -> String {
    let id = &receipt.request_id;
    format!("Access request {id} sent · waiting for acceptance")
}

/// The desktop's words for an address nothing answers (`peerConnectionErrors.ts:36-37`), else
/// the owner's message.
fn reason(error: &BridgeError) -> String {
    match (&error.code, &error.endpoint) {
        (BridgeErrorCode::EndpointUnreachable, Some(origin)) => format!(
            "Could not fetch runtime connection details from {origin}. Check that the runtime \
             is running and the address is reachable."
        ),
        _ => error.message.clone(),
    }
}

/// What a saved node not yet admitted says; nothing once approved.
fn waiting(state: Option<ClientAccessState>, name: &str) -> Option<String> {
    match state {
        Some(ClientAccessState::Approved) => None,
        Some(ClientAccessState::Pending) | None => Some(format!("Waiting for {name} to accept")),
        Some(ClientAccessState::Rejected) => Some("Access rejected".to_string()),
        Some(ClientAccessState::Revoked) => Some("Access revoked".to_string()),
    }
}

/// The last 8 characters of `did`, as the desktop shows a node's; a shorter DID, or one whose
/// cut would split a character, shows whole.
pub(super) fn short(did: &str) -> &str {
    did.get(did.len().saturating_sub(8)..).unwrap_or(did)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use gents_shell::source::Connection;
    use gents_store::client_journal::paths::DesktopPaths;
    use gents_store::client_journal::principal_identity::PrincipalIdentity;

    /// An initialized home on this computer's node `studio`, whose CLI identity lives in it.
    pub(in crate::commands::shell) async fn cli_home() -> (tempfile::TempDir, NodeRef) {
        let home = tempfile::tempdir().unwrap();
        let cli = home.path().join("cli");
        gents_service::home_state::write_init_config(
            home.path(),
            &gents_service::state::StoredInitConfig {
                home: home.path().to_string_lossy().into_owned(),
                node_name: "studio".into(),
                node_did: "did:key:studio".into(),
                key_path: None,
                identity_backend: None,
                keychain_label: None,
                secure_enclave_label: None,
                tool_package: None,
                tool_ceiling: gents_service::args::ToolCeilingArg::MetaOnly,
                tool_root: None,
                store_encryption: None,
                document_acp: Default::default(),
                client_identity: Some(cli.to_string_lossy().into_owned()),
                registry: None,
            },
        )
        .unwrap();
        let paths = DesktopPaths::from_root(cli);
        paths.ensure_root_dirs().await.unwrap();
        PrincipalIdentity::load_or_create(&paths).await.unwrap();
        let studio = NodeRef {
            did: "did:key:studio".to_string(),
            name: "studio".to_string(),
            local: true,
        };
        (home, studio)
    }

    pub(in crate::commands::shell) fn saved_node(
        did: &str,
        label: &str,
        graphql: &str,
        state: Option<ClientAccessState>,
    ) -> RuntimeConnection {
        RuntimeConnection {
            node_did: did.to_string(),
            label: label.to_string(),
            graphql: graphql.to_string(),
            local_node_home: None,
            access_request: None,
            access_state: state,
        }
    }

    pub(in crate::commands::shell) async fn save(home: &Path, record: RuntimeConnection) {
        let paths = gents_service::home_state::cli_identity_paths(home).unwrap();
        let directory = RuntimeDirectory::open(paths.runtime_directory_path())
            .await
            .unwrap();
        directory.upsert(record).await.unwrap();
    }

    fn node(did: &str, name: &str, local: bool) -> NodeRef {
        NodeRef {
            did: did.to_string(),
            name: name.to_string(),
            local,
        }
    }

    /// The next update `told` gets.
    pub(in crate::commands::shell) async fn told(
        told: &std::sync::Arc<std::sync::Mutex<std::sync::mpsc::Receiver<Input>>>,
    ) -> Update {
        let input = next_input(told).await;
        match input {
            Input::Runtime(update) => update,
            other => panic!("{other:?}"),
        }
    }

    async fn next_input(told: &Told) -> Input {
        let told = told.clone();
        nuclei::task::spawn_blocking(move || {
            let told = told.lock().unwrap();
            told.recv_timeout(super::super::tests::WAIT)
        })
        .await
        .expect("the source should have told something by now")
    }

    async fn switched(told: &Told, expected: &NodeRef, graphql: &str) -> Sender<Intent> {
        loop {
            match next_input(told).await {
                Input::SwitchNode(node, sent, sender) => {
                    assert_eq!(&node, expected);
                    assert_eq!(sent, graphql);
                    return sender;
                }
                Input::Runtime(_) => {}
                other => panic!("{other:?}"),
            }
        }
    }

    /// `drive` from `first` on the test runtime: its intents and what it tells.
    pub(in crate::commands::shell) fn driven(
        first: Opening,
    ) -> (
        mpsc::UnboundedSender<Intent>,
        std::sync::Arc<std::sync::Mutex<std::sync::mpsc::Receiver<Input>>>,
    ) {
        let (intents, intended) = mpsc::unbounded_channel();
        let (updates, told) = std::sync::mpsc::channel();
        let runtime = gents_store::test_support::test_edge();
        runtime.spawn(drive(first, intended, updates, runtime.clone()));
        (intents, std::sync::Arc::new(std::sync::Mutex::new(told)))
    }

    pub(in crate::commands::shell) fn switch(node: &NodeRef) -> Intent {
        Intent::Act {
            menu: gents_shell::sample::MenuId::Nodes,
            act: MenuAct::Node(NodeAct::Use {
                node: node.clone(),
                confirmed: true,
            }),
        }
    }

    fn texts(rows: &[MenuRow]) -> Vec<(&str, Tone)> {
        rows.iter()
            .map(|row| (row.text.as_str(), row.tone))
            .collect()
    }

    #[test]
    fn the_nodes_menu_lists_this_computer_then_saved_nodes_then_add() {
        let studio = node("did:key:z6MkStudio0001", "studio", true);
        let rack = node("did:key:z6MkRack70002", "rack-7", false);
        let graphql = "http://127.0.0.1:9/api/v0/graphql";
        let saved = [
            saved_node(&studio.did, "studio again", graphql, None),
            saved_node(
                &rack.did,
                "rack-7",
                graphql,
                Some(ClientAccessState::Approved),
            ),
            saved_node("did:key:lab0", "lab-box", graphql, None),
            saved_node(
                "did:key:lab1",
                "lab-two",
                graphql,
                Some(ClientAccessState::Pending),
            ),
            saved_node(
                "did:key:no2",
                "denied",
                graphql,
                Some(ClientAccessState::Rejected),
            ),
            saved_node(
                "did:key:no3",
                "gone",
                graphql,
                Some(ClientAccessState::Revoked),
            ),
        ];
        let rows = shown(&studio, &studio.did, &saved);
        let line = |mark: char, name: &str, word: &str, did: &str| {
            format!(" {mark} {name:<16} {word:<32} {}", short(did))
        };
        assert_eq!(
            texts(&rows),
            [
                (
                    &*line('●', "studio", "On this device", &studio.did),
                    Tone::Plain
                ),
                (&*line(' ', "rack-7", "Remote", &rack.did), Tone::Plain),
                (
                    &*line('○', "lab-box", "Request access", "did:key:lab0"),
                    Tone::Label
                ),
                (
                    &*line('○', "lab-two", "Request access", "did:key:lab1"),
                    Tone::Label
                ),
                (
                    &*line('○', "denied", "Access rejected", "did:key:no2"),
                    Tone::Label
                ),
                (
                    &*line('○', "gone", "Access revoked", "did:key:no3"),
                    Tone::Label
                ),
                (" + Add node", Tone::Plain),
            ]
        );
        let use_node = |node: &NodeRef| {
            Some(MenuAct::Node(NodeAct::Use {
                node: node.clone(),
                confirmed: false,
            }))
        };
        assert_eq!(rows[0].enter, use_node(&studio));
        assert!(rows[0].more.is_empty());
        assert_eq!(rows[1].enter, use_node(&rack));
        let labels: Vec<_> = rows[1]
            .more
            .iter()
            .map(|(label, _)| label.as_str())
            .collect();
        assert_eq!(labels, ["Rename", "Check connection", "Remove connection"]);
        assert_eq!(
            rows[1].more[0].1,
            MenuAct::Open(FormRef::RenameNode(rack.did.clone()))
        );
        let lab = node("did:key:lab0", "lab-box", false);
        assert_eq!(
            rows[2].enter,
            Some(MenuAct::Node(NodeAct::RequestAgain { node: lab }))
        );
        let denied = node("did:key:no2", "denied", false);
        assert_eq!(
            rows[4].enter,
            Some(MenuAct::Node(NodeAct::RequestAgain { node: denied }))
        );
        assert!(matches!(
            rows[5].enter,
            Some(MenuAct::Node(NodeAct::RequestAgain { .. }))
        ));
        assert_eq!(rows[6].enter, Some(MenuAct::Open(FormRef::AddNode)));

        let on_rack = shown(&studio, &rack.did, &saved);
        assert_eq!(
            texts(&on_rack)[..2],
            [
                (
                    &*line(' ', "studio", "On this device", &studio.did),
                    Tone::Plain
                ),
                (&*line('●', "rack-7", "Remote", &rack.did), Tone::Plain),
            ]
        );
        assert_eq!(short("did:k"), "did:k");
    }

    #[nuclei::test]
    async fn the_nodes_menu_reads_this_terminals_saved_connections() {
        let (home, studio) = cli_home().await;
        let rows = rows(home.path(), &studio, &studio.did).await.unwrap();
        let shown: Vec<_> = rows.iter().map(|row| row.text.trim()).collect();
        assert_eq!(shown.len(), 2, "{shown:?}");
        assert!(shown[0].starts_with("● studio"), "{shown:?}");
        assert_eq!(shown[1], "+ Add node");

        let graphql = "http://127.0.0.1:9/api/v0/graphql";
        let approved = Some(ClientAccessState::Approved);
        save(
            home.path(),
            saved_node("did:key:rack", "rack-7", graphql, approved),
        )
        .await;
        let rows = super::rows(home.path(), &studio, &studio.did)
            .await
            .unwrap();
        assert!(rows[1].text.starts_with("   rack-7 "), "{:?}", rows[1].text);
        assert_eq!(rows.len(), 3);
    }

    #[nuclei::test]
    async fn drive_tells_each_node_before_its_run() {
        let (home, studio) = cli_home().await;
        let node = super::super::tests::ChatNode::new().await;
        let rack = NodeRef {
            did: super::super::tests::OWNER.to_string(),
            name: "rack-7".to_string(),
            local: false,
        };
        let folders = (None, None);
        let first = opening_on(rack.clone(), &studio, Ok(node.work()), home.path(), folders);
        let (intents, updates) = driven(first);
        assert_eq!(told(&updates).await, Update::Node(rack));

        intents.send(switch(&studio)).unwrap();
        let _next = switched(&updates, &studio, "").await;
        let update = told(&updates).await;
        let Update::Connection(Connection::Lost(why)) = &update else {
            panic!("{update:?}");
        };
        assert!(why.starts_with("no runtime: "), "{why}");
    }

    type Told = std::sync::Arc<std::sync::Mutex<std::sync::mpsc::Receiver<Input>>>;

    /// A run on `on` with no runtime, once it said so: its intents, what it tells, and
    /// the node a switch names.
    async fn lost_source(
        home: &Path,
        studio: &NodeRef,
        on: &NodeRef,
    ) -> (
        mpsc::UnboundedSender<Intent>,
        Told,
        nuclei::Task<Option<NodeRef>>,
    ) {
        let first = opening_on(on.clone(), studio, Err("off".into()), home, (None, None));
        let (intents, mut intended) = mpsc::unbounded_channel();
        let (updates, told) = std::sync::mpsc::channel();
        let told = std::sync::Arc::new(std::sync::Mutex::new(told));
        let run = nuclei::spawn(async move {
            source::run(
                first,
                &mut intended,
                updates,
                gents_store::test_support::test_edge(),
            )
            .await
        });
        let update = super::tests::told(&told).await;
        assert!(
            matches!(update, Update::Connection(Connection::Lost(_))),
            "{update:?}"
        );
        (intents, told, run)
    }

    #[nuclei::test]
    async fn a_lost_source_still_lists_nodes_and_switches() {
        let (home, studio) = cli_home().await;
        let (intents, told, run) = lost_source(home.path(), &studio, &studio).await;

        intents
            .send(Intent::ReadMenu(gents_shell::sample::MenuId::Tasks))
            .unwrap();
        intents
            .send(Intent::ReadMenu(gents_shell::sample::MenuId::Nodes))
            .unwrap();
        let update = super::tests::told(&told).await;
        let Update::Menu {
            menu: gents_shell::sample::MenuId::Nodes,
            rows: Ok(rows),
        } = &update
        else {
            panic!("{update:?}");
        };
        assert!(rows[0].text.starts_with(" ● studio "), "{:?}", rows[0].text);

        let rack = NodeRef {
            did: "did:key:rack".to_string(),
            name: "rack-7".to_string(),
            local: false,
        };
        intents.send(switch(&rack)).unwrap();
        assert_eq!(super::super::tests::within(run).await, Some(rack));
    }

    #[nuclei::test]
    async fn work_for_remote_binds_the_saved_did() {
        let (home, _) = cli_home().await;
        let rack = saved_node(
            "did:key:rack",
            "rack-7",
            "https://rack.example/api/v0/graphql",
            Some(ClientAccessState::Approved),
        );
        let work = work::work_for_remote(home.path(), &rack).await.unwrap();
        assert_eq!(work.endpoint.runtime_node_did(), Some("did:key:rack"));
        let paths = DesktopPaths::from_root(home.path().join("cli"));
        let identity = PrincipalIdentity::load_or_create(&paths).await.unwrap();
        assert_eq!(work.access().actor_did().as_deref(), Some(identity.did()));
    }

    #[nuclei::test]
    async fn drive_moves_from_a_lost_node_to_the_next() {
        let (home, studio) = cli_home().await;
        let closed = "http://127.0.0.1:1/api/v0/graphql";
        let approved = Some(ClientAccessState::Approved);
        save(
            home.path(),
            saved_node("did:key:rack", "rack-7", closed, approved),
        )
        .await;
        let first = opening_on(
            studio.clone(),
            &studio,
            Err("off".into()),
            home.path(),
            (None, None),
        );
        let (intents, updates) = driven(first);
        assert_eq!(told(&updates).await, Update::Node(studio.clone()));
        let lost = |update: Update| match update {
            Update::Connection(Connection::Lost(why)) => why,
            update => panic!("{update:?}"),
        };
        lost(told(&updates).await);

        let rack = node("did:key:rack", "rack-7", false);
        intents.send(switch(&rack)).unwrap();
        let _ = intents.send(switch(&studio));
        let intents = switched(&updates, &rack, closed).await;
        lost(told(&updates).await);

        let gone = node("did:key:gone", "gone", false);
        intents.send(switch(&gone)).unwrap();
        let intents = switched(&updates, &gone, "").await;
        let why = lost(told(&updates).await);
        assert!(
            why.contains("runtime connection is not configured"),
            "{why}"
        );

        intents.send(switch(&studio)).unwrap();
        let _next = switched(&updates, &studio, "").await;
    }

    /// `runtime` at an address of its own, whose plain `/status` also names it `name`, as a
    /// runtime's does; every other request, the signed status read among them, reaches it.
    async fn served_at(
        runtime: &gents::client_test_support::ServedRuntimeHome,
        name: &str,
    ) -> String {
        use nuclei::io::{AsyncReadExt, AsyncWriteExt};
        let upstream = runtime.graphql().trim_start_matches("http://");
        let upstream = upstream.split('/').next().unwrap().to_string();
        let status = serde_json::json!({"node_did": runtime.node_did(), "node_name": name});
        let status = status.to_string();
        let listener = nuclei::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        nuclei::spawn(async move {
            while let Ok((mut client, _)) = listener.accept().await {
                let (upstream, status) = (upstream.clone(), status.clone());
                nuclei::spawn(async move {
                    let mut head = vec![0; 8192];
                    let Ok(read) = client.read(&mut head).await else {
                        return;
                    };
                    if head[..read].starts_with(b"GET /status ") {
                        let answer = format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\
                             content-length: {}\r\nconnection: close\r\n\r\n{status}",
                            status.len()
                        );
                        let _ = client.write_all(answer.as_bytes()).await;
                        return;
                    }
                    let Ok(mut server) = nuclei::net::TcpStream::connect(&upstream).await else {
                        return;
                    };
                    if server.write_all(&head[..read]).await.is_ok() {
                        let _ = nuclei::io::copy_bidirectional(&mut client, &mut server).await;
                    }
                })
                .detach();
            }
        })
        .detach();
        address
    }

    fn values(address: &str) -> gents_shell::source::FormValues {
        gents_shell::source::FormValues(super::super::testing::sent(&[("address", address)]))
    }

    fn act(act: NodeAct) -> Intent {
        Intent::Act {
            menu: MenuId::Nodes,
            act: MenuAct::Node(act),
        }
    }

    async fn record(home: &Path, did: &str) -> RuntimeConnection {
        let saved = saved(home).await.unwrap();
        saved
            .into_iter()
            .find(|record| record.node_did == did)
            .unwrap()
    }

    fn request_id(record: &RuntimeConnection) -> String {
        record.access_request.as_ref().unwrap().request_id.clone()
    }

    /// The Nodes menu told after an act.
    async fn nodes_told(told: &Told) -> Vec<MenuRow> {
        match super::tests::told(told).await {
            Update::Menu {
                menu: MenuId::Nodes,
                rows: Ok(rows),
            } => rows,
            update => panic!("{update:?}"),
        }
    }

    async fn notice_told(told: &Told) -> String {
        match super::tests::told(told).await {
            Update::Notice(notice) => notice,
            update => panic!("{update:?}"),
        }
    }

    #[nuclei::test]
    async fn add_node_shows_the_desktops_copy_and_this_terminal() {
        use super::super::testing::{keys_of, shown_values};
        use gents_shell::source::FieldKind;
        let (home, _) = cli_home().await;
        let cli = DesktopPaths::from_root(home.path().join("cli"));
        let cli = PrincipalIdentity::load_or_create(&cli).await.unwrap();

        let form = add_form(home.path()).await.unwrap();

        assert_eq!(form.form, FormRef::AddNode);
        assert_eq!(form.title, "Add node");
        assert_eq!(
            form.note,
            ["Enter a Gents server address. Its administrator reviews your access request."]
        );
        assert_eq!(
            shown_values(&form),
            [("address", ""), ("client", short(cli.did()))]
        );
        assert_eq!(keys_of(&form, &FieldKind::Text), ["address"]);
        assert_eq!(keys_of(&form, &FieldKind::Fixed), ["client"]);
        let address = &form.fields[0];
        assert_eq!(address.label, "Node server address");
        assert_eq!(address.placeholder, "https://your-node.example");
        assert_eq!(
            address.help.as_deref(),
            Some("host:port, a URL, or the endpoint line `gents status` prints on that node")
        );
        let client = &form.fields[1];
        assert_eq!(client.label, "This terminal");
        assert_eq!(
            client.help.as_deref(),
            Some("The node's administrator approves this DID.")
        );
        assert!(form.actions.is_empty());
    }

    #[nuclei::test]
    async fn an_address_nothing_answers_fails_under_the_field() {
        let (home, studio) = cli_home().await;
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let (intents, told, _run) = lost_source(home.path(), &studio, &studio).await;

        let address = format!("127.0.0.1:{port}");
        let values = values(&address);
        let (form, opening) = (FormRef::AddNode, 3);
        intents
            .send(Intent::SaveForm {
                form,
                opening,
                values,
            })
            .unwrap();

        let message = format!(
            "Couldn't request access: Could not fetch runtime connection details from \
             http://127.0.0.1:{port}. Check that the runtime is running and the address is \
             reachable."
        );
        let error = gents_shell::source::FormError {
            field: Some("address".to_string()),
            message,
        };
        assert_eq!(
            super::tests::told(&told).await,
            Update::FormSaved {
                form: FormRef::AddNode,
                opening: 3,
                result: Err(error),
            }
        );
        assert!(saved(home.path()).await.unwrap().is_empty());
    }

    #[nuclei::test(threads = 4)]
    async fn adding_a_node_saves_a_waiting_connection() {
        let runtime = gents::client_test_support::ServedRuntimeHome::start().await;
        let address = served_at(&runtime, "rack-7").await;
        let (home, studio) = cli_home().await;
        let (intents, told, _run) = lost_source(home.path(), &studio, &studio).await;

        let values = values(&address);
        let (form, opening) = (FormRef::AddNode, 4);
        intents
            .send(Intent::SaveForm {
                form,
                opening,
                values,
            })
            .unwrap();

        let update = super::tests::told(&told).await;
        let record = record(home.path(), runtime.node_did()).await;
        let sent = format!(
            "Access request {} sent · waiting for acceptance",
            request_id(&record)
        );
        assert_eq!(
            update,
            Update::FormSaved {
                form: FormRef::AddNode,
                opening: 4,
                result: Ok(sent),
            }
        );
        assert_eq!(record.label, "rack-7");
        assert_eq!(record.graphql, format!("{address}/api/v0/graphql"));
        assert_eq!(record.access_state, Some(ClientAccessState::Pending));
        let rows = rows(home.path(), &studio, &studio.did).await.unwrap();
        assert!(
            rows[1].text.contains("Waiting for rack-7 to accept"),
            "{:?}",
            rows[1].text
        );
        let mut approved = record.clone();
        approved.access_state = Some(ClientAccessState::Approved);
        save(home.path(), approved.clone()).await;
        assert!(request(home.path(), &address)
            .await
            .unwrap()
            .contains("already connected"));
        assert_eq!(
            find(home.path(), &approved.node_did).await.unwrap(),
            approved
        );
        runtime.shutdown().await;
    }

    #[nuclei::test(threads = 4)]
    async fn a_waiting_node_is_asked_again_and_a_refused_one_requests_again() {
        use gents_protocol::client_access::{ClientAccessDecision, DecideClientAccess};
        let runtime = gents::client_test_support::ServedRuntimeHome::start().await;
        let address = served_at(&runtime, "rack-7").await;
        let (home, studio) = cli_home().await;
        let (intents, told, _run) = lost_source(home.path(), &studio, &studio).await;
        let (form, opening, values) = (FormRef::AddNode, 1, values(&address));
        intents
            .send(Intent::SaveForm {
                form,
                opening,
                values,
            })
            .unwrap();
        super::tests::told(&told).await;
        let rack = node(runtime.node_did(), "rack-7", false);
        let first = request_id(&record(home.path(), &rack.did).await);

        intents
            .send(act(NodeAct::Status { node: rack.clone() }))
            .unwrap();
        assert_eq!(notice_told(&told).await, "Waiting for rack-7 to accept");
        let rows = nodes_told(&told).await;
        assert!(rows[1].text.contains("Waiting for rack-7 to accept"));

        let decision = DecideClientAccess {
            node_did: rack.did.clone(),
            request_id: first.clone(),
            decision: ClientAccessDecision::Reject,
        };
        let user = runtime.user_endpoint();
        user.decide_runtime_access(&decision).await.unwrap();
        intents
            .send(act(NodeAct::Status { node: rack.clone() }))
            .unwrap();
        assert_eq!(notice_told(&told).await, "Access rejected");
        let rows = nodes_told(&told).await;
        assert!(
            rows[1].text.contains("Access rejected"),
            "{:?}",
            rows[1].text
        );
        let again = NodeAct::RequestAgain { node: rack.clone() };
        assert_eq!(rows[1].enter, Some(MenuAct::Node(again.clone())));

        intents.send(act(again)).unwrap();
        let notice = notice_told(&told).await;
        let record = record(home.path(), &rack.did).await;
        let second = request_id(&record);
        assert_ne!(second, first);
        assert_eq!(
            notice,
            format!("Access request {second} sent · waiting for acceptance")
        );
        assert_eq!(record.access_state, Some(ClientAccessState::Pending));
        let rows = nodes_told(&told).await;
        assert!(rows[1].text.contains("Waiting for rack-7 to accept"));
        runtime.shutdown().await;
    }

    fn closed_graphql() -> String {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        format!("http://127.0.0.1:{port}/api/v0/graphql")
    }

    #[nuclei::test]
    async fn rename_saves_the_label_this_terminal_shows() {
        use gents_shell::source::{FormError, FormValues};
        let (home, studio) = cli_home().await;
        let approved = Some(ClientAccessState::Approved);
        let graphql = closed_graphql();
        save(
            home.path(),
            saved_node("did:key:rack", "rack-7", &graphql, approved),
        )
        .await;
        let (intents, told, _run) = lost_source(home.path(), &studio, &studio).await;
        let form = FormRef::RenameNode("did:key:rack".to_string());

        let opening = 1;
        intents
            .send(Intent::OpenForm {
                form: form.clone(),
                opening,
            })
            .unwrap();
        let update = super::tests::told(&told).await;
        let Update::Form {
            result: Ok(shown), ..
        } = &update
        else {
            panic!("{update:?}");
        };
        assert_eq!(shown.form, form);
        assert_eq!(shown.title, "Rename node");
        assert_eq!(
            shown.note,
            ["The saved label on this terminal; the node's own name does not change."]
        );
        assert_eq!(
            super::super::testing::shown_values(shown),
            [("label", "rack-7")]
        );

        let label = |label: &str| FormValues(super::super::testing::sent(&[("label", label)]));
        let values = label("  lab  ");
        intents
            .send(Intent::SaveForm {
                form: form.clone(),
                opening,
                values,
            })
            .unwrap();
        let renamed = Update::FormSaved {
            form: form.clone(),
            opening,
            result: Ok("Renamed".to_string()),
        };
        assert_eq!(super::tests::told(&told).await, renamed);
        let rows = rows(home.path(), &studio, &studio.did).await.unwrap();
        assert!(rows[1].text.starts_with("   lab "), "{:?}", rows[1].text);

        let values = label("  ");
        intents
            .send(Intent::SaveForm {
                form: form.clone(),
                opening,
                values,
            })
            .unwrap();
        let blank = FormError {
            field: Some("label".to_string()),
            message: "runtime label is required".to_string(),
        };
        let refused = Update::FormSaved {
            form,
            opening,
            result: Err(blank),
        };
        assert_eq!(super::tests::told(&told).await, refused);
    }

    #[nuclei::test(threads = 4)]
    async fn check_says_what_the_node_answers() {
        use gents_protocol::client_access::{ClientAccessDecision, DecideClientAccess};
        let (home, studio) = cli_home().await;
        let approved = Some(ClientAccessState::Approved);
        let graphql = closed_graphql();
        save(
            home.path(),
            saved_node("did:key:gone", "gone", &graphql, approved),
        )
        .await;
        let (intents, told, _run) = lost_source(home.path(), &studio, &studio).await;
        let gone = node("did:key:gone", "gone", false);

        intents.send(act(NodeAct::Check { node: gone })).unwrap();
        let notice = notice_told(&told).await;
        assert!(notice.starts_with("Couldn't check gone: "), "{notice}");
        nodes_told(&told).await;

        let runtime = gents::client_test_support::ServedRuntimeHome::start().await;
        let address = served_at(&runtime, "rack-7").await;
        let (form, opening, values) = (FormRef::AddNode, 1, values(&address));
        intents
            .send(Intent::SaveForm {
                form,
                opening,
                values,
            })
            .unwrap();
        super::tests::told(&told).await;
        let rack = node(runtime.node_did(), "rack-7", false);

        intents
            .send(act(NodeAct::Check { node: rack.clone() }))
            .unwrap();
        assert_eq!(notice_told(&told).await, "rack-7 doesn’t accept this app");
        nodes_told(&told).await;

        let decision = DecideClientAccess {
            node_did: rack.did.clone(),
            request_id: request_id(&record(home.path(), &rack.did).await),
            decision: ClientAccessDecision::Approve,
        };
        let user = runtime.user_endpoint();
        user.decide_runtime_access(&decision).await.unwrap();
        intents.send(act(NodeAct::Check { node: rack })).unwrap();
        assert_eq!(notice_told(&told).await, "Connected to rack-7");
        runtime.shutdown().await;
    }

    #[nuclei::test]
    async fn removing_asks_then_forgets_the_connection() {
        let (home, studio) = cli_home().await;
        let approved = Some(ClientAccessState::Approved);
        let graphql = closed_graphql();
        save(
            home.path(),
            saved_node("did:key:rack", "rack-7", &graphql, approved),
        )
        .await;
        let (intents, told, _run) = lost_source(home.path(), &studio, &studio).await;
        let rack = node("did:key:rack", "rack-7", false);
        let remove = |confirmed| NodeAct::Remove {
            node: rack.clone(),
            confirmed,
        };

        intents.send(act(remove(false))).unwrap();
        let (title, rows) = super::super::testing::question(super::tests::told(&told).await);
        assert_eq!(title, "Remove rack-7?");
        let note = " This removes the saved connection from this terminal. It does not delete \
                    the remote node or change its access grants.";
        assert_eq!(
            rows,
            [
                (note.to_string(), Tone::Label, None),
                (
                    " Remove connection".to_string(),
                    Tone::Plain,
                    Some(MenuAct::Node(remove(true)))
                ),
                (
                    " Keep connection".to_string(),
                    Tone::Plain,
                    Some(MenuAct::Cancel)
                ),
            ]
        );
        assert_eq!(saved(home.path()).await.unwrap().len(), 1);

        let menu = MenuId::Ask;
        let act = MenuAct::Node(remove(true));
        intents.send(Intent::Act { menu, act }).unwrap();
        assert_eq!(notice_told(&told).await, "Connection removed");
        let rows = nodes_told(&told).await;
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert!(saved(home.path()).await.unwrap().is_empty());
    }

    #[nuclei::test]
    async fn removing_the_current_node_returns_to_this_computer() {
        let (home, studio) = cli_home().await;
        let approved = Some(ClientAccessState::Approved);
        let graphql = closed_graphql();
        save(
            home.path(),
            saved_node("did:key:rack", "rack-7", &graphql, approved),
        )
        .await;
        let rack = node("did:key:rack", "rack-7", false);
        let (intents, told, run) = lost_source(home.path(), &studio, &rack).await;

        let act = act(NodeAct::Remove {
            node: rack,
            confirmed: true,
        });
        intents.send(act).unwrap();

        let ended = super::super::tests::within(run).await;
        assert_eq!(ended, Some(studio));
        assert_eq!(notice_told(&told).await, "Connection removed");
        assert!(saved(home.path()).await.unwrap().is_empty());
    }

    #[nuclei::test]
    async fn a_failed_remove_of_the_current_node_stays_on_it() {
        let (home, studio) = cli_home().await;
        let approved = Some(ClientAccessState::Approved);
        let graphql = closed_graphql();
        save(
            home.path(),
            saved_node("did:key:rack", "rack-7", &graphql, approved),
        )
        .await;
        let rack = node("did:key:rack", "rack-7", false);
        let (intents, told, run) = lost_source(home.path(), &studio, &rack).await;
        let paths = gents_service::home_state::cli_identity_paths(home.path()).unwrap();
        let writer = RuntimeDirectory::open(paths.runtime_directory_path()).await;
        let _writer = writer.unwrap();

        let act = act(NodeAct::Remove {
            node: rack,
            confirmed: true,
        });
        intents.send(act).unwrap();

        let notice = notice_told(&told).await;
        assert!(
            notice.starts_with("Couldn’t remove the connection"),
            "{notice}"
        );
        let update = super::tests::told(&told).await;
        assert!(
            matches!(
                update,
                Update::Menu {
                    menu: MenuId::Nodes,
                    ..
                }
            ),
            "{update:?}"
        );
        assert!(!run.is_finished());
    }

    #[nuclei::test]
    async fn drive_says_an_unreachable_remote_is_offline() {
        let (home, studio) = cli_home().await;
        let approved = Some(ClientAccessState::Approved);
        let graphql = closed_graphql();
        save(
            home.path(),
            saved_node("did:key:rack", "rack-7", &graphql, approved),
        )
        .await;
        let first = opening_on(
            studio.clone(),
            &studio,
            Err("off".into()),
            home.path(),
            (None, None),
        );
        let (intents, updates) = driven(first);
        assert_eq!(told(&updates).await, Update::Node(studio.clone()));
        let update = told(&updates).await;
        let Update::Connection(Connection::Lost(why)) = &update else {
            panic!("{update:?}");
        };
        assert!(
            why.starts_with("no runtime: "),
            "this computer keeps its words: {why}"
        );

        let rack = node("did:key:rack", "rack-7", false);
        intents.send(switch(&rack)).unwrap();
        let _next = switched(&updates, &rack, &graphql).await;
        assert_eq!(
            told(&updates).await,
            Update::Connection(Connection::Lost("rack-7 is offline".to_string()))
        );
    }
}
