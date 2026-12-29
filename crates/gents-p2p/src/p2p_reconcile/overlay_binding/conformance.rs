use gents_lean_vocab::families;

use super::*;

#[test]
fn binding_currency_follows_the_model() {
    for case in families::application_pairing_binding_cases::cases() {
        let instant = |value: u64| i64::try_from(value).expect("modeled instant fits i64");
        let history: Vec<RevisionFact> = case
            .input
            .history
            .iter()
            .map(|revision| RevisionFact {
                sequence: revision.sequence,
                active: revision.active,
                member_peer: revision.member_peer.clone(),
                issued_at: instant(revision.issued_at),
                expires_at: instant(revision.expires_at),
            })
            .collect();
        let binding = OverlayBinding {
            network_id: case.input.binding.network.clone(),
            member_did: case.input.binding.member.clone(),
            member_peer: case.input.binding.peer.clone(),
            sequence: case.input.binding.sequence,
        };
        let current = CurrentAuthorization {
            network_id: case.input.current.network.clone(),
            member_did: case.input.current.member.clone(),
            member_peer: case.input.current.member_peer.clone(),
            sequence: case.input.current.sequence,
        };
        case.check(binding_is_current(&history, &binding, &current));
    }
}

#[test]
fn overlay_contribution_follows_the_model() {
    for case in families::application_pairing_contribution_cases::cases::<String>() {
        let facts = OverlayFacts {
            enrollment_fresh: case.input.enrollment_fresh,
            binding_current: case.input.binding_current,
            author_live_agent: case.input.author_live_agent,
            author_holds_grant: case.input.author_holds_grant,
            content_owner_written: case.input.content_owner_written,
            template_valid: case.input.template_valid,
            collections_admitted: case.input.collections_admitted,
        };
        case.check(decide_overlay(facts).err().map(|inactive| {
            inactive
                .model_name()
                .expect("a modeled decision has a model name")
                .to_owned()
        }));
    }
}

/// Only an Agent document admitted under the Node makes its actor an Agent.
#[nuclei::test]
async fn an_agents_standing_comes_from_an_admitted_document() {
    use gents_store::identity::GrantSet;
    use serde_json::json;

    let store = gents_store::test_support::TestStore::start(
        "elsewhere-pairing-author",
        gents_store::node_extension::Extensions::none(),
    )
    .await;
    let node_did = store.node_identity.did().to_owned();
    let node_access = ConfigAccess::local_as(store.node.clone(), node_did.parse().unwrap());
    let unrelated = nuclei::task::spawn_blocking(|| {
        gents_store::test_support::test_identity("elsewhere-pairing-author-unrelated")
    })
    .await;
    let author = nuclei::task::spawn_blocking(|| {
        gents_store::test_support::test_identity("elsewhere-pairing-author")
    })
    .await;
    GrantSet::AgentBaseline
        .grant(&node_access, &unrelated.did().parse().unwrap())
        .await
        .unwrap();
    let create = async |access: &ConfigAccess, collection: &str, input: Value| {
        let response = access
            .write_with_variables(
                "test.pairing.create",
                &format!("mutation($input: {collection}MutationInputArg!) {{ create_{collection}(input: $input) {{ _docID }} }}"),
                &json!({"input": input}),
            )
            .await
            .unwrap();
        gents_store::graphql::created_doc_id(&response, collection).unwrap()
    };
    create(&node_access, "Node", json!({"node_did": node_did})).await;
    let agent = json!({"agent_did": author.did(), "node_did": node_did, "tenant_id": "", "creation_nonce": "live", "enabled": true});
    create(&node_access, "Agent", agent.clone()).await;
    let authority = || author_authority(&node_access, &node_did, None, author.did());
    assert_eq!(authority().await.unwrap(), AuthorAuthority::LacksGrant);

    let foreign = store.client_access(&unrelated);
    let elsewhere = foreign
        .transact_write("test.pairing.create", |txn| {
            let mut input = agent.clone();
            input["agent_did"] = json!(unrelated.did());
            input["creation_nonce"] = json!("elsewhere");
            let input = json!({"input": input});
            Box::pin(async move {
                let created = txn
                    .execute_client_signed_create(
                        "mutation($input: AgentMutationInputArg!) { create_Agent(input: $input) { _docID } }",
                        &input,
                        gents_protocol::schemas::AGENT,
                    )
                    .await?;
                Ok::<_, anyhow::Error>(gents_store::graphql::created_doc_id(&created, "Agent")?)
            })
        })
        .await
        .unwrap();
    foreign
        .add_actor_relationship("Agent", &elsewhere, "reader", &node_did.parse().unwrap())
        .await
        .unwrap();
    let visible = node_access.execute("{ Agent { _docID } }").await.unwrap();
    assert_eq!(visible["data"]["Agent"].as_array().unwrap().len(), 2);
    assert_eq!(
        author_authority(&node_access, &node_did, None, unrelated.did())
            .await
            .unwrap(),
        AuthorAuthority::NotAgent
    );
    assert_eq!(authority().await.unwrap(), AuthorAuthority::LacksGrant);
}
