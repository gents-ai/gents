use gents_protocol::document_query::fields::ALL_COLLECTION_FIELDS;
use gents_protocol::session::FILED_UNDER_ID;

use crate::config_client::{ConfigAccess, ConfigApplyTxn};
use crate::graphql::escape_graphql_string;

const AGENT_ID: &str = "_agentID";

/// `mutation` with every row it creates in a session's collection filed under
/// the session the row names, for a fixture that writes its rows as GraphQL
/// text. A session the home does not hold is created with nothing but its
/// identity, its row's requester and creation time, and with the interrupt marker every session is
/// created with.
pub async fn filed_rows(node: &defra_node::Node, mutation: &str) -> String {
    filed_rows_with(mutation, &Runner::Node(node)).await
}

/// [`filed_rows`] written by the caller `access` acts for.
pub async fn filed_rows_as(access: &ConfigAccess, mutation: &str) -> String {
    filed_rows_with(mutation, &Runner::Access(access)).await
}

pub(super) async fn session(node: &defra_node::Node, node_did: &str, session_id: &str) -> String {
    session_document(&Runner::Node(node), node_did, session_id, None, None).await
}

/// `input`, the fields of one `collection` row, filed under the parent it
/// names, written by the caller `access` acts for.
pub async fn filed_input_as(
    access: &ConfigAccess,
    collection: &str,
    input: serde_json::Value,
) -> serde_json::Value {
    file_input(collection, input, &Runner::Access(access)).await
}

/// [`filed_input_as`] in the fixture's own transaction.
pub async fn filed_input_in_txn(
    txn: &ConfigApplyTxn<'_>,
    collection: &str,
    input: serde_json::Value,
) -> serde_json::Value {
    file_input(collection, input, &Runner::Txn(txn)).await
}

/// The create variables `variables` of one `collection` row, filed as
/// [`filed_input_in_txn`] does.
pub async fn filed_variables_in_txn(
    txn: &ConfigApplyTxn<'_>,
    collection: &str,
    mut variables: serde_json::Value,
) -> serde_json::Value {
    variables["input"] = filed_input_in_txn(txn, collection, variables["input"].take()).await;
    variables
}

/// `variables` of `mutation`, whose `$input` creates one row, filed as
/// [`filed_rows`] does.
pub async fn filed_create_variables(
    node: &defra_node::Node,
    mutation: &str,
    variables: serde_json::Value,
) -> serde_json::Value {
    file_create_variables(mutation, variables, &Runner::Node(node)).await
}

/// [`filed_create_variables`] written by the caller `access` acts for.
pub async fn filed_create_variables_as(
    access: &ConfigAccess,
    mutation: &str,
    variables: serde_json::Value,
) -> serde_json::Value {
    file_create_variables(mutation, variables, &Runner::Access(access)).await
}

/// [`filed_rows`] in the fixture's own transaction.
pub async fn filed_rows_in_txn(txn: &ConfigApplyTxn<'_>, mutation: &str) -> String {
    filed_rows_with(mutation, &Runner::Txn(txn)).await
}

/// What a fixture's GraphQL runs through.
enum Runner<'a, 'txn> {
    Node(&'a defra_node::Node),
    Access(&'a ConfigAccess),
    Txn(&'a ConfigApplyTxn<'txn>),
}

impl Runner<'_, '_> {
    async fn run(&self, query: String) -> serde_json::Value {
        let response = match self {
            Self::Node(node) => {
                let response = node.execute(&query).await;
                assert!(!response.has_errors(), "{query}: {:?}", response.errors);
                return serde_json::json!({ "data": response.data });
            }
            Self::Access(access) if query.starts_with("mutation") => {
                access.write("test.filed_session", &query).await
            }
            Self::Access(access) => access.execute(&query).await,
            Self::Txn(txn) => txn.execute(&query).await,
        };
        response.unwrap_or_else(|error| panic!("{query}: {error:#}"))
    }

    /// Creates the `collection` row `input`, signed by the runner's own actor,
    /// so a parent it may not create is refused.
    async fn create(&self, collection: &str, schema: &str, input: &serde_json::Value) -> String {
        let created = match self {
            Self::Node(_) => {
                let input = gents_protocol::graphql::graphql_input_literal(input)
                    .expect("a row's fields as GraphQL");
                self.run(format!(
                    "mutation {{ create_{collection}(input: {input}) {{ _docID }} }}"
                ))
                .await
            }
            Self::Access(access) => access
                .transact_write("test.filed_parent", |txn| {
                    Box::pin(signed_create(txn, collection, schema, input))
                })
                .await
                .unwrap_or_else(|error| panic!("creating {collection} {input}: {error:#}")),
            Self::Txn(txn) => signed_create(txn, collection, schema, input)
                .await
                .unwrap_or_else(|error| panic!("creating {collection} {input}: {error:#}")),
        };
        crate::graphql::created_doc_id(&created, collection).expect("created parent")
    }
}

async fn signed_create(
    txn: &ConfigApplyTxn<'_>,
    collection: &str,
    schema: &str,
    input: &serde_json::Value,
) -> Result<serde_json::Value, crate::config_client::ConfigClientError> {
    txn.execute_client_signed_create(
        &format!(
            "mutation($input: {collection}MutationInputArg!) {{ create_{collection}(input: $input) {{ _docID }} }}"
        ),
        &serde_json::json!({ "input": input }),
        schema,
    )
    .await
}

async fn file_create_variables(
    mutation: &str,
    mut variables: serde_json::Value,
    run: &Runner<'_, '_>,
) -> serde_json::Value {
    let created = ["AgentSession"]
        .into_iter()
        .chain(session_collections())
        .find(|collection| mutation.contains(&format!("create_{collection}(input: $input)")));
    if let Some(collection) = created {
        variables["input"] = file_input(collection, variables["input"].take(), run).await;
    }
    variables
}

async fn file_input(
    collection: &str,
    mut input: serde_json::Value,
    run: &Runner<'_, '_>,
) -> serde_json::Value {
    let relation = parent_relation(collection);
    let parented = collection == "AgentSession" || session_collections().contains(&collection);
    if parented && input.get(relation).is_none() {
        let named = |field: &str| input[field].as_str().map(str::to_owned);
        if let Some(parent) = parent_document(collection, named, run).await {
            input[relation] = parent.into();
        }
    }
    input
}

async fn filed_rows_with(mutation: &str, run: &Runner<'_, '_>) -> String {
    let mut filed = mutation.to_owned();
    for collection in session_collections() {
        let create = format!("create_{collection}(");
        let mut from = 0;
        while let Some(found) = filed[from..].find(&create) {
            from += found + create.len();
            let Some(input) = filed[from..].find('{').map(|at| from + at) else {
                break;
            };
            let row = filed[input..input + object_length(&filed[input..])].to_owned();
            if let (Some(node_did), Some(session_id)) = (
                string_field(&row, "node_did").or_else(|| string_field(&row, "owner_did")),
                string_field(&row, "session_id"),
            ) {
                if let Some(create) = take_session_create(&mut filed, &node_did, &session_id) {
                    let create = with_agent(create, run).await;
                    run.run(create).await;
                    from = 0;
                }
            }
        }
    }
    for collection in ["AgentSession"].into_iter().chain(session_collections()) {
        let relation = parent_relation(collection);
        let create = format!("create_{collection}(");
        let mut from = 0;
        while let Some(found) = filed[from..].find(&create) {
            let arguments = from + found + create.len();
            let Some(mut input) = filed[arguments..].find('{').map(|at| arguments + at) else {
                break;
            };
            loop {
                let row = &filed[input..input + object_length(&filed[input..])];
                if !row.contains(relation) {
                    let parent =
                        parent_document(collection, |field| string_field(row, field), run).await;
                    if let Some(parent) = parent {
                        filed.insert_str(input + 1, &format!("{relation}: \"{parent}\", "));
                    }
                }
                from = input + object_length(&filed[input..]);
                let rest = filed[from..].trim_start_matches([',', ' ', '\n']);
                if !rest.starts_with('{') {
                    break;
                }
                input = filed.len() - rest.len();
            }
        }
    }
    filed
}

pub(crate) fn session_collections() -> Vec<&'static str> {
    gents_protocol::schemas::ALL_COLLECTION_NAMES
        .iter()
        .copied()
        .filter(|collection| {
            ALL_COLLECTION_FIELDS.iter().any(|(module, fields)| {
                module.replace('_', "") == collection.to_lowercase()
                    && fields.contains(&FILED_UNDER_ID)
            })
        })
        .collect()
}

fn parent_relation(collection: &str) -> &'static str {
    match collection {
        "AgentSession" => AGENT_ID,
        _ => FILED_UNDER_ID,
    }
}

/// The document a row of `collection` belongs to, by the fields it names it
/// with: its Agent for a session, its session for any other.
async fn parent_document(
    collection: &str,
    field: impl Fn(&str) -> Option<String>,
    run: &Runner<'_, '_>,
) -> Option<String> {
    let node_did = field("node_did").or_else(|| field("owner_did"));
    let agent_did = field("agent_did");
    if collection == "AgentSession" {
        return Some(agent_document(run, &node_did?, &agent_did?).await);
    }
    match (node_did, field("session_id"), field("request_doc_id")) {
        (Some(node_did), Some(session_id), _) => {
            let requester_did = field("requester_did");
            let (agent, requester) = (agent_did.as_deref(), requester_did.as_deref());
            Some(session_document(run, &node_did, &session_id, agent, requester).await)
        }
        (_, None, Some(request)) => request_session(run, &request).await,
        _ => None,
    }
}

/// The Agent `agent_did`, created with nothing but its identity when the home
/// holds none.
async fn agent_document(run: &Runner<'_, '_>, node_did: &str, agent_did: &str) -> String {
    let agent = escape_graphql_string(agent_did);
    let held = run
        .run(format!(
            r#"{{ Agent(filter: {{ agent_did: {{ _eq: "{agent}" }} }}) {{ _docID }} }}"#
        ))
        .await;
    if let Some(doc_id) = held["data"]["Agent"][0]["_docID"].as_str() {
        return doc_id.to_owned();
    }
    run.create(
        "Agent",
        gents_protocol::schemas::AGENT,
        &serde_json::json!({
            "node_did": node_did, "agent_did": agent_did, "creation_nonce": "fixture",
            "inference_profile_id": "fixture",
        }),
    )
    .await
}

/// The session the request `doc_id` is filed under.
async fn request_session(run: &Runner<'_, '_>, doc_id: &str) -> Option<String> {
    let doc_id = escape_graphql_string(doc_id);
    let request = run.run(format!(
        r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{doc_id}" }} }}) {{ {FILED_UNDER_ID} }} }}"#
    ))
    .await;
    request["data"]["AgentRequest"][0][FILED_UNDER_ID]
        .as_str()
        .map(str::to_owned)
}

async fn session_document(
    run: &Runner<'_, '_>,
    node_did: &str,
    session_id: &str,
    agent_did: Option<&str>,
    requester_did: Option<&str>,
) -> String {
    let (node, session) = (
        escape_graphql_string(node_did),
        escape_graphql_string(session_id),
    );
    let held = run.run(format!(
        r#"{{ AgentSession(filter: {{ node_did: {{ _eq: "{node}" }}, session_id: {{ _eq: "{session}" }} }}) {{ _docID }} }}"#
    ))
    .await;
    if let Some(doc_id) = held
        .pointer("/data/AgentSession/0/_docID")
        .and_then(serde_json::Value::as_str)
    {
        return doc_id.to_owned();
    }
    let agent_did = agent_did.unwrap_or(node_did);
    let agent = agent_document(run, node_did, agent_did).await;
    let mut input = serde_json::json!({
        "node_did": node_did,
        "session_id": session_id,
        "agent_did": agent_did,
        AGENT_ID: agent,
        "created_at": "2026-01-01T00:00:00Z",
    });
    if let Some(requester) = requester_did {
        input["requester_did"] = requester.into();
    }
    let session = run
        .create(
            "AgentSession",
            gents_protocol::schemas::AGENT_SESSION,
            &input,
        )
        .await;
    run.create(
        gents_protocol::schemas::AGENT_SESSION_INTERRUPT_NAME,
        gents_protocol::schemas::AGENT_SESSION_INTERRUPT,
        &serde_json::json!({
            FILED_UNDER_ID: session,
            "session_doc_id": session,
            "node_did": node_did,
            "session_id": session_id,
            "generation": 0,
        }),
    )
    .await;
    session
}

/// `create`, the creation of one session, filed under the Agent it names.
async fn with_agent(create: String, run: &Runner<'_, '_>) -> String {
    let agent = parent_document("AgentSession", |field| string_field(&create, field), run).await;
    match agent.filter(|_| !create.contains(AGENT_ID)) {
        Some(agent) => create.replacen(
            "(input: {",
            &format!("(input: {{ {AGENT_ID}: \"{agent}\", "),
            1,
        ),
        None => create,
    }
}

/// Takes the creation of the session `(node_did, session_id)` out of
/// `mutation`, so that it can run before the rows filed under it.
fn take_session_create(mutation: &mut String, node_did: &str, session_id: &str) -> Option<String> {
    const CREATE: &str = "create_AgentSession(";
    let found = mutation.match_indices(CREATE).find_map(|(at, _)| {
        let input = at + mutation[at..].find('{')?;
        let end = input + object_length(&mutation[input..]);
        let row = &mutation[input..end];
        (string_field(row, "node_did").as_deref() == Some(node_did)
            && string_field(row, "session_id").as_deref() == Some(session_id))
        .then_some((at, end))
    });
    let (at, end) = found?;
    let selection = end + mutation[end..].find('{')?;
    let end = selection + object_length(&mutation[selection..]);
    let create = format!("mutation {{ {} }}", &mutation[at..end]);
    let label = mutation[..at].trim_end();
    let start = match label.strip_suffix(':') {
        Some(alias) => alias
            .trim_end()
            .trim_end_matches(|part: char| part.is_alphanumeric() || part == '_')
            .len(),
        None => at,
    };
    mutation.replace_range(start..end, "");
    Some(create)
}

/// The length of the GraphQL object literal `text` starts with.
fn object_length(text: &str) -> usize {
    let (mut depth, mut quoted, mut escaped) = (0_usize, false, false);
    for (at, character) in text.char_indices() {
        match character {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            '{' if !quoted => depth += 1,
            '}' if !quoted => {
                depth -= 1;
                if depth == 0 {
                    return at + 1;
                }
            }
            _ => {}
        }
    }
    panic!("unclosed object literal: {text}")
}

/// The text of the string field `name` in an object literal, `None` when it is
/// absent or not a string.
fn string_field(object: &str, name: &str) -> Option<String> {
    let label = format!("{name}:");
    let at = object.match_indices(&label).find(|(at, _)| {
        !object[..*at].ends_with(|before: char| before.is_alphanumeric() || before == '_')
    })?;
    let value = object[at.0 + label.len()..].trim_start();
    serde_json::Deserializer::from_str(value)
        .into_iter::<serde_json::Value>()
        .next()?
        .ok()?
        .as_str()
        .map(str::to_owned)
}
