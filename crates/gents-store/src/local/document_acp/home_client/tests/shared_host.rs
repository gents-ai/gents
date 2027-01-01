use std::path::Path;
use std::sync::Arc;

use acp::{DocumentPermission, Identity};
use events::EventName;
use gents_protocol::graphql::escape_graphql_string;
use gents_protocol::schemas::{
    is_replicated_protocol_collection, BuiltInPolicy, HomePolicyIds, IDENTITY_POLICY_BINDINGS,
    NETWORK_NAME,
};

use crate::config_client::user_write::UserWriteRefusal;
use crate::config_client::{
    prepare_pack_evidence, ClientSigningCapability, ConfigAccess, ConfigClientError,
    GraphqlEndpoint, PackApprovalScope, PackEvidenceError, PackMutation,
};
use crate::identity::{KeyIdentity, NodeIdentity};
use crate::local::backend_protection::{BackendProtectionError, FreshBackendStore};
use crate::local::document_acp::{
    ensure_enrollment, node_delegation_audience, node_dir, node_policy_ids, node_publication,
    provider_of, recorded_deployment, status_reports, DocumentAcp, DocumentAcpError,
    EnrollmentRequest, Publication, SharedEmbeddedVeraHost, VeraConnection,
};
use crate::local::home::{
    adopt_home_owner_key, home_owner_key_file, lock_store, HomeServing, NodeProjection, ServedHome,
    ServedHomeError,
};
use crate::local::store_key::StoreKey;
use crate::local::store_migration::{read_manifest, write_manifest, StoreMigrationError};
use crate::node_extension::Extensions;
use crate::schema::catalog::{ensure, BaselineCollection, Catalog, SchemaError};
use crate::test_support::doubles::UnusedPackApprover;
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

const CREATE_NETWORK: &str = "mutation($network: String, $admin: String) { \
     create_Network(input: {network_id: $network, admin_did: $admin}) { _docID } }";
const READ_NETWORKS: &str = "query { Network { _docID network_id } }";

fn notes_sdl(policy: &str) -> String {
    format!(
        "type {NOTES} @branchable @policy(id: \"{}\", resource: \"{NOTES_RESOURCE}\") \
         {{ title: String }}",
        escape_graphql_string(policy)
    )
}

/// The key of the owner the home at `home` was created under.
async fn owner_key(home: &Path) -> anyhow::Result<ClientSigningCapability> {
    let path = home_owner_key_file(home);
    Ok(
        nuclei::task::spawn_blocking(move || KeyIdentity::load_existing(path, None))
            .await?
            .client_signing_capability()?,
    )
}

/// Who holds, on the ledger `node` reads, the collection object of each
/// branchable built-in collection of its home.
async fn built_in_holders(
    node: &defra_node::Node,
) -> anyhow::Result<Vec<(&'static str, Option<identity::Did>)>> {
    let household = node_policy_ids(node).id(BuiltInPolicy::Household);
    let acp = node.document_acp();
    let mut holders = Vec::new();
    for (name, resource) in IDENTITY_POLICY_BINDINGS {
        if !is_replicated_protocol_collection(name) {
            continue;
        }
        let collection = node
            .get_collection(name)?
            .unwrap_or_else(|| panic!("{name} is not installed"));
        holders.push((
            *name,
            acp.get_doc_owner(household, resource, &collection.collection_id)
                .await?,
        ));
    }
    Ok(holders)
}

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
        Self::create_in(host, tempfile::tempdir()?).await
    }

    /// A home created in `directory`, under the owner key it holds if it
    /// holds one.
    async fn create_in(
        host: &SharedEmbeddedVeraHost,
        directory: tempfile::TempDir,
    ) -> anyhow::Result<Self> {
        let home = open(directory.path(), DocumentAcp::Vera, host.client()).await?;
        Ok(Self {
            actor: identity::Did::new(home.did())?,
            home,
            directory,
        })
    }

    async fn owner_key(&self) -> anyhow::Result<ClientSigningCapability> {
        owner_key(self.directory.path()).await
    }

    /// What a client that holds `key` reaches this home's endpoint with.
    fn client(&self, key: &ClientSigningCapability) -> anyhow::Result<ConfigAccess> {
        Ok(ConfigAccess::Graphql(
            GraphqlEndpoint::as_principal(self.home.graphql_endpoint(), key.did())
                .with_client_signing_capability(key.clone())?
                .with_reported_delegation_audience(status_reports(
                    DocumentAcp::Vera,
                    node_delegation_audience(self.node()),
                ))?,
        ))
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
    let host = SharedEmbeddedVeraHost::start(test_edge()).await?;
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
    access.add_collection(&notes_sdl(&policy)).await?;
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
    let host = SharedEmbeddedVeraHost::start(test_edge()).await?;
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
    let host = SharedEmbeddedVeraHost::start(test_edge()).await?;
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
    let reopened = open(
        directory.path(),
        DocumentAcp::Vera,
        VeraConnection::default(),
    )
    .await?;
    let undefined = BaselineCollection {
        name: "UndefinedAtCreation",
        sdl: "type UndefinedAtCreation { title: String }",
        expected_version: None,
        expected_collection_id: None,
    };
    let refused = ensure(
        &reopened.node,
        &Catalog {
            baseline: &[undefined],
            ordinary_indexes: &[],
        },
    )
    .await
    .expect_err("a reopened client home defined a collection");
    assert!(
        matches!(refused, SchemaError::OwnerDelegationRequired),
        "{refused:?}"
    );
    assert!(reopened.node.get_collection(undefined.name)?.is_none());
    close(reopened).await?;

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

/// Wait until the light client of `node` holds `policy`.
async fn holds_policy(node: &defra_node::Node, policy: &str) {
    let mut heights = node.subscribe(&[EventName::AcpHeightAdvanced]);
    let provider = node.vera_acp().expect("a Vera provider");
    observe_until(
        STALL_CEILING,
        async || {
            heights.recv().await.expect("ACP subscription closed");
        },
        async || match provider.get_policy(policy).await {
            Ok(Some(_)) => Ok(()),
            Ok(None) => Err("absent".to_owned()),
            Err(error) => Err(error.to_string()),
        },
    )
    .await
    .unwrap_or_else(|last| panic!("policy {policy}: {last}"));
}

/// The homes of one owner on one embedded Vera home
/// (`DocumentAcpChoice.the_client_homes_of_one_owner_share_a_ledger`). The
/// homes replicate nothing to each other here: what they share is the ledger
/// that decides access, so an actor of one home acts on a document of the
/// other through the home that holds it, as a client under its own key.
#[nuclei::test]
async fn the_homes_of_one_owner_share_the_embedded_vera_home_another_node_hosts(
) -> anyhow::Result<()> {
    let host = SharedEmbeddedVeraHost::start(test_edge()).await?;
    let a = Client::create(&host).await?;
    let directory = tempfile::tempdir()?;
    let (from, to) = (
        home_owner_key_file(a.directory.path()),
        directory.path().to_path_buf(),
    );
    assert!(nuclei::task::spawn_blocking(move || adopt_home_owner_key(&from, &to)).await?);
    let b = Client::create_in(&host, directory).await?;

    let household = HomePolicyIds::embedded_vera().id(BuiltInPolicy::Household);
    let owner = a.owner_key().await?;
    let owner_did = identity::Did::new(owner.did())?;
    assert_eq!(b.owner_key().await?.did(), owner.did());
    assert_ne!(a.actor, b.actor);
    for node in [&a.actor, &b.actor] {
        assert_ne!(node, &owner_did);
    }
    for home in [&a, &b] {
        let holders = built_in_holders(home.node()).await?;
        assert!(!holders.is_empty());
        for (collection, holder) in holders {
            assert_eq!(holder.as_ref(), Some(&owner_did), "{collection}");
        }
    }
    for home in [&a, &b] {
        assert_eq!(provider_of(home.node()), DocumentAcp::Vera);
        assert!(home.node().embedded_vera().is_none());
        assert_eq!(
            node_policy_ids(home.node()).id(BuiltInPolicy::Household),
            household
        );
        assert_eq!(
            recorded_deployment(home.home.data_path())?.map(|record| record.connection),
            Some(host.client())
        );
        assert!(home
            .node()
            .vera_acp()
            .expect("a Vera provider")
            .get_policy(household)
            .await?
            .is_some());
    }

    let policy = a.client(&owner)?.add_document_policy(NOTES_POLICY).await?;
    for home in [&a, &b] {
        holds_policy(home.node(), &policy).await;
        home.client(&owner)?
            .add_collection(&notes_sdl(&policy))
            .await?;
    }

    let at_a = a.access()?;
    let note = crate::graphql::created_doc_id(
        &at_a
            .write_with_variables(
                "test.shared_vera.note_create",
                CREATE_NOTE,
                &serde_json::json!({"title": "from A"}),
            )
            .await?,
        NOTES,
    )?;
    crate::identity::GrantSet::AgentBaseline
        .grant(&at_a, &b.actor)
        .await?;
    let b_at_a = a.client(&b.home.node_identity.client_signing_capability()?)?;
    let update = |title: &str| serde_json::json!({"note": [note], "title": title});
    let ledgers = [a.node(), b.node(), host.node()];

    for node in ledgers {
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
            &b.actor,
            DocumentPermission::Read,
            &note,
            false,
        )
        .await;
    }
    assert_eq!(a.notes(&b_at_a).await?, serde_json::json!([]));

    relationships::actor_in_txn(&at_a, NOTES, &note, "reader", &b.actor, false).await?;
    for node in ledgers {
        decides(
            node,
            &policy,
            &b.actor,
            DocumentPermission::Read,
            &note,
            true,
        )
        .await;
        decides(
            node,
            &policy,
            &b.actor,
            DocumentPermission::Update,
            &note,
            false,
        )
        .await;
    }
    assert_eq!(
        a.notes(&b_at_a).await?,
        serde_json::json!([{"_docID": note, "title": "from A"}])
    );
    let refused = b_at_a
        .write_with_variables(
            "test.shared_vera.note_update",
            UPDATE_NOTE,
            &update("refused"),
        )
        .await
        .expect_err("a reader updated the note");
    assert!(refused.is_missing_or_denied_write(), "{refused:?}");
    assert_eq!(
        a.notes(&at_a).await?,
        serde_json::json!([{"_docID": note, "title": "from A"}])
    );

    relationships::actor_in_txn(&at_a, NOTES, &note, "writer", &b.actor, false).await?;
    for node in ledgers {
        decides(
            node,
            &policy,
            &b.actor,
            DocumentPermission::Update,
            &note,
            true,
        )
        .await;
    }
    b_at_a
        .write_with_variables(
            "test.shared_vera.note_update",
            UPDATE_NOTE,
            &update("from B"),
        )
        .await?;
    assert_eq!(
        a.notes(&at_a).await?,
        serde_json::json!([{"_docID": note, "title": "from B"}])
    );

    let at_b = b.access()?;
    let own = crate::graphql::created_doc_id(
        &at_b
            .write_with_variables(
                "test.shared_vera.note_create",
                CREATE_NOTE,
                &serde_json::json!({"title": "in B"}),
            )
            .await?,
        NOTES,
    )?;
    assert_ne!(own, note);
    for node in ledgers {
        decides(
            node,
            &policy,
            &b.actor,
            DocumentPermission::Update,
            &own,
            true,
        )
        .await;
        decides(
            node,
            &policy,
            &a.actor,
            DocumentPermission::Read,
            &own,
            false,
        )
        .await;
    }
    assert_eq!(
        b.notes(&at_b).await?,
        serde_json::json!([{"_docID": own, "title": "in B"}])
    );

    crate::identity::GrantSet::AgentBaseline
        .grant(&at_b, &a.actor)
        .await?;
    let a_at_b = b.client(&a.home.node_identity.client_signing_capability()?)?;
    for (home, as_node, as_other_node) in [(&a, &at_a, &b_at_a), (&b, &at_b, &a_at_b)] {
        let name = home.actor.as_str();
        let network = crate::graphql::created_doc_id(
            &as_node
                .write_with_variables(
                    "test.shared_vera.network_create",
                    CREATE_NETWORK,
                    &serde_json::json!({"network": name, "admin": name}),
                )
                .await?,
            NETWORK_NAME,
        )?;
        assert_eq!(
            as_node.execute(READ_NETWORKS).await?["data"][NETWORK_NAME],
            serde_json::json!([{"_docID": network, "network_id": name}])
        );
        assert_eq!(
            as_other_node.execute(READ_NETWORKS).await?["data"][NETWORK_NAME],
            serde_json::json!([])
        );
    }

    drop((at_a, at_b, b_at_a, a_at_b));
    let (a_actor, b_actor) = (a.actor.clone(), b.actor.clone());
    let mut reopened = Vec::new();
    for (client, kept) in [(a, (&note, "from B")), (b, (&own, "in B"))] {
        let Client {
            home, directory, ..
        } = client;
        close(home).await?;
        reopened.push((directory, kept));
    }
    for (directory, (kept, title)) in &reopened {
        let owner_key = home_owner_key_file(directory.path());
        nuclei::fs::remove_file(&owner_key).await?;
        let home = open(
            directory.path(),
            DocumentAcp::Vera,
            VeraConnection::default(),
        )
        .await?;
        assert_eq!(provider_of(&home.node), DocumentAcp::Vera);
        assert_eq!(
            recorded_deployment(home.data_path())?.map(|record| record.connection),
            Some(host.client())
        );
        assert!(!nuclei::fs::try_exists(&owner_key).await?);
        crate::schema::ensure_runtime_schemas(&home.node).await?;
        for (collection, holder) in built_in_holders(&home.node).await? {
            assert_eq!(holder.as_ref(), Some(&owner_did), "{collection}");
        }
        decides(
            &home.node,
            &policy,
            &b_actor,
            DocumentPermission::Update,
            &note,
            true,
        )
        .await;
        decides(
            &home.node,
            &policy,
            &a_actor,
            DocumentPermission::Read,
            &own,
            false,
        )
        .await;
        assert_eq!(
            ConfigAccess::local_as_served_node(&home.node)?
                .execute(READ_NOTES)
                .await?["data"][NOTES],
            serde_json::json!([{"_docID": kept, "title": title}])
        );
        close(home).await?;
    }
    host.shutdown().await?;
    Ok(())
}

/// External premise: DefraDB registers a branchable collection under a
/// policy as one object of the ledger, held by the identity that first
/// defines it, and refuses another identity that defines the same collection
/// (`db::collection::acp::collection_to_register`). A client home defines
/// its built-in collections as its owner
/// (`DocumentAcpChoice.a_client_home_of_another_owner_is_refused`).
#[nuclei::test]
async fn a_second_home_with_a_different_owner_is_refused_the_built_in_collections_the_first_owns(
) -> anyhow::Result<()> {
    let host = SharedEmbeddedVeraHost::start(test_edge()).await?;
    let a = Client::create(&host).await?;

    let other_owner = tempfile::tempdir()?;
    let refused = refusal(open(other_owner.path(), DocumentAcp::Vera, host.client()).await);
    assert!(
        SchemaError::in_chain(&refused).is_some_and(SchemaError::owned_by_another_identity),
        "{refused:?}"
    );
    assert_eq!(recorded_deployment(&other_owner.path().join("data"))?, None);
    let owner = a.owner_key().await?;
    assert_ne!(owner_key(other_owner.path()).await?.did(), owner.did());

    let household = HomePolicyIds::embedded_vera().id(BuiltInPolicy::Household);
    let provider = a.node().vera_acp().expect("a Vera home");
    assert!(provider.get_policy(household).await?.is_some());
    crate::schema::ensure_runtime_schemas(a.node()).await?;
    let owner_did = identity::Did::new(owner.did())?;
    for (collection, holder) in built_in_holders(a.node()).await? {
        assert_eq!(holder.as_ref(), Some(&owner_did), "{collection}");
    }
    close(a.home).await?;
    host.shutdown().await?;
    Ok(())
}

/// A client home is created only by a caller that holds the key of the owner
/// it names (`DocumentAcpChoice.builtInDefiner`): without it nothing of the
/// store is started.
#[nuclei::test]
async fn a_client_home_is_created_only_with_its_owners_key() -> anyhow::Result<()> {
    let host = SharedEmbeddedVeraHost::start(test_edge()).await?;
    let owner = identity::Did::new(KeyIdentity::generate()?.did())?;
    let another = KeyIdentity::generate()?.client_signing_capability()?;
    for account_key in [None, Some(another)] {
        let directory = tempfile::tempdir()?;
        let data = directory.path().join("data");
        nuclei::fs::create_dir_all(&data).await?;
        let (home, locked) = (directory.path().to_owned(), data.clone());
        let lock = nuclei::task::spawn_blocking(move || lock_store(&home, &locked)).await?;
        let node: Arc<dyn NodeIdentity> = Arc::new(KeyIdentity::generate()?);
        let refused = FreshBackendStore::observe(&data, &lock)
            .await?
            .initialize_with_connection(
                &StoreKey::from_host(&[7; 32])?,
                &node,
                &owner,
                DocumentAcp::Vera,
                &host.client(),
                account_key,
            )
            .await
            .expect_err("a client home was created without its owner's key");
        assert!(
            matches!(refused, BackendProtectionError::OwnerKeyRequired),
            "{refused:?}"
        );
        assert!(nuclei::fs::read_dir(&data)
            .await?
            .next_entry()
            .await?
            .is_none());
    }
    host.shutdown().await?;
    Ok(())
}

/// The create `key` signed for `scope`, made as its User in the verified pack
/// transaction of `access`.
async fn create_as_pack(
    access: &ConfigAccess,
    key: &ClientSigningCapability,
    scope: &PackApprovalScope,
    create: &PackMutation,
) -> Result<serde_json::Value, PackEvidenceError> {
    let evidence = prepare_pack_evidence(access, key, scope, create).await?;
    access
        .transact_verified_pack_with_approver(
            "test.shared_vera.verified_pack_create",
            scope.clone(),
            Arc::new(UnusedPackApprover),
            |txn| {
                let evidence = evidence.clone();
                Box::pin(async move { txn.apply(scope, create, evidence).await })
            },
        )
        .await
        .map_err(|failed| failed.error)
}

/// A User write a verified pack transaction makes in the runtime's own
/// process on a Vera home is forwarded under the delegation the User's key
/// mints at the client endpoint its writes travel through, and is refused
/// when that endpoint is absent or holds no delegation audience
/// (`Identity.UserDelegation.admit`).
#[nuclei::test]
async fn a_verified_pack_write_carries_the_delegation_its_client_endpoint_mints(
) -> anyhow::Result<()> {
    let host = SharedEmbeddedVeraHost::start(test_edge()).await?;
    let a = Client::create(&host).await?;
    let owner = a.owner_key().await?;
    let owner_did = identity::Did::new(owner.did())?;
    let scope = PackApprovalScope {
        node_did: a.home.did().to_owned(),
        pack_digests: vec!["sha256:fixture".into()],
        nonce: "session".into(),
    };
    let create = PackMutation::Create {
        collection: "Node".into(),
        input: serde_json::json!({"node_did": a.home.did(), "enabled": true}),
    };
    let embedded = || ConfigAccess::local_as(a.node().clone(), owner_did.clone());
    let endpoint = || {
        GraphqlEndpoint::as_principal(a.home.graphql_endpoint(), owner.did())
            .with_client_signing_capability(owner.clone())
    };

    let without_audience = embedded().with_client_signed_writes_through(endpoint()?)?;
    for access in [embedded(), without_audience] {
        let refused = create_as_pack(&access, &owner, &scope, &create)
            .await
            .expect_err("a User write was made on a Vera home without a delegation");
        assert!(
            matches!(
                &refused,
                PackEvidenceError::Config(error) if matches!(
                    **error,
                    ConfigClientError::UserWrite(UserWriteRefusal::DelegationRequired)
                )
            ),
            "{refused:?}"
        );
    }

    let delegating = embedded().with_client_signed_writes_through(
        endpoint()?.with_reported_delegation_audience(status_reports(
            DocumentAcp::Vera,
            node_delegation_audience(a.node()),
        ))?,
    )?;
    let created = create_as_pack(&delegating, &owner, &scope, &create).await?;
    crate::graphql::created_doc_id(&created, "Node")?;

    close(a.home).await?;
    host.shutdown().await?;
    Ok(())
}

const ENROLLMENT_REQUESTS: [EnrollmentRequest; 4] = [
    EnrollmentRequest::Offer,
    EnrollmentRequest::Request,
    EnrollmentRequest::Decision,
    EnrollmentRequest::Pending,
];

/// A client of the embedded home another node hosts publishes as its Node
/// and serves enrollment from its first start and on every later one, while a
/// Vera home on one device alone still refuses both
/// (`Identity.NodePublication.only_a_client_home_is_admitted_by_its_definer`).
#[nuclei::test]
async fn a_client_home_publishes_its_enrollment_root_and_a_solo_vera_home_does_not(
) -> anyhow::Result<()> {
    let host = SharedEmbeddedVeraHost::start(test_edge()).await?;
    let client = Client::create(&host).await?;
    assert_eq!(
        node_publication(client.node()).await?,
        Publication::Proceeds
    );
    for request in ENROLLMENT_REQUESTS {
        ensure_enrollment(client.node(), request).await?;
    }

    let Client {
        home, directory, ..
    } = client;
    close(home).await?;
    let reopened = open(
        directory.path(),
        DocumentAcp::Vera,
        VeraConnection::default(),
    )
    .await?;
    assert_eq!(
        recorded_deployment(reopened.data_path())?.map(|record| record.connection),
        Some(host.client())
    );
    assert_eq!(
        node_publication(&reopened.node).await?,
        Publication::Proceeds
    );
    for request in ENROLLMENT_REQUESTS {
        ensure_enrollment(&reopened.node, request).await?;
    }
    close(reopened).await?;

    let directory = tempfile::tempdir()?;
    let solo = open(
        directory.path(),
        DocumentAcp::Vera,
        VeraConnection::default(),
    )
    .await?;
    assert!(solo.node.embedded_vera().is_some());
    assert_eq!(
        node_publication(&solo.node).await?,
        Publication::AwaitsTransportGrants
    );
    for request in ENROLLMENT_REQUESTS {
        assert!(matches!(
            ensure_enrollment(&solo.node, request).await,
            Err(DocumentAcpError::TransportGrantsAwaitProvider)
        ));
    }
    close(solo).await?;
    host.shutdown().await?;
    Ok(())
}

#[nuclei::test]
async fn a_client_vera_home_resolves_participant_agents_via_verified_permissions(
) -> anyhow::Result<()> {
    use crate::identity::{resolve_level, EnrollmentGrantTuple, EnrollmentLevelError, GrantSet};
    use gents_protocol::operations::p2p::EnrollmentLevel;

    let host = SharedEmbeddedVeraHost::start(test_edge()).await?;
    let client = Client::create(&host).await?;
    let node_did = client.home.did().to_owned();
    let runtime = client.access()?;
    let user = KeyIdentity::generate()?;
    let user_did = identity::Did::new(user.did())?;
    GrantSet::AgentBaseline.grant(&runtime, &user_did).await?;
    let user_access = client.client(&user.client_signing_capability()?)?;

    let node_doc = crate::graphql::created_doc_id(
        &user_access
            .write(
                "test.shared_vera.participant.node",
                &format!(
                    r#"mutation {{ create_Node(input: {{ node_did: "{}" }}) {{ _docID }} }}"#,
                    escape_graphql_string(&node_did)
                ),
            )
            .await?,
        "Node",
    )?;
    user_access
        .add_actor_relationship("Node", &node_doc, "runtime_reader", &client.actor)
        .await?;
    let create_agent = |name: &str, agent_did: &str, admin: bool| {
        let user_access = user_access.clone();
        let node_did = node_did.clone();
        let node_doc = node_doc.clone();
        let name = name.to_owned();
        let agent_did = agent_did.to_owned();
        async move {
            let created = user_access
                .write(
                    "test.shared_vera.participant.agent",
                    &format!(
                        r#"mutation {{ create_Agent(input: {{
                            node_did: "{}",
                            agent_did: "{}",
                            display_name: "{}",
                            enabled: true,
                            provisioned_as_node_admin: {}
                        }}) {{ _docID }} }}"#,
                        escape_graphql_string(&node_did),
                        escape_graphql_string(&agent_did),
                        escape_graphql_string(&name),
                        admin,
                    ),
                )
                .await?;
            let doc = crate::graphql::created_doc_id(&created, "Agent")?;
            user_access
                .add_resource_relationship("Agent", &doc, "parent", "nodes", &node_doc)
                .await?;
            Ok::<_, anyhow::Error>(doc)
        }
    };

    let admin_agent = KeyIdentity::generate()?;
    let clerk_agent = KeyIdentity::generate()?;
    let helper_agent = KeyIdentity::generate()?;
    let admin_doc = create_agent("Engineer", admin_agent.did(), true).await?;
    let clerk_doc = create_agent("Desk clerk", clerk_agent.did(), false).await?;
    let _helper_doc = create_agent("Helper", helper_agent.did(), false).await?;

    let helper_did = identity::Did::new(helper_agent.did())?;
    user_access
        .add_actor_relationship("Agent", &admin_doc, "session_writer", &helper_did)
        .await?;
    let household = node_policy_ids(client.node()).id(BuiltInPolicy::Household);
    let acp = client.node().document_acp();
    let mut heights = client.node().subscribe(&[EventName::AcpHeightAdvanced]);
    observe_until(
        STALL_CEILING,
        async || {
            heights.recv().await.expect("ACP subscription closed");
        },
        async || {
            let owed = client
                .node()
                .owed_acp_count()
                .await
                .map_err(|error| error.to_string())?;
            if owed.total() != 0 {
                return Err(format!("owed ACP changes still unsettled: {owed:?}"));
            }
            match acp
                .check_named_permission(&helper_did, "invoke", household, "agents", &admin_doc)
                .await
            {
                Ok(true) => Ok(()),
                Ok(false) => Err("invoke not yet true".to_owned()),
                Err(error) => Err(format!("undecided: {error}")),
            }
        },
    )
    .await
    .unwrap_or_else(|last| panic!("helper invoke on admin agent did not settle: {last}"));

    let local_approver = ConfigAccess::local_as(client.node().clone(), user_did.clone());

    let expected_clerk = EnrollmentGrantTuple::of_level(&EnrollmentLevel::Participant {
        agents: vec![clerk_doc],
    });
    assert_eq!(
        resolve_level(
            &local_approver,
            &node_did,
            &node_doc,
            &EnrollmentLevel::Participant {
                agents: vec!["Desk clerk".to_owned()],
            },
        )
        .await?,
        expected_clerk
    );

    assert_eq!(
        resolve_level(
            &local_approver,
            &node_did,
            &node_doc,
            &EnrollmentLevel::Participant { agents: Vec::new() },
        )
        .await?,
        expected_clerk
    );

    assert!(matches!(
        resolve_level(
            &local_approver,
            &node_did,
            &node_doc,
            &EnrollmentLevel::Participant {
                agents: vec!["Engineer".to_owned()],
            },
        )
        .await,
        Err(EnrollmentLevelError::AgentAdministers(_))
    ));

    assert!(matches!(
        resolve_level(
            &local_approver,
            &node_did,
            &node_doc,
            &EnrollmentLevel::Participant {
                agents: vec!["Helper".to_owned()],
            },
        )
        .await,
        Err(EnrollmentLevelError::AgentAdministers(_))
    ));

    host.shutdown().await?;
    let after_outage = resolve_level(
        &local_approver,
        &node_did,
        &node_doc,
        &EnrollmentLevel::Participant {
            agents: vec!["Desk clerk".to_owned()],
        },
    )
    .await;
    assert!(
        matches!(after_outage, Err(EnrollmentLevelError::Read(_))),
        "participant resolution must fail closed when Vera is unavailable, got: {after_outage:?}"
    );

    close(client.home).await?;
    Ok(())
}

#[cfg(feature = "p2p")]
#[nuclei::test]
async fn a_client_vera_home_merges_an_incoming_transport_document_from_a_peer() -> anyhow::Result<()>
{
    use crate::test_support::read_when_changed;
    use crate::test_support::transport::{test_p2p_config, TestP2pAdmission};
    use defra_p2p_adapter::P2pDocumentRequest;

    let host = SharedEmbeddedVeraHost::start(test_edge()).await?;
    let dir_a = tempfile::tempdir()?;
    let dir_b = tempfile::tempdir()?;
    let open_p2p = |dir: &Path| {
        let connection = host.client();
        let path = dir.to_path_buf();
        async move {
            let mut config = serving(DocumentAcp::Vera, connection);
            config.configure = Some(Arc::new(|data_path, builder| {
                builder.with_pinc(test_p2p_config(&TestP2pAdmission::default(), data_path))
            }));
            ServedHome::open_at(
                path,
                config,
                NodeProjection {
                    tool_policy: Arc::new(NoToolSources),
                    plugins: Vec::new(),
                    composition: Extensions::none(),
                },
            )
            .await
        }
    };

    let receiver = open_p2p(dir_a.path()).await?;
    assert!(adopt_home_owner_key(
        &home_owner_key_file(dir_a.path()),
        dir_b.path()
    )?);
    let sender = open_p2p(dir_b.path()).await?;

    let receiver_p2p = crate::node_access::operations(&receiver.node)
        .ok_or_else(|| anyhow::anyhow!("receiver has no P2P transport"))?;
    let sender_p2p = crate::node_access::operations(&sender.node)
        .ok_or_else(|| anyhow::anyhow!("sender has no P2P transport"))?;
    let receiver_peer = receiver_p2p.local_peer_id().await?;
    let receiver_addr = receiver_p2p
        .listen_addresses()
        .await?
        .into_iter()
        .next()
        .ok_or_else(|| anyhow::anyhow!("receiver has no listen address"))?;
    let mut peer_events = sender.node.subscribe(&[EventName::PeerConnection]);
    sender_p2p.connect_peer(&receiver_addr).await?;
    observe_until(
        STALL_CEILING,
        async || {
            peer_events.recv().await.expect("peer event stream closed");
        },
        async || {
            if sender_p2p
                .connected_peers()
                .await
                .map_err(|error| error.to_string())?
                .is_empty()
            {
                Err("sender not connected yet".to_owned())
            } else {
                Ok(())
            }
        },
    )
    .await
    .unwrap_or_else(|last| panic!("sender never connected to receiver: {last}"));

    let sender_access = ConfigAccess::local_as_served_node(&sender.node)?;
    let receiver_access = ConfigAccess::local_as_served_node(&receiver.node)?;
    let request_id = "req-shared-vera-merge-1";
    let created = sender_access
        .write_with_variables(
            "test.shared_vera.create_enrollment_request",
            "mutation($input: NetworkEnrollmentRequestMutationInputArg!) { create_NetworkEnrollmentRequest(input: $input) { _docID } }",
            &serde_json::json!({
                "input": {
                    "request_id": request_id,
                    "network_id": "net-shared-vera",
                    "offer_id": "offer-1",
                    "challenge": "challenge-1",
                    "candidate_did": sender.did(),
                    "candidate_peer": sender_p2p.local_peer_id().await?,
                    "candidate_ticket": "ticket-1",
                    "admin_did": receiver.did(),
                    "server_peer": receiver_peer,
                    "initial_reader_did": receiver.did(),
                    "issued_at": "2027-01-01T00:00:00Z",
                    "expires_at": "2027-01-02T00:00:00Z",
                    "candidate_sig": "sig-placeholder",
                }
            }),
        )
        .await?;
    let doc_id = crate::graphql::created_doc_id(&created, "NetworkEnrollmentRequest")?;
    sender_p2p
        .push_documents_to_peer(
            &receiver_peer,
            vec![P2pDocumentRequest {
                doc_id: doc_id.clone(),
                collection: "NetworkEnrollmentRequest".to_owned(),
            }],
        )
        .await?;

    let merged = read_when_changed(
        &receiver.node,
        "NetworkEnrollmentRequest",
        "incoming transport document merge on client Vera home",
        async || {
            let rows = receiver_access
                .execute("{ NetworkEnrollmentRequest { _docID request_id } }")
                .await
                .map_err(|error| error.to_string())?;
            rows["data"]["NetworkEnrollmentRequest"]
                .as_array()
                .and_then(|list| list.iter().find(|row| row["request_id"] == request_id))
                .cloned()
                .ok_or_else(|| rows.to_string())
        },
    )
    .await;
    assert_eq!(merged["_docID"], doc_id);

    close(sender).await?;
    close(receiver).await?;
    host.shutdown().await?;
    Ok(())
}
