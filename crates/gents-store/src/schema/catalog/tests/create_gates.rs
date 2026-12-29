use gents_protocol::schemas::{BuiltInPolicy, HomePolicyIds};

/// The relation every collection bound to `resource` binds to a parent field,
/// or the collection that does not bind the one its create gate names.
fn bound_relation(
    policies: &[acp::Policy],
    collections: &[schema::CollectionVersion],
    resource: &str,
) -> Option<String> {
    let gate = policies
        .iter()
        .find_map(|policy| policy.get_resource(resource))
        .unwrap_or_else(|| panic!("no built-in policy defines {resource}"))
        .collection_create
        .as_deref()?;
    let relation = gate
        .split_once("->")
        .unwrap_or_else(|| panic!("{resource}: {gate} is not one arrow"))
        .0;
    let unbound: Vec<&str> = collections
        .iter()
        .filter(|collection| {
            collection
                .policy
                .as_ref()
                .is_some_and(|policy| policy.resource_name == resource)
        })
        .filter(|collection| {
            collection.governance_root.is_none()
                || !collection.policy_bindings().any(|binding| {
                    binding.policy_relation == relation && binding.id_field.immutable
                })
        })
        .map(|collection| collection.name.as_str())
        .collect();
    assert!(
        unbound.is_empty(),
        "{resource}: {unbound:?} do not bind {relation}"
    );
    Some(relation.to_owned())
}

#[test]
fn every_collection_binds_the_relation_its_create_gate_names() {
    let policies: Vec<_> = BuiltInPolicy::ALL
        .into_iter()
        .map(|policy| {
            let parsed = acp::policy_yaml::parse_policy_yaml(policy.definition()).unwrap();
            acp::policy_yaml::build_policy(&parsed, 0).unwrap()
        })
        .collect();
    let collections = super::super::parse_baseline(HomePolicyIds::node_store());
    let mut resources = Vec::new();
    for case in gents_lean_vocab::families::create_gates_binds::cases() {
        case.check(bound_relation(
            &policies,
            &collections,
            &case.input.resource,
        ));
        resources.push(case.input.resource.clone());
    }
    for collection in &collections {
        if let Some(policy) = &collection.policy {
            assert!(
                resources.contains(&policy.resource_name),
                "{} uses {}, which no create gate or reason covers",
                collection.name,
                policy.resource_name
            );
        }
    }
}

/// External premise: DefraDB answers a filter through a relation from the first
/// index that leads with the relation's key, by that key's exact value, so an
/// index of more fields leading with it answers no rows.
#[test]
fn no_wider_index_leads_with_the_session_a_row_is_filed_under() {
    let leading: Vec<String> = super::super::parse_baseline(HomePolicyIds::node_store())
        .iter()
        .flat_map(|collection| {
            collection
                .indexes
                .iter()
                .filter(|index| {
                    index.fields.len() > 1
                        && index.fields[0].name == gents_protocol::session::FILED_UNDER_ID
                })
                .map(|index| format!("{}.{}", collection.name, index.name))
        })
        .collect();
    assert!(leading.is_empty(), "{leading:?}");
}

/// A fixture that files its rows files those of every collection whose field
/// binds a session, so none is refused for naming no session.
#[test]
fn a_fixture_files_the_rows_of_every_collection_a_session_parents() {
    let mut bound: Vec<_> = super::super::parse_baseline(HomePolicyIds::node_store())
        .iter()
        .filter(|collection| {
            collection
                .policy_bindings()
                .any(|binding| binding.id_field.name == gents_protocol::session::FILED_UNDER_ID)
        })
        .map(|collection| collection.name.clone())
        .collect();
    let mut filed = crate::test_support::session_collections();
    bound.sort_unstable();
    filed.sort_unstable();
    assert!(!filed.is_empty());
    assert_eq!(filed, bound);
}

#[test]
fn session_access_grants_stay_session_gated_on_both_v1_and_transport_v2() {
    for yaml in [
        gents_protocol::schemas::AGENT_OWNERSHIP_POLICY,
        gents_protocol::schemas::AGENT_OWNERSHIP_POLICY_TRANSPORT_V2,
    ] {
        let parsed = acp::policy_yaml::parse_policy_yaml(yaml).unwrap();
        let policy = acp::policy_yaml::build_policy(&parsed, 0).unwrap();
        let resource = policy
            .get_resource("session_access_grants")
            .expect("session_access_grants resource");
        assert_eq!(
            resource.collection_create.as_deref(),
            Some("session->manage_access")
        );
    }
    let v2_sdl = HomePolicyIds::embedded_vera_transport_v2()
        .render(gents_protocol::schemas::SESSION_ACCESS_GRANT);
    assert!(v2_sdl.contains(r#"filed_under: AgentSession @immutable @policy(relation: "session")"#));
    assert!(!v2_sdl.contains(gents_protocol::schemas::PUBLISHER_NODE_ID_FIELD));
}
