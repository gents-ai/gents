use std::path::Path;
use std::sync::Arc;

use acp::{DocumentPermission, Identity};
use events::EventName;
use gents_protocol::graphql::escape_graphql_string;
use gents_protocol::schemas::{BuiltInPolicy, HomePolicyIds};

use crate::config_client::ConfigAccess;
use crate::local::backend_protection::BackendProtectionError;
use crate::local::document_acp::{
    node_dir, node_policy_ids, provider_of, recorded_deployment, DocumentAcp, DocumentAcpError,
    VeraConnection,
};
use crate::local::home::{HomeServing, NodeProjection, ServedHome, ServedHomeError};
use crate::local::store_migration::{read_manifest, write_manifest, StoreMigrationError};
use crate::node_extension::Extensions;
use crate::schema::catalog::SchemaError;
use crate::test_support::shared_vera_host::SharedEmbeddedVeraHost;
use crate::test_support::{
    observe_until, relationships, test_edge, NoToolSources, STALL_CEILING, UNREACHED_DEADLINE,
};

const NOTES: &str = "SharedNote";
const NOTES_RESOURCE: &str = "notes";
const NOTES_POLICY: &str = "\
name: sharedNotes
resources:
  - name: notes
    permissions:
      - name: read
        expr: writer + reader
      - name: update
        expr: writer
      - name: delete
        expr: writer
    relations:
      - name: writer
        types:
          - actor
      - name: reader
        types:
          - actor
";
const READ_NOTES: &str = "query { SharedNote { _docID title } }";
const CREATE_NOTE: &str =
    "mutation($title: String) { create_SharedNote(input: {title: $title}) { _docID } }";
const UPDATE_NOTE: &str = "mutation($note: [ID!], $title: String) { \
     update_SharedNote(docID: $note, input: {title: $title}) { _docID } }";

fn serving(document_acp: DocumentAcp, connection: VeraConnection) -> HomeServing {
    HomeServing {
        durability: storage::backends::DurabilityMode::Eventual,
        edge: Some(test_edge()),
        // The scenario does not exercise `STORE_RELEASE_WAIT` (`tla/WallClockBound.tla`).
        release_wait: UNREACHED_DEADLINE,
        document_acp,
        connection,
        ..HomeServing::default()
    }
}

async fn open(
    path: &Path,
    document_acp: DocumentAcp,
    connection: VeraConnection,
) -> Result<ServedHome, ServedHomeError> {
    ServedHome::open_at(
        path.to_owned(),
        serving(document_acp, connection),
        NodeProjection {
            tool_policy: Arc::new(NoToolSources),
            plugins: Vec::new(),
            composition: Extensions::none(),
        },
    )
    .await
}

async fn close(home: ServedHome) -> anyhow::Result<()> {
    home.node.shutdown().await?;
    Ok(())
}

/// Wait until the light client of `node` decides `actor`'s `permission` on
/// `note` as `expected`.
async fn decides(
    node: &defra_node::Node,
    policy: &str,
    actor: &identity::Did,
    permission: DocumentPermission,
    note: &str,
    expected: bool,
) {
    let mut heights = node.subscribe(&[EventName::AcpHeightAdvanced]);
    let acp = node.document_acp();
    let identity = Identity::Authenticated(actor.clone());
    observe_until(
        STALL_CEILING,
        async || {
            heights.recv().await.expect("ACP subscription closed");
        },
        async || match acp
            .check_doc_access(&identity, permission, policy, NOTES_RESOURCE, note)
            .await
        {
            Ok(decided) if decided == expected => Ok(()),
            Ok(decided) => Err(format!("decided {decided}")),
            Err(error) => Err(format!("undecided: {error}")),
        },
    )
    .await
    .unwrap_or_else(|last| {
        panic!("{actor} {permission:?} on {note}: expected {expected}, last {last}")
    });
}

struct Client {
    home: ServedHome,
    actor: identity::Did,
    directory: tempfile::TempDir,
}

impl Client {
    async fn create(host: &SharedEmbeddedVeraHost) -> anyhow::Result<Self> {
        let directory = tempfile::tempdir()?;
        let home = open(directory.path(), DocumentAcp::Vera, host.client()).await?;
        Ok(Self {
            actor: identity::Did::new(home.did())?,
            home,
            directory,
        })
    }

    fn node(&self) -> &Arc<defra_node::Node> {
        &self.home.node
    }

    fn access(&self) -> anyhow::Result<ConfigAccess> {
        Ok(ConfigAccess::local_as_served_node(self.node())?)
    }

    async fn notes(&self, access: &ConfigAccess) -> anyhow::Result<serde_json::Value> {
        Ok(access.execute(READ_NOTES).await?["data"][NOTES].clone())
    }
}

fn refusal(opened: Result<ServedHome, ServedHomeError>) -> ServedHomeError {
    match opened {
        Ok(home) => panic!("{} opened", home.did()),
        Err(error) => error,
    }
}

fn nothing_was_created(home: &Path) {
    for kept in ["store-custody.json", "store.key", "owner.key"] {
        assert!(!home.join(kept).exists(), "{kept} was created");
    }
    assert!(std::fs::read_dir(home.join("data"))
        .unwrap()
        .next()
        .is_none());
}

#[nuclei::test]
async fn a_home_decides_access_on_the_embedded_vera_home_another_node_hosts() -> anyhow::Result<()>
{
    let host = SharedEmbeddedVeraHost::start().await?;
    let a = Client::create(&host).await?;

    let household = HomePolicyIds::embedded_vera().id(BuiltInPolicy::Household);
    assert_eq!(provider_of(a.node()), DocumentAcp::Vera);
    assert!(a.node().embedded_vera().is_none());
    assert!(!node_dir(a.home.data_path()).exists());
    assert_eq!(
        node_policy_ids(a.node()).id(BuiltInPolicy::Household),
        household
    );
    assert_eq!(
        recorded_deployment(a.home.data_path())?.map(|record| record.connection),
        Some(host.client())
    );
    for node in [a.node(), host.node()] {
        let provider = node.vera_acp().expect("a Vera provider");
        assert!(provider.get_policy(household).await?.is_some());
    }

    let access = a.access()?;
    let policy = access.add_document_policy(NOTES_POLICY).await?;
    assert!(host
        .node()
        .vera_acp()
        .expect("a Vera provider")
        .get_policy(&policy)
        .await?
        .is_some());
    access
        .add_collection(&format!(
            "type {NOTES} @branchable @policy(id: \"{}\", resource: \"{NOTES_RESOURCE}\") \
             {{ title: String }}",
            escape_graphql_string(&policy)
        ))
        .await?;
    let note = crate::graphql::created_doc_id(
        &access
            .write_with_variables(
                "test.shared_vera.note_create",
                CREATE_NOTE,
                &serde_json::json!({"title": "from A"}),
            )
            .await?,
        NOTES,
    )?;
    let runtime = a.home.node_identity.as_ref();
    let agent = crate::identity::resolve_agent_identity(
        runtime,
        &crate::identity::provision_agent_identity(runtime)?,
    )?;
    let other = identity::Did::new(agent.did())?;
    crate::identity::GrantSet::AgentBaseline
        .grant(&access, &other)
        .await?;
    let as_other =
        ConfigAccess::local_managed_agent(a.node().clone(), other.clone(), agent.as_ref())?;
    let update = |title: &str| serde_json::json!({"note": [note], "title": title});

    for node in [a.node(), host.node()] {
        decides(
            node,
            &policy,
            &a.actor,
            DocumentPermission::Update,
            &note,
            true,
        )
        .await;
        decides(
            node,
            &policy,
            &other,
            DocumentPermission::Read,
            &note,
            false,
        )
        .await;
    }
    assert_eq!(a.notes(&as_other).await?, serde_json::json!([]));

    relationships::actor_in_txn(&access, NOTES, &note, "reader", &other, false).await?;
    for node in [a.node(), host.node()] {
        decides(node, &policy, &other, DocumentPermission::Read, &note, true).await;
        decides(
            node,
            &policy,
            &other,
            DocumentPermission::Update,
            &note,
            false,
        )
        .await;
    }
    assert_eq!(
        a.notes(&as_other).await?,
        serde_json::json!([{"_docID": note, "title": "from A"}])
    );
    let refused = as_other
        .write_with_variables(
            "test.shared_vera.note_update",
            UPDATE_NOTE,
            &update("refused"),
        )
        .await
        .expect_err("a reader updated the note");
    assert!(refused.is_missing_or_denied_write(), "{refused:?}");
    assert_eq!(
        a.notes(&access).await?,
        serde_json::json!([{"_docID": note, "title": "from A"}])
    );

    relationships::actor_in_txn(&access, NOTES, &note, "writer", &other, false).await?;
    for node in [a.node(), host.node()] {
        decides(
            node,
            &policy,
            &other,
            DocumentPermission::Update,
            &note,
            true,
        )
        .await;
    }
    as_other
        .write_with_variables(
            "test.shared_vera.note_update",
            UPDATE_NOTE,
            &update("from the writer"),
        )
        .await?;
    assert_eq!(
        a.notes(&access).await?,
        serde_json::json!([{"_docID": note, "title": "from the writer"}])
    );

    drop((as_other, access));
    let Client {
        home, directory, ..
    } = a;
    close(home).await?;
    let reopened = open(
        directory.path(),
        DocumentAcp::Vera,
        VeraConnection::default(),
    )
    .await?;
    assert_eq!(provider_of(&reopened.node), DocumentAcp::Vera);
    assert_eq!(
        recorded_deployment(reopened.data_path())?.map(|record| record.connection),
        Some(host.client())
    );
    decides(
        &reopened.node,
        &policy,
        &other,
        DocumentPermission::Update,
        &note,
        true,
    )
    .await;
    assert_eq!(
        ConfigAccess::local_as_served_node(&reopened.node)?
            .execute(READ_NOTES)
            .await?["data"][NOTES],
        serde_json::json!([{"_docID": note, "title": "from the writer"}])
    );

    close(reopened).await?;
    host.shutdown().await?;
    Ok(())
}

#[nuclei::test]
async fn a_refused_client_connection_creates_nothing_of_the_home() -> anyhow::Result<()> {
    let host = SharedEmbeddedVeraHost::start().await?;
    let directory = tempfile::tempdir()?;
    let home = directory.path();
    let VeraConnection::Client {
        rpc_url,
        deployment,
        home: trust,
    } = host.client()
    else {
        unreachable!()
    };
    let client =
        |rpc_url: &str, deployment: u64, trust: &super::VeraHomeTrust| VeraConnection::Client {
            rpc_url: rpc_url.to_owned(),
            deployment,
            home: trust.clone(),
        };

    let other_chain = client(&rpc_url, deployment + 1, &trust);
    other_chain.validate()?;
    assert!(matches!(
        refusal(open(home, DocumentAcp::Vera, other_chain).await),
        ServedHomeError::Protection(BackendProtectionError::DocumentAcp(
            DocumentAcpError::ExternalEndpointUnavailable { .. }
        ))
    ));
    nothing_was_created(home);

    let mut other_committee = trust.clone();
    other_committee.activation_commitment[0] ^= 1;
    assert!(matches!(
        refusal(
            open(
                home,
                DocumentAcp::Vera,
                client(&rpc_url, deployment, &other_committee)
            )
            .await
        ),
        ServedHomeError::Protection(BackendProtectionError::DocumentAcp(
            DocumentAcpError::InvalidHomeTrust {
                what: "committee schedule",
                ..
            }
        ))
    ));
    nothing_was_created(home);

    assert!(matches!(
        refusal(
            open(
                home,
                DocumentAcp::Vera,
                client(&format!("{rpc_url}/"), deployment, &trust)
            )
            .await
        ),
        ServedHomeError::Protection(BackendProtectionError::DocumentAcp(
            DocumentAcpError::InvalidRpcUrl { .. }
        ))
    ));
    nothing_was_created(home);

    assert!(matches!(
        refusal(open(home, DocumentAcp::Local, host.client()).await),
        ServedHomeError::Protection(BackendProtectionError::DocumentAcp(
            DocumentAcpError::ShareRequiresVera
        ))
    ));
    nothing_was_created(home);

    let corrected = open(home, DocumentAcp::Vera, host.client()).await?;
    assert_eq!(provider_of(&corrected.node), DocumentAcp::Vera);
    assert_eq!(
        recorded_deployment(corrected.data_path())?.map(|record| record.connection),
        Some(host.client())
    );
    close(corrected).await?;
    host.shutdown().await?;
    Ok(())
}

#[nuclei::test]
async fn an_existing_client_home_opens_only_as_its_store_records() -> anyhow::Result<()> {
    let host = SharedEmbeddedVeraHost::start().await?;
    let Client {
        home, directory, ..
    } = Client::create(&host).await?;
    let data = home.data_path().to_owned();
    close(home).await?;

    assert!(matches!(
        refusal(
            open(
                directory.path(),
                DocumentAcp::Local,
                VeraConnection::default()
            )
            .await
        ),
        ServedHomeError::Protection(BackendProtectionError::DocumentAcp(
            DocumentAcpError::Switch {
                recorded: DocumentAcp::Vera,
                requested: DocumentAcp::Local,
            }
        ))
    ));
    close(
        open(
            directory.path(),
            DocumentAcp::Vera,
            VeraConnection::default(),
        )
        .await?,
    )
    .await?;

    let mut manifest = read_manifest(&data)?.expect("the home's manifest");
    assert_eq!(manifest.document_acp, DocumentAcp::Vera);
    manifest.document_acp = DocumentAcp::Local;
    write_manifest(&data, &manifest)?;
    for requested in [DocumentAcp::Vera, DocumentAcp::Local] {
        assert!(matches!(
            refusal(open(directory.path(), requested, VeraConnection::default()).await),
            ServedHomeError::Deployment(StoreMigrationError::UnsupportedDeployment { .. })
        ));
    }
    assert_eq!(
        recorded_deployment(&data)?.map(|record| record.connection),
        Some(host.client())
    );

    host.shutdown().await?;
    Ok(())
}

/// External premise: DefraDB registers a branchable collection under a
/// policy as one object of the ledger, owned by the identity that first
/// defines it, and refuses another identity that defines the same collection
/// (`db::collection::acp::collection_to_register`). A home defines its
/// built-in collections as its Node, and the built-in transport collections
/// are branchable under the Household policy, so one embedded Vera home
/// carries the built-in collections of one Node, whoever owns the homes.
#[nuclei::test]
async fn a_second_home_is_refused_the_built_in_collections_the_first_owns() -> anyhow::Result<()> {
    let host = SharedEmbeddedVeraHost::start().await?;
    let a = Client::create(&host).await?;

    let same_owner = tempfile::tempdir()?;
    std::fs::copy(
        a.directory.path().join("owner.key"),
        same_owner.path().join("owner.key"),
    )?;
    let other_owner = tempfile::tempdir()?;
    for second in [&same_owner, &other_owner] {
        let refused = refusal(open(second.path(), DocumentAcp::Vera, host.client()).await);
        assert!(
            SchemaError::in_chain(&refused).is_some_and(SchemaError::owned_by_another_identity),
            "{refused:?}"
        );
        assert_eq!(recorded_deployment(&second.path().join("data"))?, None);
    }
    assert_eq!(
        std::fs::read(a.directory.path().join("owner.key"))?,
        std::fs::read(same_owner.path().join("owner.key"))?
    );

    let household = HomePolicyIds::embedded_vera().id(BuiltInPolicy::Household);
    let provider = a.node().vera_acp().expect("a Vera home");
    assert!(provider.get_policy(household).await?.is_some());
    close(a.home).await?;
    host.shutdown().await?;
    Ok(())
}
