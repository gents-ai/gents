use gents_observe::client_projection::observe::RuntimeConnectionStatus;
use gents_protocol::client_access::ClientAccessState;

fn status(token: &str) -> RuntimeConnectionStatus {
    [
        RuntimeConnectionStatus::Connecting,
        RuntimeConnectionStatus::Connected,
        RuntimeConnectionStatus::Disconnected,
        RuntimeConnectionStatus::Refused,
        RuntimeConnectionStatus::NoEndpoint,
    ]
    .into_iter()
    .find(|status| status.as_str() == token)
    .unwrap_or_else(|| panic!("unknown connection status {token}"))
}

#[test]
fn access_recheck_follows_the_model() -> anyhow::Result<()> {
    let cases = gents_lean_vocab::families::client_delegation_access_recheck::cases();
    assert_eq!(cases.len(), 60);
    for case in cases {
        let input = &case.input;
        let saved = input
            .saved
            .as_ref()
            .map(|token| serde_json::from_value::<ClientAccessState>(serde_json::json!(token)))
            .transpose()?;
        case.check(super::recheck_due(
            input.has_request,
            saved,
            input.status.as_deref().map(status),
        ));
    }
    Ok(())
}
