use gents_protocol::enrollment::{
    AuthorizationRevisionRecord, EnrollmentDecisionRecord, EnrollmentRouteReceiptRecord,
};

pub(super) const ENROLLMENT_DOCUMENT_QUERY: &str = r#"{
  Network { network_id admin_did display_name default_template created_at admin_sig }
  NetworkEnrollmentRequest {
    _docID protocol_version request_id request_digest offer_id offer_token challenge
    network_id admin_did server_peer candidate_did candidate_peer candidate_name candidate_sealing_key candidate_sealing_kem_key candidate_listen candidate_ticket
    owner_node_did profile client_nonce issued_at expires_at candidate_sig
  }
  NetworkEnrollmentDecision {
    _docID protocol_version decision_id request_id request_digest network_id admin_did
    candidate_did candidate_peer owner_node_did decision authorization_sequence
    authorization_expires_at decided_at
    signer_did sealed_answer admin_sig
  }
  NetworkAuthorizationRevision {
    _docID protocol_version revision_id request_id request_digest network_id admin_did
    member_did member_peer owner_node_did sequence authorization_expires_at kind issued_at signer_did admin_sig
  }
  NetworkEnrollmentRouteReceipt {
    _docID protocol_version receipt_id request_id request_digest network_id admin_did
    member_did member_peer server_peer owner_node_did authorization_sequence authorization_expires_at direction
    applied_at signer_did admin_sig
  }
}"#;

pub(super) fn decision_mutation(
    decision: &EnrollmentDecisionRecord,
    revision: Option<&AuthorizationRevisionRecord>,
    publisher: &str,
) -> String {
    let escaped = |value: &str| gents_store::graphql::escape_graphql_string(value);
    let decision_sig = bs58::encode(&decision.admin_sig).into_string();
    let decision_input = format!(
        r#"{{
          {publisher} initial_reader_did: "{}", protocol_version: {}, decision_id: "{}", request_id: "{}",
          request_digest: "{}", network_id: "{}", admin_did: "{}",
          candidate_did: "{}", candidate_peer: "{}", owner_node_did: "{}",
          decision: "{}", authorization_sequence: {}, authorization_expires_at: "{}", decided_at: "{}",
          signer_did: "{}", sealed_answer: {}, admin_sig: "{}"
        }}"#,
        escaped(&decision.candidate_did),
        decision.protocol_version,
        escaped(&decision.decision_id),
        escaped(&decision.request_id),
        escaped(&decision.request_digest),
        escaped(&decision.network_id),
        escaped(&decision.admin_did),
        escaped(&decision.candidate_did),
        escaped(&decision.candidate_peer),
        escaped(&decision.owner_node_did),
        decision.decision.as_str(),
        decision.authorization_sequence,
        escaped(&decision.authorization_expires_at),
        escaped(&decision.decided_at),
        escaped(&decision.signer_did),
        decision.sealed_answer.as_deref().map_or_else(
            || "null".to_owned(),
            |sealed| format!("\"{}\"", escaped(sealed))
        ),
        escaped(&decision_sig),
    );
    let revision_field = revision.map_or_else(String::new, |revision| {
        let revision_sig = bs58::encode(&revision.admin_sig).into_string();
        format!(
            r#"
              create_NetworkAuthorizationRevision(input: {{
                {publisher} initial_reader_did: "{}", protocol_version: {}, revision_id: "{}", request_id: "{}",
                request_digest: "{}", network_id: "{}", admin_did: "{}",
                member_did: "{}", member_peer: "{}", owner_node_did: "{}",
                sequence: {}, authorization_expires_at: "{}", kind: "{}", issued_at: "{}", signer_did: "{}",
                admin_sig: "{}"
              }}) {{ _docID }}"#,
            escaped(&revision.member_did),
            revision.protocol_version,
            escaped(&revision.revision_id),
            escaped(&revision.request_id),
            escaped(&revision.request_digest),
            escaped(&revision.network_id),
            escaped(&revision.admin_did),
            escaped(&revision.member_did),
            escaped(&revision.member_peer),
            escaped(&revision.owner_node_did),
            revision.sequence,
            escaped(&revision.authorization_expires_at),
            revision.kind.as_str(),
            escaped(&revision.issued_at),
            escaped(&revision.signer_did),
            escaped(&revision_sig),
        )
    });
    format!(
        r#"mutation {{
          create_NetworkEnrollmentDecision(input: {decision_input}) {{ _docID }}
          {revision_field}
        }}"#
    )
}

pub(super) fn revision_mutation(revision: &AuthorizationRevisionRecord, publisher: &str) -> String {
    let escaped = |value: &str| gents_store::graphql::escape_graphql_string(value);
    let signature = bs58::encode(&revision.admin_sig).into_string();
    format!(
        r#"mutation {{
          create_NetworkAuthorizationRevision(input: {{
            {publisher} initial_reader_did: "{}", protocol_version: {}, revision_id: "{}", request_id: "{}",
            request_digest: "{}", network_id: "{}", admin_did: "{}",
            member_did: "{}", member_peer: "{}", owner_node_did: "{}",
            sequence: {}, authorization_expires_at: "{}", kind: "{}",
            issued_at: "{}", signer_did: "{}", admin_sig: "{}"
          }}) {{ _docID }}
        }}"#,
        escaped(&revision.member_did),
        revision.protocol_version,
        escaped(&revision.revision_id),
        escaped(&revision.request_id),
        escaped(&revision.request_digest),
        escaped(&revision.network_id),
        escaped(&revision.admin_did),
        escaped(&revision.member_did),
        escaped(&revision.member_peer),
        escaped(&revision.owner_node_did),
        revision.sequence,
        escaped(&revision.authorization_expires_at),
        revision.kind.as_str(),
        escaped(&revision.issued_at),
        escaped(&revision.signer_did),
        escaped(&signature),
    )
}

pub(super) fn route_receipt_mutation(
    receipt: &EnrollmentRouteReceiptRecord,
    recipient: &str,
    publisher: &str,
) -> String {
    let escaped = |value: &str| gents_store::graphql::escape_graphql_string(value);
    let admin_sig = bs58::encode(&receipt.admin_sig).into_string();
    format!(
        r#"mutation {{
          create_NetworkEnrollmentRouteReceipt(input: {{
            {publisher} initial_reader_did: "{}", protocol_version: {}, receipt_id: "{}", request_id: "{}",
            request_digest: "{}", network_id: "{}", admin_did: "{}",
            member_did: "{}", member_peer: "{}", server_peer: "{}",
            owner_node_did: "{}", authorization_sequence: {}, authorization_expires_at: "{}", direction: "{}",
            applied_at: "{}", signer_did: "{}", admin_sig: "{}"
          }}) {{ _docID }}
        }}"#,
        escaped(recipient),
        receipt.protocol_version,
        escaped(&receipt.receipt_id),
        escaped(&receipt.request_id),
        escaped(&receipt.request_digest),
        escaped(&receipt.network_id),
        escaped(&receipt.admin_did),
        escaped(&receipt.member_did),
        escaped(&receipt.member_peer),
        escaped(&receipt.server_peer),
        escaped(&receipt.owner_node_did),
        receipt.authorization_sequence,
        escaped(&receipt.authorization_expires_at),
        receipt.direction.as_str(),
        escaped(&receipt.applied_at),
        escaped(&receipt.signer_did),
        escaped(&admin_sig),
    )
}
