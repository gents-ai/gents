use std::path::Path;

use gents_protocol::client_access::ClientAccessState;
use gents_protocol::runtime_connection::RuntimeConnection;
use gents_shell::sample::Tone;
use gents_shell::source::{FormRef, MenuAct, MenuRow, NodeAct, NodeRef};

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
        let waiting = format!("Waiting for {} to accept", node.name);
        let (word, enter) = match record.access_state {
            Some(ClientAccessState::Approved) => ("Remote", None),
            Some(ClientAccessState::Pending) | None => (waiting.as_str(), Some(status(&node))),
            Some(ClientAccessState::Rejected) => ("Access rejected", Some(again(&node))),
            Some(ClientAccessState::Revoked) => ("Access revoked", Some(again(&node))),
        };
        let mut row = row(&node, word, current, enter);
        row.more = more(&node);
        rows.push(row);
    }
    rows.push(MenuRow {
        text: " + Add node".to_string(),
        tone: Tone::Accent,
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
        (_, true) => ('●', Tone::Accent),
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

fn status(node: &NodeRef) -> MenuAct {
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

/// The last 8 characters of `did`, as the desktop shows a node's; a shorter DID, or one whose
/// cut would split a character, shows whole.
pub(super) fn short(did: &str) -> &str {
    did.get(did.len().saturating_sub(8)..).unwrap_or(did)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use gents_store::client_journal::paths::DesktopPaths;
    use gents_store::client_journal::principal_identity::PrincipalIdentity;
    use gents_store::client_journal::runtime_directory::RuntimeDirectory;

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
                    Tone::Accent
                ),
                (&*line(' ', "rack-7", "Remote", &rack.did), Tone::Plain),
                (
                    &*line(
                        '○',
                        "lab-box",
                        "Waiting for lab-box to accept",
                        "did:key:lab0"
                    ),
                    Tone::Label
                ),
                (
                    &*line(
                        '○',
                        "lab-two",
                        "Waiting for lab-two to accept",
                        "did:key:lab1"
                    ),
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
                (" + Add node", Tone::Accent),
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
            Some(MenuAct::Node(NodeAct::Status { node: lab }))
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
                (&*line('●', "rack-7", "Remote", &rack.did), Tone::Accent),
            ]
        );
        assert_eq!(short("did:k"), "did:k");
    }

    #[tokio::test]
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
}
