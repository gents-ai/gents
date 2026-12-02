use super::*;

#[test]
fn browser_observation_waits_for_the_completed_stage() {
    gents_lean_vocab::families::eval_browser_may_observe::replay(|input| {
        observation_ready(input.completed, input.successful, input.cancelled)
    });
}

#[tokio::test]
async fn only_the_evaluator_can_create_the_browser_observation() {
    let directory = tempfile::tempdir().unwrap();
    let (home, spec, agent_did) =
        super::super::tests::configured_trial(directory.path(), "browser-oracle-acp").await;
    let evaluator = home.client_access(&spec.evaluator_did).unwrap();
    let binding = gents::core_packs::agent_identity_binding(&evaluator, home.did(), &agent_did)
        .await
        .unwrap();
    let agent =
        gents_store::identity::resolve_agent_identity(home.node_identity.as_ref(), &binding)
            .unwrap();
    let subject = ConfigAccess::local_managed_agent(
        home.node.clone(),
        ::identity::Did::new(&agent_did).unwrap(),
        agent.as_ref(),
    )
    .unwrap();
    let node_doc = trial_node_document(&evaluator, home.did()).await.unwrap();
    for case in gents_lean_vocab::families::eval_records_browser_observation_create::cases() {
        let access = if case.input { &evaluator } else { &subject };
        let result = create_document(
            access,
            "eval.browser.publish_observation",
            BROWSER_EVAL_OBSERVATION_NAME,
            &json!({
                "_nodeID": node_doc,
                "trial_id": home.did(),
                "case_id": "pagination",
                "stage_id": format!("paginate-{}", case.input),
                "passed": true,
                "details": "fixture observation",
            }),
            Some(BROWSER_EVAL_OBSERVATION),
        )
        .await;
        case.check(result.is_ok());
    }
    super::super::close(home).await;
}

#[tokio::test]
async fn browser_capture_uses_the_trial_parent_and_the_stage_publication() {
    use crate::runner::embedded::executor::capture::capture_documents_with_access;
    use gents_protocol::schemas::{NODE, NODE_NAME};

    let directory = tempfile::tempdir().unwrap();
    let (home, spec, _) =
        super::super::tests::configured_trial(directory.path(), "browser-observation-scope").await;
    let access = home.client_access(&spec.evaluator_did).unwrap();
    let parent = trial_node_document(&access, home.did()).await.unwrap();
    let foreign = create_document(
        &access,
        "test.eval.browser.create_foreign_node",
        NODE_NAME,
        &json!({"node_did": "did:example:foreign"}),
        Some(NODE),
    )
    .await
    .unwrap();
    let mut rows = Vec::new();
    for (parent_id, pass) in [(foreign, true), (parent, false)] {
        let id = create_document(
            &access,
            "test.eval.browser.create_observation",
            BROWSER_EVAL_OBSERVATION_NAME,
            &json!({
                "_nodeID": parent_id,
                "trial_id": home.did(),
                "case_id": "pagination",
                "stage_id": "paginate",
                "passed": pass,
                "details": "fixture observation",
            }),
            Some(BROWSER_EVAL_OBSERVATION),
        )
        .await
        .unwrap();
        rows.push(id);
    }
    for case in gents_lean_vocab::families::eval_browser_observation_scope::cases() {
        let row = usize::from(case.input.trial_parent);
        let mut capture = Capture::Documents {
            name: "website_state".into(),
            collection: BROWSER_EVAL_OBSERVATION_NAME.into(),
            filter: json!({"_docID": {"_eq": rows[row]}}),
            fields: vec!["passed".into()],
            signer: false,
            signed_by: None,
        };
        if let Some(matches) = case.input.matches_publication {
            let published = if matches { &rows[row] } else { &rows[1 - row] };
            assert!(scope_published_capture(&mut capture, Some(published)));
        }
        let Capture::Documents { filter, fields, .. } = capture else {
            panic!("expected a document capture");
        };
        let found = capture_documents_with_access(
            &access,
            BROWSER_EVAL_OBSERVATION_NAME,
            &filter,
            &fields,
            home.did(),
        )
        .await
        .unwrap();
        case.check(found.len() == 1);
        assert!(found.iter().all(|row| row["passed"] == false));
    }
    super::super::close(home).await;
}
