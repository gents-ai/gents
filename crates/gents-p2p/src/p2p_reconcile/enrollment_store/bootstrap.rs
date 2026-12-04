use anyhow::{ensure, Context, Result};
use chrono::Utc;
use defra_node::defra_pinc::parse_public_peer_addr;
use gents_protocol::enrollment::{
    authorization_lease_is_fresh_at, decode_listen_address, decode_offer, decode_sealing_key,
    enrollment_schema_fingerprint, EnrollmentDecisionRecord, EnrollmentOfferRecord,
    EnrollmentRequestRecord,
};
use gents_store::graphql::{escape_graphql_string, graphql_for_decision, rows};

use super::{GraphqlEnrollmentStore, RequestRow};
use crate::p2p_reconcile::enrollment_candidate::{
    enrollment_request_input_for_publisher, verify_offer_live_schema, REQUEST_FIELDS,
};

impl GraphqlEnrollmentStore {
    async fn verify_bootstrap(
        &self,
        request: &EnrollmentRequestRecord,
        peer: &str,
    ) -> Result<EnrollmentOfferRecord> {
        let hosted = self
            .node
            .embedded_vera()
            .context("pairing requires an embedded Vera home")?;
        ensure!(
            hosted.is_active().await,
            "pairing requires the active device"
        );
        let offer = decode_offer(&request.offer_token)?;
        request.validate_against_offer(&offer)?;
        ensure!(
            gents_store::local::document_acp::transport_publisher_node(&self.node)?.is_some()
                && request.candidate_peer == peer
                && request.admin_did == self.identity.did()
                && request.owner_node_did == self.identity.did()
                && offer.schema_fingerprint == enrollment_schema_fingerprint()
                && request.profile == "client"
                && request
                    .candidate_sealing_key
                    .as_deref()
                    .and_then(decode_sealing_key)
                    .is_some()
                && request
                    .candidate_listen
                    .as_deref()
                    .and_then(decode_listen_address)
                    .is_some(),
            "pairing request is outside this device's bootstrap scope"
        );
        let (candidate_peer, _) = parse_public_peer_addr(&request.candidate_ticket)?;
        let (server_peer, _) = parse_public_peer_addr(&offer.server_ticket)?;
        let local_peer = crate::node_access::operations(&self.node)
            .context("pairing transport is unavailable")?
            .local_peer_id()
            .await
            .map_err(anyhow::Error::msg)?;
        ensure!(
            candidate_peer.to_string() == peer
                && server_peer.to_string() == local_peer
                && offer.server_peer == local_peer,
            "pairing request names a different transport connection"
        );
        ensure!(
            self.identity
                .verify(&offer.admin_did, &offer.signing_payload(), &offer.admin_sig)
                .await?
                && self
                    .identity
                    .verify(
                        &request.candidate_did,
                        &request.signing_payload(),
                        &request.candidate_sig,
                    )
                    .await?,
            "pairing request or invitation signature is invalid"
        );
        Ok(offer)
    }

    async fn stored_bootstrap(&self, request: &EnrollmentRequestRecord) -> Result<bool> {
        let id = escape_graphql_string(&request.request_id);
        let query = format!(
            r#"{{ NetworkEnrollmentRequest(filter: {{request_id: {{_eq: "{id}"}}}}, limit: 2) {{ {REQUEST_FIELDS} }} }}"#
        );
        let result = graphql_for_decision(&self.node, &query, "read exact pairing request").await?;
        let found = rows::<RequestRow>(&result, "NetworkEnrollmentRequest")?;
        match found.as_slice() {
            [] => Ok(false),
            [row] if row.to_record()? == *request => Ok(true),
            _ => anyhow::bail!("pairing request conflicts with a stored request"),
        }
    }

    pub(in crate::p2p_reconcile) async fn submit_bootstrap(
        &self,
        request: &EnrollmentRequestRecord,
        peer: &str,
    ) -> Result<()> {
        let offer = self.verify_bootstrap(request, peer).await?;
        let _guard = self.decision_guard().await;
        if self.stored_bootstrap(request).await? {
            return Ok(());
        }
        let now = Utc::now();
        ensure!(
            chrono::DateTime::parse_from_rfc3339(&request.issued_at)? <= now
                && now < chrono::DateTime::parse_from_rfc3339(&request.expires_at)?,
            "pairing request is outside its validity window"
        );
        verify_offer_live_schema(&self.node, &offer).await?;
        let projection = self.load_projection().await?;
        ensure!(
            projection.conflict.is_none()
                && projection.network_id.as_deref() == Some(&request.network_id),
            "pairing request does not name the current enrollment network"
        );
        let publisher = super::super::publisher_field(&self.node)?;
        // This runtime publishes the transport document. The signed request
        // inside it still names the candidate as its author.
        let input =
            enrollment_request_input_for_publisher(request, Some(self.identity.did()), &publisher);
        let mutation =
            format!("mutation {{ create_NetworkEnrollmentRequest(input: {input}) {{ _docID }} }}");
        self.publish_records(
            "enrollment.receive_pairing_request",
            &mutation,
            &["NetworkEnrollmentRequest"],
            self.identity.did(),
            None,
        )
        .await?;
        Ok(())
    }

    pub(in crate::p2p_reconcile) async fn read_bootstrap(
        &self,
        request: &EnrollmentRequestRecord,
        peer: &str,
    ) -> Result<Option<EnrollmentDecisionRecord>> {
        self.verify_bootstrap(request, peer).await?;
        let projection = self.load_projection().await?;
        let scope = (request.network_id.clone(), request.candidate_did.clone());
        ensure!(
            projection.conflict.is_none()
                && projection.network_id.as_deref() == Some(&request.network_id)
                && !projection
                    .request_conflicts
                    .contains_key(&request.request_id)
                && !projection.scoped_conflicts.contains_key(&scope),
            "pairing authority is unavailable"
        );
        ensure!(
            !projection
                .revoked
                .iter()
                .any(|entry| entry.request == *request),
            "pairing approval was withdrawn"
        );
        if let Some(active) = projection
            .active
            .into_iter()
            .find(|entry| entry.request == *request)
        {
            ensure!(
                authorization_lease_is_fresh_at(
                    &active.revision.authorization_expires_at,
                    Utc::now()
                ),
                "pairing authorization has expired"
            );
            return Ok(Some(active.decision));
        }
        Ok(projection
            .denied
            .into_iter()
            .find_map(|entry| (entry.request == *request).then_some(entry.decision)))
    }
}
