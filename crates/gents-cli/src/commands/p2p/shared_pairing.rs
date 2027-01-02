use std::io::{BufRead as _, Read as _};
use std::net::SocketAddr;
use std::time::Duration;

use anyhow::{ensure, Context as _, Result};
use chrono::{SecondsFormat, Utc};
use gents_client_ops::access::{resolve_local_pairing_access, LocalOperatorAccess};
use gents_client_ops::init::shared_pairing::{retain_pairing_address, JoiningHome};
use gents_p2p::p2p_reconcile::enrollment_candidate::{
    sign_enrollment_request_sealed_to, validate_fresh_window, CandidateFields,
};
use gents_protocol::enrollment::{
    canonical_domain_payload, decode_offer, derive_decision_id, derive_enrollment_id, encode_offer,
    enrollment_schema_fingerprint, EnrollmentDecisionKind, EnrollmentDecisionRecord,
    EnrollmentOfferRecord, EnrollmentRequestRecord, ENROLLMENT_PROTOCOL_VERSION,
};
use gents_shared_home::device_channel::RemoteDevice;
use gents_shared_home::{DevicePeer as _, HomeDesk, PairingKey};
use gents_store::config_client::ConfigAccess;
use gents_store::identity::NodeIdentity;
use serde::{de::DeserializeOwned, Deserialize, Serialize};

use crate::cli::args::{JoinSharedArgs, PairSharedArgs};

const MAX_MESSAGE: usize = 128 * 1024;
const PAIRING_WINDOW: Duration = Duration::from_secs(600);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Invitation {
    account: identity::Did,
    offer: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Stage {
    Enrolled,
    Restart,
    Reopened,
    Complete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Signer {
    Candidate,
    Active,
}

/// `Enrollment.pairingProgressSigner`.
fn progress_signer(stage: Stage) -> Signer {
    match stage {
        Stage::Enrolled | Stage::Reopened => Signer::Candidate,
        Stage::Restart | Stage::Complete => Signer::Active,
    }
}

/// `Enrollment.pairingProgressAdmitted`.
fn progress_admitted(
    expected: Stage,
    received: Stage,
    request_matches: bool,
    signed_by_expected: bool,
    activation_present: bool,
) -> bool {
    expected == received
        && request_matches
        && signed_by_expected
        && (expected == Stage::Complete) == activation_present
}

impl Stage {
    fn name(self) -> &'static str {
        match self {
            Self::Enrolled => "enrolled",
            Self::Restart => "restart",
            Self::Reopened => "reopened",
            Self::Complete => "complete",
        }
    }
    fn signer(self, request: &EnrollmentRequestRecord) -> &str {
        match progress_signer(self) {
            Signer::Candidate => &request.candidate_did,
            Signer::Active => &request.admin_did,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Activation {
    Eligible,
    Pending,
}

impl Activation {
    fn name(self) -> &'static str {
        match self {
            Self::Eligible => "eligible",
            Self::Pending => "pending",
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Progress {
    stage: Stage,
    request_id: String,
    activation: Option<Activation>,
    signature: Vec<u8>,
}

impl Progress {
    fn payload(&self, request: &EnrollmentRequestRecord) -> Vec<u8> {
        canonical_domain_payload(
            "gents-shared-home-pairing-progress-v1",
            [
                self.stage.name(),
                &self.request_id,
                &request.request_digest,
                &request.candidate_did,
                &request.admin_did,
                self.activation.map_or("", Activation::name),
            ],
        )
    }

    async fn signed(
        stage: Stage,
        request: &EnrollmentRequestRecord,
        signer: &dyn NodeIdentity,
        activation: Option<Activation>,
    ) -> Result<Self> {
        ensure!(
            progress_admitted(
                stage,
                stage,
                true,
                signer.did() == stage.signer(request),
                activation.is_some()
            ),
            "invalid pairing progress signer or activation"
        );
        let mut progress = Self {
            stage,
            request_id: request.request_id.clone(),
            activation,
            signature: Vec::new(),
        };
        progress.signature = signer.sign(&progress.payload(request)).await?;
        Ok(progress)
    }

    async fn verify(
        &self,
        stage: Stage,
        request: &EnrollmentRequestRecord,
        identity: &dyn NodeIdentity,
    ) -> Result<()> {
        let signed = identity
            .verify(
                stage.signer(request),
                &self.payload(request),
                &self.signature,
            )
            .await?;
        ensure!(
            progress_admitted(
                stage,
                self.stage,
                self.request_id == request.request_id,
                signed,
                self.activation.is_some()
            ),
            "invalid shared-home pairing confirmation"
        );
        Ok(())
    }
}

fn decode_message<T>(line: &[u8]) -> Result<T>
where
    T: DeserializeOwned,
{
    ensure!(
        !line.is_empty() && line.len() <= MAX_MESSAGE && line.ends_with(b"\n"),
        "expected one bounded JSON line with a final newline from the other device"
    );
    serde_json::from_slice(line).context("reading shared-home pairing message")
}

#[cfg(unix)]
struct TerminalInput {
    fd: std::os::fd::RawFd,
    original: libc::termios,
}

#[cfg(unix)]
impl TerminalInput {
    fn open(fd: std::os::fd::RawFd) -> std::io::Result<Self> {
        let mut original = std::mem::MaybeUninit::<libc::termios>::uninit();
        if unsafe { libc::tcgetattr(fd, original.as_mut_ptr()) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        let original = unsafe { original.assume_init() };
        let mut reading = original;
        reading.c_lflag &= !(libc::ICANON | libc::ECHO | libc::ISIG);
        reading.c_cc[libc::VMIN] = 1;
        reading.c_cc[libc::VTIME] = 0;
        if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &reading) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self { fd, original })
    }

    fn read_line(&self) -> Result<Vec<u8>> {
        let deadline = std::time::Instant::now() + PAIRING_WINDOW;
        let mut line = Vec::new();
        let mut poll = libc::pollfd {
            fd: self.fd,
            events: libc::POLLIN,
            revents: 0,
        };
        while line.len() <= MAX_MESSAGE {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            ensure!(
                !remaining.is_zero(),
                "timed out waiting for the other device's pairing message"
            );
            let ready = unsafe { libc::poll(&mut poll, 1, remaining.as_millis().max(1) as i32) };
            if ready < 0 {
                let error = std::io::Error::last_os_error();
                if error.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error.into());
            }
            if ready == 0 {
                continue;
            }
            let mut byte = 0u8;
            let count = unsafe { libc::read(self.fd, (&mut byte as *mut u8).cast(), 1) };
            if count < 0 {
                let error = std::io::Error::last_os_error();
                if error.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error.into());
            }
            ensure!(
                count != 0 && byte != 3 && byte != 4,
                "pairing input interrupted"
            );
            line.push(byte);
            if byte == b'\n' {
                break;
            }
        }
        Ok(line)
    }
}

#[cfg(unix)]
impl Drop for TerminalInput {
    fn drop(&mut self) {
        unsafe { libc::tcsetattr(self.fd, libc::TCSANOW, &self.original) };
    }
}

async fn read_message<T>() -> Result<T>
where
    T: DeserializeOwned + Send + 'static,
{
    let (sender, receiver) = nuclei::sync::oneshot::channel();
    #[cfg(unix)]
    let terminal = std::io::IsTerminal::is_terminal(&std::io::stdin());
    #[cfg(not(unix))]
    let terminal = false;
    // A timed-out pipe reader owns only its input buffer, so the caller
    // can drop all account authority and stop the temporary node on timeout.
    std::thread::Builder::new()
        .name("pairing-input".into())
        .spawn(move || {
            let result = (|| -> Result<T> {
                #[cfg(unix)]
                if terminal {
                    let input = TerminalInput::open(libc::STDIN_FILENO)?;
                    return decode_message(&input.read_line()?);
                }
                let stdin = std::io::stdin();
                let mut input = stdin.lock().take((MAX_MESSAGE + 1) as u64);
                let mut line = Vec::new();
                input.read_until(b'\n', &mut line)?;
                decode_message(&line)
            })();
            let _ = sender.send(result);
        })
        .context("starting pairing input reader")?;
    if terminal {
        receiver.await.context("pairing input reader stopped")?
    } else {
        nuclei::time::timeout(PAIRING_WINDOW, receiver)
            .await
            .context("timed out waiting for the other device's pairing message")?
            .context("pairing input reader stopped")?
    }
}

async fn send_message(message: &impl Serialize) -> Result<()> {
    let value = serde_json::to_value(message)?;
    nuclei::task::spawn_blocking(move || crate::print_ndjson(&value)).await
}

fn require_listen(address: SocketAddr) -> Result<()> {
    ensure!(
        !address.ip().is_unspecified() && address.port() != 0,
        "pairing requires a reachable listen address and fixed port"
    );
    Ok(())
}

fn network_id(account: &identity::Did, home: &str) -> String {
    format!("shared-home/{account}/{home}")
}

async fn mint_offer(
    node: &std::sync::Arc<defra_node::Node>,
    signer: &dyn NodeIdentity,
    account: &identity::Did,
    desk: &HomeDesk,
) -> Result<EnrollmentOfferRecord> {
    let p2p = gents_store::node_access::operations(node).context("shared pairing requires PINC")?;
    let server_peer = p2p.local_peer_id().await.map_err(anyhow::Error::msg)?;
    let server_ticket = p2p
        .shareable_address()
        .await
        .map_err(anyhow::Error::msg)?
        .context("no reachable PINC address")?;
    verify_ticket(&server_peer, &server_ticket)?;
    let now = Utc::now();
    let issued_at = now.to_rfc3339_opts(SecondsFormat::Secs, true);
    let expires_at = (now + chrono::Duration::hours(1)).to_rfc3339_opts(SecondsFormat::Secs, true);
    let challenge = uuid::Uuid::new_v4().simple().to_string();
    let network_id = network_id(account, desk.home());
    let offer_id = format!(
        "offer-{}",
        derive_enrollment_id(
            "gents-enrollment-offer-v1",
            &[
                &network_id,
                signer.did(),
                &server_peer,
                &challenge,
                &issued_at
            ]
        )
    );
    let schema = gents_p2p::p2p_reconcile::read_client_replicated_schema(node.clone()).await?;
    let live_schema_digest = gents_protocol::peer_schema::replicated_schema_digest(
        gents_protocol::schemas::REPLICATED_PROTOCOL_COLLECTION_NAMES,
        &schema,
    )?;
    let mut offer = EnrollmentOfferRecord {
        version: ENROLLMENT_PROTOCOL_VERSION,
        offer_id,
        challenge,
        network_id,
        admin_did: signer.did().to_owned(),
        server_peer,
        server_ticket,
        owner_node_did: signer.did().to_owned(),
        profile: "client".into(),
        schema_fingerprint: enrollment_schema_fingerprint(),
        live_schema_digest,
        issued_at,
        expires_at,
        admin_sig: Vec::new(),
    };
    offer.admin_sig = signer.sign(&offer.signing_payload()).await?;
    Ok(offer)
}

fn verify_ticket(peer: &str, ticket: &str) -> Result<()> {
    let (named, addresses) = defra_node::defra_pinc::parse_public_peer_addr(ticket)?;
    ensure!(
        named.as_str() == peer && !addresses.is_empty(),
        "pairing ticket does not name its signed peer and reachable address"
    );
    for address in addresses {
        require_listen(address.as_str().parse()?)?;
    }
    Ok(())
}

async fn verify_offer(
    invitation: &Invitation,
    account: &identity::Did,
    active: &identity::Did,
    identity: &dyn NodeIdentity,
) -> Result<EnrollmentOfferRecord> {
    ensure!(
        &invitation.account == account,
        "invitation names a different account"
    );
    let offer = decode_offer(&invitation.offer)?;
    ensure!(
        offer.admin_did == active.as_str()
            && offer.owner_node_did == active.as_str()
            && offer
                .network_id
                .starts_with(&format!("shared-home/{account}/"))
            && offer.schema_fingerprint == enrollment_schema_fingerprint(),
        "invitation is not from the intended shared home"
    );
    validate_fresh_window(&offer.issued_at, &offer.expires_at)?;
    verify_ticket(&offer.server_peer, &offer.server_ticket)?;
    ensure!(
        identity
            .verify(&offer.admin_did, &offer.signing_payload(), &offer.admin_sig)
            .await?,
        "shared-home invitation signature is invalid"
    );
    Ok(offer)
}

async fn verify_request(
    request: &EnrollmentRequestRecord,
    offer: &EnrollmentOfferRecord,
    token: &str,
    candidate: &identity::Did,
    signer: &dyn NodeIdentity,
) -> Result<()> {
    ensure!(
        request.candidate_did == candidate.as_str() && request.offer_token == token,
        "request does not name the intended candidate and exact invitation"
    );
    validate_fresh_window(&request.issued_at, &request.expires_at)?;
    request.validate_against_offer(offer)?;
    request.sealing_keys(true)?;
    verify_ticket(&request.candidate_peer, &request.candidate_ticket)?;
    require_listen(
        request
            .candidate_listen
            .as_deref()
            .context("request must name the device's Vera listen address")?
            .parse()?,
    )?;
    ensure!(
        signer
            .verify(
                &request.candidate_did,
                &request.signing_payload(),
                &request.candidate_sig
            )
            .await?,
        "candidate's request signature is invalid"
    );
    Ok(())
}

async fn approve(
    request: &EnrollmentRequestRecord,
    sealed: String,
    signer: &dyn NodeIdentity,
    now: chrono::DateTime<Utc>,
) -> Result<EnrollmentDecisionRecord> {
    let mut decision = EnrollmentDecisionRecord {
        protocol_version: ENROLLMENT_PROTOCOL_VERSION,
        decision_id: derive_decision_id(&request.request_id, &request.request_digest),
        request_id: request.request_id.clone(),
        request_digest: request.request_digest.clone(),
        network_id: request.network_id.clone(),
        admin_did: request.admin_did.clone(),
        candidate_did: request.candidate_did.clone(),
        candidate_peer: request.candidate_peer.clone(),
        owner_node_did: request.owner_node_did.clone(),
        decision: EnrollmentDecisionKind::Approved,
        authorization_sequence: 1,
        authorization_expires_at: (now + chrono::Duration::hours(1))
            .to_rfc3339_opts(SecondsFormat::Secs, true),
        decided_at: now.to_rfc3339_opts(SecondsFormat::Secs, true),
        signer_did: signer.did().to_owned(),
        sealed_answer: Some(sealed),
        admin_sig: Vec::new(),
    };
    decision.admin_sig = signer.sign(&decision.signing_payload()).await?;
    decision.validate_against_request(request)?;
    Ok(decision)
}

fn desk(node: &defra_node::Node) -> Result<std::sync::Arc<HomeDesk>> {
    gents_store::node_extension::attached::<HomeDesk>(node)
        .context("this is not a shared Vera home")
}

fn raw_device_key(device_key: &str) -> Result<[u8; 32]> {
    hex::decode(device_key)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("invalid device identity"))
}

async fn await_enrolled(node: &defra_node::Node, device_key: &str) -> Result<()> {
    let raw = raw_device_key(device_key)?;
    let hosted = node.embedded_vera().context("shared Vera home")?;
    nuclei::time::timeout(PAIRING_WINDOW, async {
        let mut interval = nuclei::time::interval(Duration::from_secs(1));
        loop {
            interval.tick().await;
            if hosted
                .device_voter(&raw)
                .await
                .is_ok_and(|record| record.is_some())
            {
                return;
            }
        }
    })
    .await
    .context("the paired voter key was not certified within the pairing window")
}

async fn confirmed_activation(
    node: &std::sync::Arc<defra_node::Node>,
    device_key: &str,
    candidate_ticket: &str,
) -> Result<Activation> {
    let desk = desk(node)?;
    let peer = RemoteDevice::new(
        node,
        desk,
        device_key.to_owned(),
        candidate_ticket.to_owned(),
    );
    let hosted = node.embedded_vera().context("active Vera")?;
    ensure!(
        hosted.is_active().await,
        "the active device changed while pairing"
    );
    ensure!(
        hosted
            .device_voter(&raw_device_key(device_key)?)
            .await?
            .is_some(),
        "the paired voter key is not certified"
    );
    let standing = peer.standing().await?;
    ensure!(!standing.active, "the paired device is not standing by");
    let public = gents_store::local::document_acp::embedded_vera::device_key(device_key)?;
    let eligible = hosted.successor_voter(&public, standing.height).await? == Some(true)
        && standing.takeover_ready;
    Ok(if eligible {
        Activation::Eligible
    } else {
        Activation::Pending
    })
}

async fn verify_loaded_transport(node: &defra_node::Node) -> Result<()> {
    let own = raw_device_key(&desk(node)?.own_key())?;
    let hosted = node.embedded_vera().context("shared Vera home")?;
    let context = hosted.device_transport_context(own).await?;
    let (_, binding) = hosted
        .current_device_transport_evidence(&context)
        .await?
        .context("this device has no certified validator transport")?;
    ensure!(
        hosted.has_device_transport(&binding),
        "this device did not load its certified validator transport"
    );
    Ok(())
}

const PENDING_PAIRING: &str = ".pairing-pending.json";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PendingPairing {
    candidate: identity::Did,
    account: identity::Did,
    device_key: String,
}

fn sync_pairing_directory(data: &std::path::Path) -> Result<()> {
    #[cfg(unix)]
    std::fs::File::open(data)?.sync_all()?;
    Ok(())
}

async fn record_pending(data: &std::path::Path, pending: PendingPairing) -> Result<()> {
    let data = data.to_path_buf();
    nuclei::task::spawn_blocking(move || -> Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(&data)?;
        serde_json::to_writer(file.as_file_mut(), &pending)?;
        file.as_file().sync_all()?;
        file.persist_noclobber(data.join(PENDING_PAIRING))?;
        sync_pairing_directory(&data)
    })
    .await
}

async fn clear_pending(data: &std::path::Path) -> Result<()> {
    let data = data.to_path_buf();
    nuclei::task::spawn_blocking(move || -> Result<()> {
        std::fs::remove_file(data.join(PENDING_PAIRING))?;
        sync_pairing_directory(&data)
    })
    .await
}

fn read_pending(path: &std::path::Path) -> Result<Option<PendingPairing>> {
    const MAX_PENDING: u64 = 16 * 1024;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    ensure!(metadata.is_file(), "pending pairing is not a regular file");
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() <= MAX_PENDING,
        "invalid pending pairing file"
    );
    let mut bytes = Vec::new();
    file.take(MAX_PENDING + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_PENDING,
        "pending pairing file is too large"
    );
    Ok(Some(serde_json::from_slice(&bytes)?))
}

async fn reconcile_pending(
    data: &std::path::Path,
    node: &std::sync::Arc<defra_node::Node>,
    owner: &ConfigAccess,
) -> Result<()> {
    let pending = nuclei::task::spawn_blocking({
        let path = data.join(PENDING_PAIRING);
        move || read_pending(&path)
    })
    .await?;
    if let Some(pending) = pending {
        gents_shared_home::withdraw_unenrolled_device(
            data,
            node,
            owner,
            &pending.account,
            &pending.candidate,
            &pending.device_key,
        )
        .await
        .context("reconciling the interrupted pairing")?;
        clear_pending(data).await?;
    }
    Ok(())
}

async fn initial_pairing(
    resolved: &LocalOperatorAccess,
    candidate: &identity::Did,
) -> Result<(EnrollmentRequestRecord, String)> {
    let node = resolved
        .access
        .local_node()
        .context("the active app must be stopped")?;
    let desk = desk(node)?;
    let account = nuclei::task::spawn_blocking({
        let desk = desk.clone();
        move || desk.shared_account()
    })
    .await?;
    let owner = ConfigAccess::Graphql(resolved.endpoint.clone());
    ensure!(
        owner.signs_as_account(&account),
        "the pairing client must hold the home's account key"
    );
    ensure!(desk.standing().await?.active, "pair from the active device");
    ensure!(
        !candidate.is_wildcard() && candidate.as_str() != resolved.identity.did(),
        "invalid joining device identity"
    );
    let data = gents_service::home_state::default_data_dir(&resolved.home);
    reconcile_pending(&data, node, &owner).await?;
    let scope = nuclei::task::spawn_blocking({
        let data = data.clone();
        let candidate = candidate.clone();
        move || -> Result<_> {
            ensure!(
                !gents_shared_home::recorded_devices(&data)?
                    .iter()
                    .any(|device| device.node == candidate.as_str()),
                "the joining device already belongs to this home"
            );
            gents_store::local::document_acp::recorded_deployment(&data)?
                .and_then(|deployment| deployment.transport)
                .context("the shared home has no transport scope")
        }
    })
    .await?;
    ensure!(
        !owner
            .observe_actor_relationship("AccountDeviceGroup", &scope.group, "member", candidate)
            .await?,
        "the joining device already belongs to this home's device group"
    );
    let offer = mint_offer(node, resolved.identity.as_ref(), &account, &desk).await?;
    let token = encode_offer(&offer)?;
    send_message(&Invitation {
        account: account.clone(),
        offer: token.clone(),
    })
    .await?;
    let request: EnrollmentRequestRecord = read_message().await?;
    verify_request(
        &request,
        &offer,
        &token,
        candidate,
        resolved.identity.as_ref(),
    )
    .await?;
    ensure!(
        !owner
            .observe_actor_relationship("AccountDeviceGroup", &scope.group, "member", candidate)
            .await?,
        "the joining device already belongs to this home's device group"
    );
    let decided_at = Utc::now();
    let device = gents_store::local::document_acp::embedded_vera::new_device()?;
    let key = gents_store::local::document_acp::embedded_vera::transport_key(&device);
    record_pending(
        &data,
        PendingPairing {
            candidate: candidate.clone(),
            account,
            device_key: key.clone(),
        },
    )
    .await?;
    let delivery = async {
        let sealed =
            gents_shared_home::pair_and_seal_device_with_key(&data, node, &owner, &request, device)
                .await?;
        let decision = approve(&request, sealed, resolved.identity.as_ref(), decided_at).await?;
        send_message(&decision).await?;
        let receipt: Progress = read_message().await?;
        receipt
            .verify(Stage::Enrolled, &request, resolved.identity.as_ref())
            .await?;
        await_enrolled(node, &key).await?;
        Ok::<_, anyhow::Error>(key)
    }
    .await;
    match delivery {
        Ok(key) => {
            clear_pending(&data).await?;
            Ok((request, key))
        }
        Err(error) => {
            reconcile_pending(&data, node, &owner)
                .await
                .with_context(|| format!("pairing delivery failed: {error:#}"))?;
            Err(error)
        }
    }
}

async fn stop_operator(resolved: LocalOperatorAccess) -> Result<()> {
    let node = resolved
        .access
        .local_node()
        .context("local pairing runtime")?
        .clone();
    let release = resolved.access.begin_store_release();
    let stopped = node.shutdown().await;
    drop(node);
    drop(resolved);
    if let Some(release) = release {
        release.released().await;
    }
    stopped.context("stopping pairing runtime")?;
    Ok(())
}

fn finish_pairing_step<T>(result: Result<T>, stopped: Result<()>) -> Result<T> {
    if let (Err(_), Err(error)) = (&result, &stopped) {
        tracing::warn!(%error, "could not stop the pairing runtime after pairing failed");
    }
    let value = result?;
    stopped?;
    Ok(value)
}

pub(super) async fn pair(args: PairSharedArgs) -> Result<()> {
    require_listen(args.p2p_listen)?;
    let resolved = resolve_local_pairing_access(&args.home, args.p2p_listen)
        .await?
        .context("stop the active home's app before pairing a backup")?;
    let initial = async {
        let (request, key) = initial_pairing(&resolved, &args.candidate).await?;
        let home = resolved.home.clone();
        let listen = args.p2p_listen;
        nuclei::task::spawn_blocking(move || retain_pairing_address(&home, listen)).await?;
        send_message(
            &Progress::signed(Stage::Restart, &request, resolved.identity.as_ref(), None).await?,
        )
        .await?;
        Ok::<_, anyhow::Error>((request, key))
    }
    .await;
    let stopped = stop_operator(resolved).await;
    let (request, key) = finish_pairing_step(initial, stopped)?;
    let resolved = resolve_local_pairing_access(&args.home, args.p2p_listen)
        .await?
        .context("restart the active home locally to load the certified transport")?;
    let result = async {
        let node = resolved
            .access
            .local_node()
            .context("local pairing runtime")?;
        verify_loaded_transport(node).await?;
        let receipt: Progress = read_message().await?;
        receipt
            .verify(Stage::Reopened, &request, resolved.identity.as_ref())
            .await?;
        let activation = confirmed_activation(node, &key, &request.candidate_ticket).await?;
        send_message(
            &Progress::signed(
                Stage::Complete,
                &request,
                resolved.identity.as_ref(),
                Some(activation),
            )
            .await?,
        )
        .await
    }
    .await;
    let stopped = stop_operator(resolved).await;
    finish_pairing_step(result, stopped)
}

pub(super) async fn join(args: JoinSharedArgs, edge: &edge::Edge) -> Result<()> {
    require_listen(args.p2p_listen)?;
    require_listen(args.vera_listen)?;
    ensure!(
        args.vera_listen.ip() == args.p2p_listen.ip(),
        "the Vera and PINC listeners must use the same local interface"
    );
    ensure!(
        !args.account.is_wildcard() && !args.active.is_wildcard() && args.account != args.active,
        "invalid account or active device identity"
    );
    let joining =
        JoiningHome::prepare(args.home, "backup".to_owned(), &args.account, &args.active).await?;
    let identity = joining.identity();
    let key = PairingKey::generate()?;
    let peer = gents_shared_home::device_hub::device_peer_id(
        edge,
        &joining
            .home()
            .join(gents_store::local::home::P2P_SECRET_KEY_FILE_NAME),
    )
    .await?;
    let candidate_ticket = format!("{peer}@{}", args.p2p_listen);
    send_message(&serde_json::json!({"candidate":identity.did()})).await?;
    let invitation: Invitation = read_message().await?;
    let offer = verify_offer(&invitation, &args.account, &args.active, identity).await?;
    let request = sign_enrollment_request_sealed_to(
        identity,
        &offer,
        &invitation.offer,
        peer,
        candidate_ticket,
        CandidateFields {
            name: None,
            sealing_key: Some(key.public_key()),
            listen: Some(args.vera_listen.to_string()),
        },
    )
    .await?;
    send_message(&request).await?;
    let decision: EnrollmentDecisionRecord = read_message().await?;
    ensure!(
        gents_protocol::enrollment::authorization_lease_is_fresh_at(
            &decision.authorization_expires_at,
            Utc::now()
        ),
        "the pairing approval has expired"
    );
    let pairing =
        gents_shared_home::open_pairing(key, &request, &decision, &args.account, identity).await?;
    ensure!(
        offer.network_id == network_id(&args.account, pairing.consensus_key()),
        "sealed pairing names a different home"
    );
    let device_key = pairing.device_key();
    let joined = joining
        .initialize(
            pairing,
            args.p2p_listen,
            gents_host::args::store_key_custody(args.store_key_custody),
        )
        .await?;
    let result = async {
        await_enrolled(&joined.node, &device_key).await?;
        send_message(&Progress::signed(Stage::Enrolled, &request, joined.identity(), None).await?)
            .await?;
        let restart: Progress = read_message().await?;
        restart
            .verify(Stage::Restart, &request, joined.identity())
            .await?;
        ensure!(
            !desk(&joined.node)?.standing().await?.active,
            "joining device unexpectedly became active"
        );
        Ok::<_, anyhow::Error>(())
    }
    .await;
    if let Err(error) = result {
        if let Err(stop) = joined.node.shutdown().await {
            tracing::warn!(%stop, "could not stop the joining node after pairing failed");
        }
        return Err(error);
    }
    let joined = joined.restart().await?;
    let result = async {
        verify_loaded_transport(&joined.node).await?;
        send_message(&Progress::signed(Stage::Reopened, &request, joined.identity(), None).await?).await?;
        let progress: Progress = read_message().await?;
        progress.verify(Stage::Complete, &request, joined.identity()).await?;
        let standing = desk(&joined.node)?.standing().await?;
        let hosted = joined.node.embedded_vera().context("backup Vera")?;
        ensure!(!standing.active && hosted.device_voter(&raw_device_key(&device_key)?).await?.is_some(), "the backup did not verify its certified voter enrollment");
        let key = gents_store::local::document_acp::embedded_vera::device_key(&device_key)?;
        let eligible = hosted.successor_voter(&key, standing.height).await? == Some(true) && standing.takeover_ready;
        let activation = if eligible { Activation::Eligible } else { Activation::Pending };
        send_message(&serde_json::json!({"joined": true, "device": device_key, "activation": activation,
            "message": if eligible { "The backup is eligible to take over." } else { "The backup is enrolled and must reach the next voter committee before taking over. Resume the active home and allow ordinary writes to advance the epoch." }})).await
    }
    .await;
    let stopped = joined
        .node
        .shutdown()
        .await
        .context("stop the joined backup");
    finish_pairing_step(result, stopped)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_store::identity::KeyIdentity;

    fn joining_destination(home: &std::path::Path) -> Result<(identity::Did, identity::Did)> {
        let account = KeyIdentity::load_or_create(home.join("account.key"), None)?;
        let active = KeyIdentity::load_or_create(home.join("active.key"), None)?;
        Ok((
            identity::Did::new(account.did())?,
            identity::Did::new(active.did())?,
        ))
    }

    #[nuclei::test]
    async fn shared_join_refuses_existing_files_before_creating_identity() -> Result<()> {
        let root = tempfile::tempdir()?;
        let (account, active) = joining_destination(root.path())?;
        let home = tempfile::tempdir()?;
        let file = home.path().join("existing");
        std::fs::write(&file, b"preserve this")?;
        assert!(JoiningHome::prepare(
            home.path().to_path_buf(),
            "backup".into(),
            &account,
            &active
        )
        .await
        .is_err());
        assert_eq!(std::fs::read(&file)?, b"preserve this");
        assert_eq!(std::fs::read_dir(home.path())?.count(), 1);
        Ok(())
    }

    #[nuclei::test]
    async fn interrupted_join_reuses_only_its_prepared_identity() -> Result<()> {
        let root = tempfile::tempdir()?;
        let home = root.path().join("joining");
        let (account, active) = joining_destination(root.path())?;
        let first = JoiningHome::prepare(home.clone(), "backup".into(), &account, &active).await?;
        let did = first.identity().did().to_owned();
        drop(first);
        assert!(
            JoiningHome::prepare(home.clone(), "backup".into(), &active, &account)
                .await
                .is_err()
        );
        let retried =
            JoiningHome::prepare(home.clone(), "backup".into(), &account, &active).await?;
        assert_eq!(retried.identity().did(), did);
        drop(retried);
        std::fs::write(home.join("existing"), b"preserve this")?;
        assert!(
            JoiningHome::prepare(home.clone(), "backup".into(), &account, &active)
                .await
                .is_err()
        );
        assert_eq!(std::fs::read(home.join("existing"))?, b"preserve this");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn pasted_hybrid_pairing_message_survives_a_terminal() -> Result<()> {
        use std::io::Write as _;
        use std::os::fd::{AsRawFd as _, FromRawFd as _};
        let mut master = -1;
        let mut slave = -1;
        let opened = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        ensure!(
            opened == 0,
            "opening pseudo terminal: {}",
            std::io::Error::last_os_error()
        );
        let mut master = unsafe { std::fs::File::from_raw_fd(master) };
        let slave = unsafe { std::fs::File::from_raw_fd(slave) };
        let input = TerminalInput::open(slave.as_raw_fd())?;
        let message = "x".repeat(64 * 1024);
        let line = format!("{}\n", serde_json::to_string(&message)?);
        let writer = std::thread::spawn(move || -> std::io::Result<_> {
            master.write_all(line.as_bytes())?;
            Ok(master)
        });
        assert_eq!(decode_message::<String>(&input.read_line()?)?, message);
        let _master = writer.join().expect("terminal writer panicked")?;
        let original_mode = input.original.c_lflag;
        drop(input);
        let mut restored = std::mem::MaybeUninit::<libc::termios>::uninit();
        ensure!(
            unsafe { libc::tcgetattr(slave.as_raw_fd(), restored.as_mut_ptr()) } == 0,
            "reading restored terminal mode"
        );
        let changed_flags = libc::ICANON | libc::ECHO | libc::ISIG;
        assert_eq!(
            unsafe { restored.assume_init() }.c_lflag & changed_flags,
            original_mode & changed_flags
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn pending_pairing_refuses_symlinks_and_oversized_files() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let target = directory.path().join("target.json");
        let pending = directory.path().join(PENDING_PAIRING);
        std::fs::write(&target, b"{}")?;
        std::os::unix::fs::symlink(&target, &pending)?;
        assert!(read_pending(&pending).is_err());
        std::fs::remove_file(&pending)?;
        std::fs::write(&pending, vec![b' '; 16 * 1024 + 1])?;
        assert!(read_pending(&pending).is_err());
        Ok(())
    }

    #[test]
    fn shared_pairing_progress_matches_the_lean_model() {
        use gents_lean_vocab::families as f;
        f::enrollment_pairing_progress_signer::replay::<Signer, Stage>(|input| {
            progress_signer(input.stage)
        });
        f::enrollment_pairing_progress_admitted::replay::<Stage>(|input| {
            progress_admitted(
                input.expected,
                input.received,
                input.request_matches,
                input.signed_by_expected,
                input.activation_present,
            )
        });
    }

    #[nuclei::test]
    async fn manual_exchange_authenticates_the_exact_invitation_candidate_and_progress(
    ) -> Result<()> {
        let directory = tempfile::tempdir()?;
        let active = KeyIdentity::load_or_create(directory.path().join("active.key"), None)?;
        let candidate = KeyIdentity::load_or_create(directory.path().join("candidate.key"), None)?;
        let account = KeyIdentity::load_or_create(directory.path().join("account.key"), None)?;
        let account = identity::Did::new(account.did())?;
        let active_did = identity::Did::new(active.did())?;
        let candidate_did = identity::Did::new(candidate.did())?;
        let active_peer = defra_node::defra_pinc::peer_id_from_seeds(
            &defra_node::defra_pinc::PeerSeeds::from_arrays([1; 32], [1; 32]),
        )?
        .as_str()
        .to_owned();
        let candidate_peer = defra_node::defra_pinc::peer_id_from_seeds(
            &defra_node::defra_pinc::PeerSeeds::from_arrays([2; 32], [2; 32]),
        )?
        .as_str()
        .to_owned();
        let now = Utc::now();
        let mut offer = EnrollmentOfferRecord {
            version: ENROLLMENT_PROTOCOL_VERSION,
            offer_id: "offer-test".to_owned(),
            challenge: "challenge".to_owned(),
            network_id: network_id(&account, "home"),
            admin_did: active.did().to_owned(),
            server_peer: active_peer.clone(),
            server_ticket: format!("{active_peer}@127.0.0.1:12345"),
            owner_node_did: active.did().to_owned(),
            profile: "client".to_owned(),
            schema_fingerprint: enrollment_schema_fingerprint(),
            live_schema_digest: format!("sha256:{}", "00".repeat(32)),
            issued_at: (now - chrono::Duration::seconds(1))
                .to_rfc3339_opts(SecondsFormat::Secs, true),
            expires_at: (now + chrono::Duration::minutes(10))
                .to_rfc3339_opts(SecondsFormat::Secs, true),
            admin_sig: Vec::new(),
        };
        offer.admin_sig = active.sign(&offer.signing_payload()).await?;
        let token = encode_offer(&offer)?;
        let invitation = Invitation {
            account: account.clone(),
            offer: token.clone(),
        };
        assert_eq!(
            verify_offer(&invitation, &account, &active_did, &candidate).await?,
            offer
        );
        assert!(
            verify_offer(&invitation, &candidate_did, &active_did, &candidate)
                .await
                .is_err()
        );
        assert!(
            verify_offer(&invitation, &account, &candidate_did, &candidate)
                .await
                .is_err()
        );
        let key = PairingKey::generate()?;
        let request = sign_enrollment_request_sealed_to(
            &candidate,
            &offer,
            &token,
            candidate_peer.clone(),
            format!("{candidate_peer}@127.0.0.1:12346"),
            CandidateFields {
                name: None,
                sealing_key: Some(key.public_key()),
                listen: Some("127.0.0.1:12347".into()),
            },
        )
        .await?;
        verify_request(&request, &offer, &token, &candidate_did, &active).await?;
        assert!(
            verify_request(&request, &offer, &token, &active_did, &active)
                .await
                .is_err()
        );
        let mut forged = request.clone();
        forged.candidate_sig[0] ^= 1;
        assert!(
            verify_request(&forged, &offer, &token, &candidate_did, &active)
                .await
                .is_err()
        );
        let progress = Progress::signed(Stage::Restart, &request, &active, None).await?;
        progress
            .verify(Stage::Restart, &request, &candidate)
            .await?;
        assert!(progress
            .verify(Stage::Complete, &request, &candidate)
            .await
            .is_err());
        let mut other_request = request.clone();
        other_request.request_digest = "other".into();
        assert!(progress
            .verify(Stage::Restart, &other_request, &candidate)
            .await
            .is_err());
        let mut forged_progress =
            Progress::signed(Stage::Enrolled, &request, &candidate, None).await?;
        forged_progress.stage = Stage::Restart;
        assert!(forged_progress
            .verify(Stage::Restart, &request, &candidate)
            .await
            .is_err());
        let confirmation = Progress::signed(
            Stage::Complete,
            &request,
            &active,
            Some(Activation::Pending),
        )
        .await?;
        confirmation
            .verify(Stage::Complete, &request, &candidate)
            .await?;
        Ok(())
    }
}
