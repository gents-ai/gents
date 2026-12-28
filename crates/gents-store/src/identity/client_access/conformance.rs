use gents_protocol::client_access::{
    admit_request, ClientAccessDecision, ClientAccessState, RequestAdmission, RequestAdmissionInput,
};

#[test]
fn signed_runtime_requests_and_decisions_follow_the_model() -> anyhow::Result<()> {
    gents_lean_vocab::families::client_runtime_access_admit_request::replay::<RequestAdmission>(
        |input| {
            admit_request(RequestAdmissionInput {
                caller_matches: input.caller_matches,
                node_matches: input.node_matches,
                signature_verified: input.signature_verified,
                retained_exists: input.retained_exists,
                retained_same: input.retained_same,
                retained_pending: input.retained_pending,
                retained_granted: input.retained_granted,
                fresh: input.fresh,
                expired: input.expired,
            })
        },
    );
    for case in gents_lean_vocab::families::client_delegation_access_decision::cases() {
        let input = &case.input;
        let before: ClientAccessState = serde_json::from_value(serde_json::json!(input.before))?;
        let decision: ClientAccessDecision =
            serde_json::from_value(serde_json::json!(input.decision))?;
        let settled = before.settle(
            decision,
            input.request_fresh,
            input.grant_recorded,
            input.native_authority,
            input.effects_complete,
        );
        case.check(
            serde_json::to_value(settled)?
                .as_str()
                .expect("state token")
                .to_owned(),
        );
    }
    for case in gents_lean_vocab::families::client_delegation_access_sibling_settlement::cases() {
        let input = &case.input;
        let sibling_state: ClientAccessState =
            serde_json::from_value(serde_json::json!(input.sibling_state))?;
        let decision: ClientAccessDecision =
            serde_json::from_value(serde_json::json!(input.decision))?;
        let settled = sibling_state.settle_sibling(
            input.target_changed,
            input.same_client,
            input.different_request,
            decision,
            input.sibling_fresh,
        );
        case.check(
            serde_json::to_value(settled)?
                .as_str()
                .expect("state token")
                .to_owned(),
        );
    }
    for case in
        gents_lean_vocab::families::client_delegation_access_supersede_on_new_request::cases()
    {
        let input = &case.input;
        let existing_state: ClientAccessState =
            serde_json::from_value(serde_json::json!(input.existing_state))?;
        let next = existing_state.supersede_on_new_request(
            input.same_client,
            input.different_request,
            input.has_live_grant,
        );
        case.check(
            serde_json::to_value(next)?
                .as_str()
                .expect("state token")
                .to_owned(),
        );
    }
    for case in gents_lean_vocab::families::client_delegation_access_listed_request::cases() {
        let input = &case.input;
        let state: ClientAccessState = serde_json::from_value(serde_json::json!(input.state))?;
        case.check(state.listed(input.fresh, input.grant_recorded));
    }
    Ok(())
}
