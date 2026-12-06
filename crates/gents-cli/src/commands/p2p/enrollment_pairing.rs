use anyhow::{ensure, Context, Result};
use gents_host::http::enrollment_pairing::{
    FinishPairingCall, PairingAuthorization, PairingOutcome, PairingRequest, PairingRequestQuery,
    PreparePairingCall, FINISH_PATH, PREPARE_PATH, REQUEST_PATH,
};
use gents_host::http_client::endpoint_get_json;
use gents_protocol::enrollment::{decode_offer, MAX_ENROLLMENT_AUTHORIZATION_LEASE_SECONDS};
use gents_service::home_state::resolve_graphql_endpoint;
use gents_store::config_client::ConfigAccess;
use gents_store::identity::verify_did_signature;
use gents_store::local::document_acp::PairingChallenge;

use crate::cli::args::PairDeviceArgs;

pub(super) async fn pair_device(args: PairDeviceArgs) -> Result<()> {
    let enrollment = args.enrollment;
    ensure!(
        (1..=MAX_ENROLLMENT_AUTHORIZATION_LEASE_SECONDS).contains(&enrollment.lease_seconds),
        "invalid pairing authorization lease"
    );
    let endpoint =
        resolve_graphql_endpoint(enrollment.graphql.as_deref(), enrollment.home.as_deref()).await?;
    let owner = ConfigAccess::Graphql(endpoint.clone());
    let account = owner
        .client_held_signer_did()
        .context("Connect from the client that holds the shared home's account key.")?;
    let account = identity::Did::new(account)?;
    let status = reqwest::Url::parse(&gents::client_runtime::runtime_status_url(endpoint.url())?)?;
    let base = status
        .path()
        .strip_suffix("/status")
        .context("invalid runtime URL")?;
    let at = |path: &str| {
        let mut url = status.clone();
        url.set_path(&format!("{base}{path}"));
        url
    };
    let client = tokio::task::spawn_blocking(|| {
        gents_protocol::graphql::store_http_client_builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
    })
    .await??;
    let query = PairingRequestQuery {
        request_id: enrollment.request_id,
    };
    let PairingRequest {
        request,
        can_resume,
        group,
    } = endpoint_get_json(&endpoint, |endpoint| {
        endpoint.authorize(client.get(at(REQUEST_PATH)).query(&query))
    })
    .await?;
    ensure!(
        request.request_id == query.request_id && request.candidate_did == args.device.as_str(),
        "the enrollment does not belong to the selected device"
    );
    let offer = decode_offer(&request.offer_token)?;
    request.validate_against_offer(&offer)?;
    ensure!(
        verify_did_signature(&offer.admin_did, &offer.signing_payload(), &offer.admin_sig)?
            && verify_did_signature(
                &request.candidate_did,
                &request.signing_payload(),
                &request.candidate_sig,
            )?,
        "invalid pairing request signature"
    );

    let authorization = if can_resume {
        PairingAuthorization::Recorded {
            request_id: request.request_id,
            request_digest: request.request_digest,
        }
    } else {
        if let Some(device) = &args.replace_device {
            crate::shared_home::remove_shared_device(&owner, &group, device.as_str())
                .await
                .with_context(|| format!("revoking the device being replaced, {device}"))?;
        }
        let audience = owner
            .request_bound_audience()
            .await?
            .context("The runtime has no verified Vera deployment.")?;
        let document = owner
            .set_shared_device_membership(&group, &args.device, true)
            .await?;
        let registration = owner
            .device_registration_evidence(&args.device, &document)
            .await?;
        let prepare = PreparePairingCall {
            request_id: request.request_id.clone(),
            request_digest: request.request_digest.clone(),
            registration,
        };
        let challenge: PairingChallenge = endpoint_get_json(&endpoint, |endpoint| {
            endpoint.authorize(client.post(at(PREPARE_PATH)).json(&prepare))
        })
        .await?;
        PairingAuthorization::Signed(
            challenge
                .approve(&owner, &account, &audience.audience, &request)
                .await?,
        )
    };
    let finish = FinishPairingCall {
        authorization,
        lease_seconds: enrollment.lease_seconds,
    };
    let result: PairingOutcome = endpoint_get_json(&endpoint, |endpoint| {
        endpoint.authorize(client.post(at(FINISH_PATH)).json(&finish))
    })
    .await?;
    crate::print_json(&result)
}
