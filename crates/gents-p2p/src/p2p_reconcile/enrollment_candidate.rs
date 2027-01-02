//! Candidate side of signed enrollment: verify a server's signed offer,
//! countersign a request with this identity and deliver it to that server.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::{DateTime, SecondsFormat, Utc};
use defra_node::defra_pinc::parse_public_peer_addr;
use defra_node::Node as EmbeddedNode;
use defra_p2p_adapter::{P2POperations, P2pDocumentRequest, ReplicationFilter, TransportPeerId};
use gents_protocol::enrollment::{
    decode_offer, derive_enrollment_id, enrollment_schema_fingerprint, invite_window_error_at,
    EnrollmentOfferRecord, EnrollmentRequestRecord, EnrollmentSealingKeys, InviteWindowError,
    ENROLLMENT_PROTOCOL_VERSION,
};
use nuclei::time::timeout;
use serde::Deserialize;
use serde_json::{json, Map};
use uuid::Uuid;

use gents_store::config_client::{ConfigAccess, ConfigApplyTxn, ConfigClientError};
use gents_store::graphql::{escape_graphql_string, rows};
use gents_store::identity::NodeIdentity;

use super::enrollment_rows::EnrollmentRequestRow;

/// Bounds each transport operation during enrollment so an unavailable peer
/// cannot keep the request or its replicator cleanup waiting indefinitely.
pub const ENROLLMENT_P2P_TIMEOUT: Duration = Duration::from_secs(10);

/// Request a fresh offer only from an already pinned, authenticated owner.
pub async fn request_renewal_offer(
    node: &Arc<EmbeddedNode>,
    identity: &dyn NodeIdentity,
    network_id: &str,
    admin_did: &str,
    server_peer: &str,
    server_ticket: &str,
    predecessor_sequence: u64,
) -> Result<gents_protocol::enrollment::RenewalIntent> {
    anyhow::ensure!(
        node.node_identity_did() == Some(identity.did()),
        "renewal requires the local node identity"
    );
    anyhow::ensure!(
        admin_pinned(node, network_id, admin_did).await?,
        "renewal owner is not pinned"
    );
    let p2p =
        gents_store::node_access::operations(node).context("this node has no P2P transport")?;
    let (ticket_peer, _) = parse_public_peer_addr(server_ticket)?;
    anyhow::ensure!(
        ticket_peer.to_string() == server_peer,
        "renewal server ticket does not match its peer"
    );
    timeout(ENROLLMENT_P2P_TIMEOUT, p2p.connect_peer(server_ticket))
        .await?
        .map_err(anyhow::Error::msg)?;
    let peer = TransportPeerId::new(server_peer.to_owned()).map_err(anyhow::Error::msg)?;
    let resolved = timeout(ENROLLMENT_P2P_TIMEOUT, p2p.resolve_peer_identity(&peer))
        .await?
        .map_err(anyhow::Error::msg)?
        .context("renewal server has no authenticated identity")?;
    validate_authenticated_server_did(admin_did, resolved.as_ref())?;
    let member_peer = timeout(ENROLLMENT_P2P_TIMEOUT, p2p.local_peer_id())
        .await?
        .map_err(anyhow::Error::msg)?;
    let now = Utc::now();
    let mut intent = gents_protocol::enrollment::RenewalIntent {
        network_id: network_id.to_owned(),
        admin_did: admin_did.to_owned(),
        server_peer: server_peer.to_owned(),
        member_did: identity.did().to_owned(),
        member_peer,
        predecessor_sequence,
        issued_at: now.to_rfc3339_opts(SecondsFormat::Secs, true),
        expires_at: (now
            + chrono::Duration::seconds(
                gents_protocol::enrollment::RENEWAL_INTENT_VALIDITY_SECONDS,
            ))
        .to_rfc3339_opts(SecondsFormat::Secs, true),
        nonce: Uuid::new_v4().simple().to_string(),
        member_sig: Vec::new(),
    };
    intent.member_sig = identity.sign(&intent.signing_payload()).await?;
    intent.validate_at(Utc::now())?;
    let f = |value: &str| escape_graphql_string(value);
    let intent_id = intent.intent_id();
    let signature = bs58::encode(&intent.member_sig).into_string();
    let publisher = super::publisher_field(node)?;
    let mutation = format!(
        r#"mutation {{ create_EnrollmentRenewalIntent(input: {{
        {publisher} initial_reader_did: "{reader}", intent_id: "{}", network_id: "{}", admin_did: "{}", server_peer: "{}",
        member_did: "{}", member_peer: "{}", predecessor_sequence: {},
        issued_at: "{}", expires_at: "{}", nonce: "{}", member_sig: "{}"
    }}) {{ _docID }} }}"#,
        f(&intent_id),
        f(&intent.network_id),
        f(&intent.admin_did),
        f(&intent.server_peer),
        f(&intent.member_did),
        f(&intent.member_peer),
        intent.predecessor_sequence,
        f(&intent.issued_at),
        f(&intent.expires_at),
        f(&intent.nonce),
        f(&signature),
        reader = f(&intent.admin_did)
    );
    let doc_id = publish_candidate_document(
        node,
        &intent.member_did,
        &intent.admin_did,
        "EnrollmentRenewalIntent",
        "enrollment.create_renewal_intent",
        &mutation,
    )
    .await?;
    push_enrollment_document(
        node,
        server_ticket,
        server_peer,
        admin_did,
        "EnrollmentRenewalIntent",
        ("intent_id", &intent_id),
        &doc_id,
    )
    .await?;
    Ok(intent)
}

const REQUEST_FIELDS: &str = "_docID protocol_version request_id request_digest offer_id offer_token challenge network_id admin_did server_peer candidate_did candidate_peer candidate_name candidate_sealing_key candidate_sealing_kem_key candidate_listen candidate_ticket owner_node_did profile client_nonce issued_at expires_at candidate_sig";

/// Author (or reuse) this node's request for `offer_token` and deliver it to
/// the offering server, whose operator then decides it.
pub async fn request_enrollment(
    node: &Arc<EmbeddedNode>,
    identity: &dyn NodeIdentity,
    offer_token: &str,
) -> Result<EnrollmentRequestRecord> {
    request_enrollment_named(node, identity, offer_token, None).await
}

/// [`request_enrollment`] carrying `candidate_name`, the display name the
/// candidate shows its approver. The name is bound into the request digest and
/// signature.
pub async fn request_enrollment_named(
    node: &Arc<EmbeddedNode>,
    identity: &dyn NodeIdentity,
    offer_token: &str,
    candidate_name: Option<String>,
) -> Result<EnrollmentRequestRecord> {
    request_enrollment_fields(
        node,
        identity,
        offer_token,
        CandidateFields {
            name: candidate_name,
            ..Default::default()
        },
    )
    .await
}

/// [`request_enrollment`] naming `sealing_key`, the public half of a
/// one-time hybrid X25519 and ML-KEM-768 key, so an approval can seal
/// what this node receives to it, and `listen`, the address this device's
/// node listens on for the account's other devices. A request this node
/// already made for the offer under another key or address, or none, cannot
/// receive it: that is refused, and the device asks for a new invitation.
pub async fn request_enrollment_sealed_to(
    node: &Arc<EmbeddedNode>,
    identity: &dyn NodeIdentity,
    offer_token: &str,
    sealing_key: Option<EnrollmentSealingKeys>,
    listen: Option<std::net::SocketAddr>,
) -> Result<EnrollmentRequestRecord> {
    request_enrollment_fields(
        node,
        identity,
        offer_token,
        CandidateFields {
            sealing_key,
            listen: listen.map(|address| address.to_string()),
            ..Default::default()
        },
    )
    .await
}

async fn request_enrollment_fields(
    node: &Arc<EmbeddedNode>,
    identity: &dyn NodeIdentity,
    offer_token: &str,
    fields: CandidateFields,
) -> Result<EnrollmentRequestRecord> {
    let name = fields.name.clone();
    let sealing_key = fields.sealing_key.clone();
    let listen = fields.listen.clone();
    let p2p =
        gents_store::node_access::operations(node).context("this node has no P2P transport")?;
    let offer = decode_offer(offer_token).context("decoding server enrollment offer")?;
    verify_enrollment_offer(&p2p, identity, &offer).await?;
    // A sealed pairing request bootstraps a joining device that has not yet
    // initialized the shared home's replicated schema; offer.schema_fingerprint
    // above still enforces enrollment schema compatibility.
    if sealing_key.is_none() {
        verify_offer_live_schema(node, &offer).await?;
    }
    confirm_network_admin_pin(node, &offer).await?;
    let candidate_peer = p2p.local_peer_id().await.map_err(anyhow::Error::msg)?;
    let candidate_ticket = local_enrollment_ticket(&p2p, &candidate_peer).await?;
    let (request, document_id) = match persisted_request(
        node,
        identity,
        &offer,
        offer_token,
        &candidate_peer,
    )
    .await?
    {
        Some(existing) => {
            anyhow::ensure!(
                sealing_key.as_ref().is_none_or(|key| {
                    existing.0.candidate_sealing_key.as_ref() == Some(&key.x25519)
                        && existing.0.candidate_sealing_kem_key.as_ref() == Some(&key.ml_kem)
                }),
                "this invitation was already answered under another sealing key; ask for a new invitation"
            );
            anyhow::ensure!(
                listen.is_none() || existing.0.candidate_listen == listen,
                "this invitation was already answered under another listen address; ask for a new invitation"
            );
            anyhow::ensure!(
                name.is_none() || existing.0.candidate_name == name,
                "this invitation was already answered under another name; ask for a new invitation"
            );
            existing
        }
        None => {
            let request = sign_enrollment_request_sealed_to(
                identity,
                &offer,
                offer_token,
                candidate_peer,
                candidate_ticket,
                fields,
            )
            .await?;
            let document_id = match write_enrollment_request(node, &request).await {
                    Ok(document_id) => document_id,
                    Err(write_error) => {
                        persisted_request(node, identity, &offer, offer_token, &request.candidate_peer)
                            .await?
                            .filter(|(persisted, _)| persisted == &request)
                            .with_context(|| format!("enrollment request commit was not observably recovered after: {write_error:#}"))?
                            .1
                    }
                };
            (request, document_id)
        }
    };
    push_enrollment_request(node, &offer, &request.request_id, &document_id).await?;
    Ok(request)
}

pub async fn verify_offer_live_schema(
    node: &Arc<EmbeddedNode>,
    offer: &EnrollmentOfferRecord,
) -> Result<()> {
    let expected = offer.live_schema_digest.as_str();
    let local = super::read_client_replicated_schema(Arc::clone(node)).await?;
    let actual = gents_protocol::peer_schema::replicated_schema_digest(
        gents_protocol::schemas::REPLICATED_PROTOCOL_COLLECTION_NAMES,
        &local,
    )?;
    anyhow::ensure!(
        gents_protocol::peer_schema::signed_schema_evidence_matches(Some(expected), Some(&actual)),
        "invite's replicated schema does not match this node"
    );
    Ok(())
}

/// Accept only a fresh offer whose ticket, authenticated transport identity
/// and signature all name its admin; leaves the server connected.
pub async fn verify_enrollment_offer(
    p2p: &Arc<dyn P2POperations>,
    identity: &dyn NodeIdentity,
    offer: &EnrollmentOfferRecord,
) -> Result<()> {
    anyhow::ensure!(
        offer.schema_fingerprint == enrollment_schema_fingerprint(),
        "server enrollment schema {} is incompatible with {}",
        offer.schema_fingerprint,
        enrollment_schema_fingerprint()
    );
    anyhow::ensure!(offer.profile == "client", "unsupported enrollment profile");
    validate_fresh_window(&offer.issued_at, &offer.expires_at)?;
    let (ticket_peer, _) = parse_public_peer_addr(&offer.server_ticket)
        .context("server enrollment offer contains an invalid PINC ticket")?;
    anyhow::ensure!(
        ticket_peer.to_string() == offer.server_peer,
        "server enrollment ticket does not match its signed peer ID"
    );
    timeout(
        ENROLLMENT_P2P_TIMEOUT,
        p2p.connect_peer(&offer.server_ticket),
    )
    .await
    .context("timed out connecting to enrollment server")?
    .map_err(anyhow::Error::msg)
    .context("connecting to enrollment server")?;
    let transport_peer = TransportPeerId::new(offer.server_peer.clone())
        .map_err(anyhow::Error::msg)
        .context("validating enrollment server peer ID")?;
    let resolved_server_did = timeout(
        ENROLLMENT_P2P_TIMEOUT,
        p2p.resolve_peer_identity(&transport_peer),
    )
    .await
    .context("timed out authenticating enrollment server identity")?
    .map_err(anyhow::Error::msg)?
    .context("enrollment server has no configured authenticated identity")?;
    validate_authenticated_server_did(&offer.admin_did, resolved_server_did.as_ref())?;
    anyhow::ensure!(
        identity
            .verify(&offer.admin_did, &offer.signing_payload(), &offer.admin_sig)
            .await?,
        "enrollment offer signature is invalid"
    );
    Ok(())
}

pub fn validate_authenticated_server_did(
    expected_admin_did: &str,
    resolved_did: &str,
) -> Result<()> {
    anyhow::ensure!(
        resolved_did == expected_admin_did,
        "authenticated server DID does not match the signed enrollment admin"
    );
    Ok(())
}

pub fn validate_fresh_window(issued_at: &str, expires_at: &str) -> Result<()> {
    validate_fresh_window_at(issued_at, expires_at, Utc::now())
}

fn validate_fresh_window_at(issued_at: &str, expires_at: &str, now: DateTime<Utc>) -> Result<()> {
    let issued = DateTime::parse_from_rfc3339(issued_at)
        .context("parsing offer issued_at")?
        .with_timezone(&Utc);
    let expires = DateTime::parse_from_rfc3339(expires_at)
        .context("parsing offer expires_at")?
        .with_timezone(&Utc);
    match invite_window_error_at(issued, expires, now) {
        None => {}
        Some(InviteWindowError::FromFuture) => {
            anyhow::bail!("enrollment offer is from the future")
        }
        Some(InviteWindowError::Expired) => anyhow::bail!("enrollment offer has expired"),
        Some(InviteWindowError::Reversed) => {
            anyhow::bail!("enrollment offer expires before issuance")
        }
        Some(InviteWindowError::TooLong) => {
            anyhow::bail!("enrollment offer validity window is too long")
        }
    }
    Ok(())
}

pub async fn local_enrollment_ticket(
    p2p: &Arc<dyn P2POperations>,
    candidate_peer: &str,
) -> Result<String> {
    let ticket = timeout(ENROLLMENT_P2P_TIMEOUT, p2p.shareable_address())
        .await
        .context("timed out reading local enrollment ticket")?
        .map_err(anyhow::Error::msg)?
        .context("enrollment candidate has no shareable P2P address")?;
    let (ticket_peer, _) = parse_public_peer_addr(&ticket)
        .context("enrollment candidate produced an invalid shareable PINC ticket")?;
    anyhow::ensure!(
        ticket_peer.to_string() == candidate_peer,
        "enrollment candidate shareable ticket does not match its local peer ID"
    );
    Ok(ticket)
}

pub async fn sign_enrollment_request(
    identity: &dyn NodeIdentity,
    offer: &EnrollmentOfferRecord,
    offer_token: &str,
    candidate_peer: String,
    candidate_ticket: String,
) -> Result<EnrollmentRequestRecord> {
    sign_enrollment_request_with_name(
        identity,
        offer,
        offer_token,
        candidate_peer,
        candidate_ticket,
        None,
    )
    .await
}

pub async fn sign_enrollment_request_with_name(
    identity: &dyn NodeIdentity,
    offer: &EnrollmentOfferRecord,
    offer_token: &str,
    candidate_peer: String,
    candidate_ticket: String,
    candidate_name: Option<String>,
) -> Result<EnrollmentRequestRecord> {
    sign_enrollment_request_sealed_to(
        identity,
        offer,
        offer_token,
        candidate_peer,
        candidate_ticket,
        CandidateFields {
            name: candidate_name,
            ..CandidateFields::default()
        },
    )
    .await
}

/// The optional signed fields a candidate states about itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CandidateFields {
    /// The name the candidate shows its approver.
    pub name: Option<String>,
    /// The public half of a one-time hybrid X25519 and ML-KEM-768 key,
    /// under which an approval may seal what the candidate receives.
    pub sealing_key: Option<EnrollmentSealingKeys>,
    /// The address the candidate's node listens on, written as
    /// [`gents_protocol::enrollment::decode_listen_address`] reads it.
    pub listen: Option<String>,
}

/// Sign a request that states the candidate's optional `fields`.
pub async fn sign_enrollment_request_sealed_to(
    identity: &dyn NodeIdentity,
    offer: &EnrollmentOfferRecord,
    offer_token: &str,
    candidate_peer: String,
    candidate_ticket: String,
    fields: CandidateFields,
) -> Result<EnrollmentRequestRecord> {
    let client_nonce = Uuid::new_v4().simple().to_string();
    let request_id = format!(
        "enroll-{}",
        derive_enrollment_id(
            "gents-enrollment-request-id-v1",
            &[
                &offer.offer_id,
                identity.did(),
                &candidate_peer,
                &client_nonce
            ],
        )
    );
    let (candidate_sealing_key, candidate_sealing_kem_key) = fields
        .sealing_key
        .map_or((None, None), |key| (Some(key.x25519), Some(key.ml_kem)));
    let mut request = EnrollmentRequestRecord {
        protocol_version: ENROLLMENT_PROTOCOL_VERSION,
        request_id,
        request_digest: String::new(),
        offer_id: offer.offer_id.clone(),
        offer_token: offer_token.to_string(),
        challenge: offer.challenge.clone(),
        network_id: offer.network_id.clone(),
        admin_did: offer.admin_did.clone(),
        server_peer: offer.server_peer.clone(),
        candidate_did: identity.did().to_string(),
        candidate_peer,
        candidate_name: fields.name,
        candidate_sealing_key,
        candidate_sealing_kem_key,
        candidate_listen: fields.listen,
        candidate_ticket,
        owner_node_did: offer.owner_node_did.clone(),
        profile: offer.profile.clone(),
        client_nonce,
        issued_at: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
        expires_at: offer.expires_at.clone(),
        candidate_sig: Vec::new(),
    };
    request.request_digest = request.computed_digest();
    request.candidate_sig = identity.sign(&request.signing_payload()).await?;
    request
        .validate_against_offer(offer)
        .context("validating authored enrollment request")?;
    Ok(request)
}

#[derive(Deserialize)]
struct AdminPinRow {
    #[serde(rename = "_docID")]
    doc_id: String,
    network_id: String,
    admin_did: String,
    parent_linked: Option<bool>,
}

/// The admin pins the runtime natively owns, undecoded: the selection
/// `Enrollment.runtimePins` makes for renewal, confirm, the member authority
/// projection and the enrollment listing. Another actor can parent a pin it
/// owns to the runtime's Node, which makes it readable but not the runtime's
/// (`Identity.Operations.foreign_pin_is_runtime_readable_not_owned`).
pub(crate) async fn runtime_admin_pin_rows(
    txn: &ConfigApplyTxn<'_>,
    runtime: &::identity::Did,
    network_id: Option<&str>,
) -> std::result::Result<Vec<serde_json::Value>, ConfigClientError> {
    use gents_protocol::document_query::{
        fields::network_admin_pin as fields, Filter, Query, Selection,
    };
    let mut query = Query::select(
        Selection::doc_id()
            .field(fields::NETWORK_ID)
            .field(fields::ADMIN_DID)
            .field(fields::PARENT_LINKED),
    );
    if let Some(network_id) = network_id {
        query = query.filter(Filter::eq(fields::NETWORK_ID, network_id));
    }
    let response: defra_node::QueryResponse =
        serde_json::from_value(txn.run(&query.render()).await?)?;
    let rows: Vec<serde_json::Value> =
        gents_store::graphql::required_rows(&response, "NetworkAdminPin")?;
    let ids: Vec<String> = rows
        .iter()
        .filter_map(|row| row["_docID"].as_str().map(str::to_owned))
        .collect();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let owners = txn.document_owners("NetworkAdminPin", &ids).await?;
    if owners.len() != ids.len() {
        return Err(ConfigClientError::InvalidOwnerObservation);
    }
    Ok(rows
        .into_iter()
        .filter(|row| {
            owners.iter().any(|owner| {
                row["_docID"].as_str() == Some(owner.doc_id.as_str())
                    && owner.visible
                    && owner.owner.as_ref() == Some(runtime)
            })
        })
        .collect())
}

async fn network_admin_pins(
    access: &ConfigAccess,
    runtime: &::identity::Did,
    network_id: &str,
) -> Result<Vec<AdminPinRow>> {
    let rows = access
        .transact_readonly("enrollment.read_admin_pins", |txn| {
            Box::pin(runtime_admin_pin_rows(txn, runtime, Some(network_id)))
        })
        .await?;
    Ok(rows
        .into_iter()
        .map(serde_json::from_value)
        .collect::<std::result::Result<_, _>>()?)
}

/// Whether the runtime's own pins name `admin_did` as the only admin of
/// `network_id`: `Enrollment.AutoRenewal.mayRequestOffer`.
async fn admin_pinned(node: &Arc<EmbeddedNode>, network_id: &str, admin_did: &str) -> Result<bool> {
    let runtime = ::identity::Did::new(
        node.node_identity_did()
            .context("network admin pin requires the configured runtime identity")?,
    )?;
    let access = ConfigAccess::local_as(node.clone(), runtime.clone());
    let mut state = super::enrollment::EnrollmentState::default();
    state.admin_pins = network_admin_pins(&access, &runtime, network_id)
        .await?
        .into_iter()
        .map(|pin| super::enrollment::NetworkAdminPin {
            network_id: pin.network_id,
            admin_did: pin.admin_did,
        })
        .collect();
    Ok(state.network_admin_pair_pinned(network_id, admin_did))
}

/// Pin the offer's admin as the only admin this candidate accepts for its
/// network; a conflicting existing pin refuses the offer.
pub async fn confirm_network_admin_pin(
    node: &Arc<EmbeddedNode>,
    offer: &EnrollmentOfferRecord,
) -> Result<()> {
    let runtime = identity::Did::new(
        node.node_identity_did()
            .context("network admin pin requires the configured runtime identity")?,
    )?;
    let access = ConfigAccess::local_as(node.clone(), runtime.clone());
    let (network_id, admin_did) = (&offer.network_id, &offer.admin_did);
    let pins = network_admin_pins(&access, &runtime, network_id).await?;
    match pins.as_slice() {
        [pin] if &pin.admin_did == admin_did => {
            if !pin
                .parent_linked
                .context("network admin pin has no publication marker")?
            {
                access
                    .transact_write("enrollment.publish_admin_pin", |txn| {
                        let runtime = &runtime;
                        let doc = &pin.doc_id;
                        Box::pin(async move {
                            gents_store::config_client::maybe_link_deferred_operation_in_txn(
                                txn,
                                "NetworkAdminPin",
                                doc,
                                runtime,
                            )
                            .await?;
                            Ok::<_, anyhow::Error>(())
                        })
                    })
                    .await?;
            }
            return Ok(());
        }
        [pin] => anyhow::bail!(
            "network {network_id} is pinned to admin {}; refusing conflicting admin {admin_did}",
            pin.admin_did
        ),
        [] => {}
        pins => anyhow::bail!(
            "network {network_id} has {} local admin pins; refusing enrollment",
            pins.len()
        ),
    }
    let pin_key = format!(
        "pin-{}",
        derive_enrollment_id("gents-network-admin-pin-v1", &[network_id])
    );
    let mutation = {
        use gents_protocol::document_query::{fields::network_admin_pin as fields, Create, Input};
        Create::new(
            Input::new()
                .set(fields::PIN_KEY, &pin_key)
                .set(fields::NETWORK_ID, network_id)
                .set(fields::ADMIN_DID, admin_did)
                .set(fields::OFFER_ID, &offer.offer_id)
                .set(
                    fields::CONFIRMED_AT,
                    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
                )
                .set(fields::PARENT_LINKED, false),
        )
        .render()
    };
    if let Err(commit_error) = access
        .transact_write("enrollment.create_admin_pin", |txn| {
            let mutation = &mutation;
            let runtime = &runtime;
            Box::pin(async move {
                let response = txn.run(mutation).await?;
                let doc =
                    gents_protocol::graphql::extract_mutation_doc_id(&response, "NetworkAdminPin")?;
                gents_store::config_client::maybe_link_deferred_operation_in_txn(
                    txn,
                    "NetworkAdminPin",
                    &doc,
                    runtime,
                )
                .await?;
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
    {
        let pins = network_admin_pins(&access, &runtime, network_id).await?;
        anyhow::ensure!(
            matches!(pins.as_slice(), [pin] if &pin.admin_did == admin_did),
            "admin pin commit was not observably recovered after: {commit_error:#}"
        );
    }
    Ok(())
}

/// The single request this identity and peer persisted for `offer`, after
/// re-verifying it; a second request would share the offer's challenge.
async fn persisted_request(
    node: &Arc<EmbeddedNode>,
    identity: &dyn NodeIdentity,
    offer: &EnrollmentOfferRecord,
    offer_token: &str,
    candidate_peer: &str,
) -> Result<Option<(EnrollmentRequestRecord, String)>> {
    use gents_protocol::document_query::{
        fields::network_enrollment_request as fields, Filter, Query, Selection,
    };
    let query = Query::select(Selection::owned(REQUEST_FIELDS))
        .filter(Filter::eq(fields::OFFER_ID, &offer.offer_id))
        .filter(Filter::eq(fields::CANDIDATE_DID, identity.did()))
        .filter(Filter::eq(fields::CANDIDATE_PEER, candidate_peer))
        .render();
    let response =
        gents_store::graphql::read_rendered(node, &query, "loading retryable enrollment request")
            .await?;
    let found = rows::<EnrollmentRequestRow>(&response, "NetworkEnrollmentRequest")?;
    let row = match found.as_slice() {
        [] => return Ok(None),
        [row] => row,
        _ => anyhow::bail!(
            "offer {} has multiple local enrollment requests",
            offer.offer_id
        ),
    };
    let request = row.to_record()?;
    anyhow::ensure!(
        request.offer_token == offer_token,
        "persisted enrollment request embeds a different signed offer"
    );
    request.validate_against_offer(offer)?;
    anyhow::ensure!(
        identity
            .verify(
                &request.candidate_did,
                &request.signing_payload(),
                &request.candidate_sig
            )
            .await?,
        "persisted enrollment request signature is invalid"
    );
    Ok(Some((request, row.doc_id.clone())))
}

/// Publish a request authored by the local Node or thin client after the caller
/// verifies the offer's signature and authenticated server identity.
pub async fn write_enrollment_request(
    node: &Arc<EmbeddedNode>,
    request: &EnrollmentRequestRecord,
) -> Result<String> {
    let input = enrollment_request_input_for_publisher(
        request,
        Some(&request.admin_did),
        &super::publisher_field(node)?,
    );
    let mutation =
        format!("mutation {{ create_NetworkEnrollmentRequest(input: {input}) {{ _docID }} }}");
    publish_candidate_document(
        node,
        &request.candidate_did,
        &request.admin_did,
        "NetworkEnrollmentRequest",
        "enrollment.create_request",
        &mutation,
    )
    .await
}

/// Create one candidate-authored enrollment protocol document as the local
/// runtime, link it to the local Node when one is visible and grant the
/// counterpart `reader`, which authenticated document delivery requires.
pub(super) async fn publish_candidate_document(
    node: &Arc<EmbeddedNode>,
    author_did: &str,
    reader_did: &str,
    collection: &'static str,
    operation: &'static str,
    mutation: &str,
) -> Result<String> {
    anyhow::ensure!(
        node.node_identity_did() == Some(author_did),
        "enrollment document author must be the local peer identity"
    );
    gents_store::local::document_acp::ensure_node_publication(node).await?;
    let runtime = identity::Did::new(author_did)?;
    let reader = identity::Did::new(reader_did)?;
    let access = ConfigAccess::local_as(node.clone(), runtime.clone());
    let result = access
        .transact_write(operation, |txn| {
            let runtime = &runtime;
            let reader = &reader;
            Box::pin(async move {
                txn.validate_runtime_actor(runtime)?;
                let query = {
                    use gents_protocol::document_query::{
                        fields::node as node_fields, Filter, Query, Selection,
                    };
                    Query::select(Selection::doc_id())
                        .filter(Filter::eq(node_fields::NODE_DID, runtime.as_str()))
                        .limit(2)
                        .render()
                };
                let nodes = txn.run(&query).await?;
                let nodes = gents_protocol::graphql::graphql_rows_from_response(&nodes, "Node");
                let parent = match nodes.as_slice() {
                    [] => None,
                    [node] => {
                        let parent = node["_docID"]
                            .as_str()
                            .filter(|id| !id.is_empty())
                            .context("enrollment document Node has no document ID")?;
                        let owners = txn.document_owners("Node", &[parent.to_owned()]).await?;
                        anyhow::ensure!(
                            owners.len() == 1 && owners[0].visible && owners[0].owner.is_some(),
                            "enrollment document Node has no visible native owner"
                        );
                        Some(parent)
                    }
                    _ => anyhow::bail!("enrollment document has multiple visible local Nodes"),
                };
                let response = txn.execute(mutation).await?;
                let doc = gents_protocol::graphql::extract_mutation_doc_id(&response, collection)?;
                if let Some(parent) = parent {
                    txn.add_resource_relationship(collection, &doc, "parent", "nodes", parent)
                        .await?;
                }
                txn.add_actor_relationship(collection, &doc, "reader", reader)
                    .await?;
                Ok::<_, anyhow::Error>(doc)
            })
        })
        .await;
    super::enrollment_store::bump_enrollment_projection_epoch(node);
    result
}

pub fn enrollment_request_input(
    request: &EnrollmentRequestRecord,
    initial_reader: Option<&str>,
) -> String {
    enrollment_request_input_for_publisher(request, initial_reader, "")
}

fn enrollment_request_input_for_publisher(
    request: &EnrollmentRequestRecord,
    initial_reader: Option<&str>,
    publisher: &str,
) -> String {
    let initial_reader = initial_reader
        .map(|did| format!("initial_reader_did: \"{}\",", escape_graphql_string(did)))
        .unwrap_or_default();
    let field = |value: &str| escape_graphql_string(value);
    let candidate_sig = bs58::encode(&request.candidate_sig).into_string();
    let candidate_name = request
        .candidate_name
        .as_deref()
        .map(|name| format!("\"{}\"", field(name)))
        .unwrap_or_else(|| "null".to_owned());
    let candidate_sealing_key = request
        .candidate_sealing_key
        .as_deref()
        .map(|key| format!("\"{}\"", field(key)))
        .unwrap_or_else(|| "null".to_owned());
    let candidate_sealing_kem_key = request
        .candidate_sealing_kem_key
        .as_deref()
        .map(|key| format!("\"{}\"", field(key)))
        .unwrap_or_else(|| "null".to_owned());
    let candidate_listen = request
        .candidate_listen
        .as_deref()
        .map(|listen| format!("\"{}\"", field(listen)))
        .unwrap_or_else(|| "null".to_owned());
    format!(
        r#"{{
            {publisher} {initial_reader}
            protocol_version: {},
            request_id: "{}",
            request_digest: "{}",
            offer_id: "{}",
            offer_token: "{}",
            challenge: "{}",
            network_id: "{}",
            admin_did: "{}",
            server_peer: "{}",
            candidate_did: "{}",
            candidate_peer: "{}",
            candidate_name: {},
            candidate_sealing_key: {},
            candidate_sealing_kem_key: {},
            candidate_listen: {},
            candidate_ticket: "{}",
            owner_node_did: "{}",
            profile: "{}",
            client_nonce: "{}",
            issued_at: "{}",
            expires_at: "{}",
            candidate_sig: "{}"
        }}"#,
        request.protocol_version,
        field(&request.request_id),
        field(&request.request_digest),
        field(&request.offer_id),
        field(&request.offer_token),
        field(&request.challenge),
        field(&request.network_id),
        field(&request.admin_did),
        field(&request.server_peer),
        field(&request.candidate_did),
        field(&request.candidate_peer),
        candidate_name,
        candidate_sealing_key,
        candidate_sealing_kem_key,
        candidate_listen,
        field(&request.candidate_ticket),
        field(&request.owner_node_did),
        field(&request.profile),
        field(&request.client_nonce),
        field(&request.issued_at),
        field(&request.expires_at),
        field(&candidate_sig),
    )
}

pub async fn push_enrollment_request(
    node: &Arc<EmbeddedNode>,
    offer: &EnrollmentOfferRecord,
    request_id: &str,
    document_id: &str,
) -> Result<()> {
    push_enrollment_document(
        node,
        &offer.server_ticket,
        &offer.server_peer,
        &offer.admin_did,
        "NetworkEnrollmentRequest",
        ("request_id", request_id),
        document_id,
    )
    .await
}

/// Delivers one enrollment document to `server_peer` over a route that
/// carries it, installing one for the push when the peer's replicator does
/// not.
///
/// External premise: the transport holds one replicator per peer and adding
/// one sets its collections and filters to exactly the ones given. The push
/// holds the peer's replicator, names what it carries beside the document's
/// collection and removes only that collection afterwards, so a renewal toward
/// an enrolled peer leaves its application collections
/// replicating (TLA+ `NativeReplicationRevocation`, `PushKeepsCarried`).
pub(super) async fn push_enrollment_document(
    node: &Arc<EmbeddedNode>,
    server_ticket: &str,
    server_peer: &str,
    admin_did: &str,
    collection: &str,
    filter: (&str, &str),
    document_id: &str,
) -> Result<()> {
    let p2p = gents_store::node_access::operations(node).context("runtime P2P is unavailable")?;
    let admin = super::EmbeddedRemoteP2pAdmin::new(node.clone());
    let held = super::RemoteP2pAdmin::peer_replicators(&admin)
        .hold(server_peer)
        .await;
    let mut conditions = Map::new();
    conditions.insert(filter.0.to_string(), json!({ "_eq": filter.1 }));
    let mut filters = BTreeMap::from([(
        collection.to_string(),
        ReplicationFilter::predicate(conditions),
    )]);
    let mut installed = vec![collection.to_string()];
    let mut carries_collection = false;
    for carried in crate::operations::replication::carried(&admin, Some(held.peer_id()))
        .await
        .context("reading the replicator the enrollment document is pushed beside")?
    {
        let mut carried_filters = carried.filters;
        carried_filters.remove(collection);
        filters
            .extend(super::to_replication_filters(&carried_filters).map_err(anyhow::Error::msg)?);
        for (_, name) in carried.named {
            if name == collection {
                carries_collection = true;
            } else {
                installed.push(name);
            }
        }
    }
    let pushed = vec![P2pDocumentRequest {
        collection: collection.to_string(),
        doc_id: document_id.to_string(),
    }];
    if carries_collection {
        return match timeout(
            ENROLLMENT_P2P_TIMEOUT,
            p2p.push_documents_to_peer(server_peer, pushed),
        )
        .await
        {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => {
                Err(anyhow::Error::msg(error).context("pushing enrollment request to server"))
            }
            Err(_) => Err(anyhow::anyhow!(
                "timed out pushing enrollment request to server"
            )),
        };
    }
    let collections = vec![collection.to_string()];
    let install = timeout(
        ENROLLMENT_P2P_TIMEOUT,
        p2p.add_replicator(
            installed,
            Some(server_ticket),
            filters,
            Vec::new(),
            Some(admin_did),
        ),
    )
    .await;
    let install_error = match install {
        Ok(Ok(())) => None,
        Ok(Err(error)) => Some(
            anyhow::Error::msg(error)
                .context("installing authenticated enrollment bootstrap route"),
        ),
        Err(_) => Some(anyhow::anyhow!(
            "timed out installing authenticated enrollment bootstrap route"
        )),
    };

    let delivery_error = if install_error.is_none() {
        match timeout(
            ENROLLMENT_P2P_TIMEOUT,
            p2p.push_documents_to_peer(server_peer, pushed),
        )
        .await
        {
            Ok(Ok(())) => None,
            Ok(Err(error)) => {
                Some(anyhow::Error::msg(error).context("pushing enrollment request to server"))
            }
            Err(_) => Some(anyhow::anyhow!(
                "timed out pushing enrollment request to server"
            )),
        }
    } else {
        None
    };

    let cleanup_error = match timeout(
        ENROLLMENT_P2P_TIMEOUT,
        p2p.remove_replicator(collections, Some(server_ticket)),
    )
    .await
    {
        Ok(Ok(())) => None,
        Ok(Err(error)) => Some(
            anyhow::Error::msg(error).context("removing authenticated enrollment bootstrap route"),
        ),
        Err(_) => Some(anyhow::anyhow!(
            "timed out removing authenticated enrollment bootstrap route"
        )),
    };

    match (install_error.or(delivery_error), cleanup_error) {
        (None, None) => Ok(()),
        (Some(operation), None) => Err(operation),
        (None, Some(cleanup)) => Err(cleanup),
        (Some(operation), Some(cleanup)) => Err(operation.context(format!(
            "enrollment bootstrap route cleanup also failed: {cleanup:#}"
        ))),
    }
}

#[cfg(test)]
#[path = "enrollment_admin_pin_tests.rs"]
mod admin_pin_tests;
