use std::sync::{Arc, RwLock};

use futures::future::BoxFuture;
use gents_protocol::delegation_audience::{
    change_since, recovery, CredentialAnswer, CredentialRefusal, DelegationAudience,
    HeldAudienceChange, HeldRecord, HomeClock, PresentedCredential, Recovery,
};
use gents_protocol::home_attestation::{HomeNonce, HomeStatusRefusal};

use super::home_status::{self, AuthenticatedHome};
use super::runtime_endpoints::Home;
use super::{ConfigClientError, GraphqlEndpoint, RequestBoundAudience};

/// Reads an endpoint's home's status now, answered to a read carrying
/// `nonce` (`home_attestation::HOME_NONCE_QUERY`); the endpoint keeps what it
/// reports only when the home's node key signed it for that read
/// (`Identity.HeldAudience.reportedOfHome`).
pub trait ResolveAudience: Send + Sync {
    fn resolve<'a>(&'a self, nonce: &'a HomeNonce) -> BoxFuture<'a, Option<serde_json::Value>>;
}

type StatusRead = std::pin::Pin<Box<dyn std::future::Future<Output = Option<Home>> + Send + Sync>>;

/// The device clock a client mints on, in Unix seconds.
#[derive(Clone, Default)]
pub(super) struct DeviceClock(Option<Arc<dyn Fn() -> u64 + Send + Sync>>);

impl DeviceClock {
    pub(super) fn now(&self) -> u64 {
        match &self.0 {
            Some(clock) => clock(),
            None => std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_secs()),
        }
    }
}

/// The audience an endpoint mints for and how it reads it again, shared by
/// its clones, so a refusal one of them recovers from is recovered for all.
#[derive(Clone, Default)]
pub(super) struct HeldAudienceCell(Arc<Held>);

#[derive(Default)]
struct Held {
    /// The audience and clock under one lock, so a credential is minted
    /// from one record, never an audience of one read and a clock of
    /// another.
    record: RwLock<HeldRecord>,
    /// Held from a status read's nonce until what it read is kept, so a
    /// read that started earlier never replaces one that started later
    /// (TLA+ `HeldAudienceReads`).
    reads: nuclei::sync::Mutex<()>,
    resolver: Option<(String, Arc<dyn ResolveAudience>)>,
    device: DeviceClock,
}

/// How long a status read may hold the cell's status lock; an unanswered
/// read keeps nothing.
const STATUS_READ_LIMIT: std::time::Duration = std::time::Duration::from_secs(30);

impl HeldAudienceCell {
    pub(super) fn new(audience: Option<DelegationAudience>) -> Self {
        Self(Arc::new(Held {
            record: RwLock::new(HeldRecord {
                audience,
                clock: None,
            }),
            ..Held::default()
        }))
    }

    /// The audience and clock the endpoint mints from now.
    pub(super) fn record(&self) -> HeldRecord {
        self.0
            .record
            .read()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    }

    /// Whether a non-empty delegation audience is currently recorded, without
    /// cloning it.
    pub(super) fn has_audience(&self) -> bool {
        self.0
            .record
            .read()
            .unwrap_or_else(|poison| poison.into_inner())
            .audience
            .is_some()
    }

    /// What the endpoint mints a delegation at now: its home's clock as it
    /// read it, and its device's clock.
    pub(super) fn minting_clock(&self) -> (Option<HomeClock>, u64) {
        (self.record().clock, self.device_now())
    }

    pub(super) fn device_now(&self) -> u64 {
        self.0.device.now()
    }

    pub(super) async fn reading(&self) -> nuclei::sync::MutexGuard<'_, ()> {
        self.0.reads.lock().await
    }

    /// Keep what the home's own status says, read now, and say what it
    /// changed (`Identity.HeldAudience.observe`).
    pub(super) fn observe(&self, home: &AuthenticatedHome) -> HeldAudienceChange {
        let reported = home.reported();
        let now = self.device_now();
        let mut record = self
            .0
            .record
            .write()
            .unwrap_or_else(|poison| poison.into_inner());
        let read = reported.provider_time.map(|provider_at_read| HomeClock {
            provider_at_read,
            clock_at_read: now,
        });
        let moved =
            gents_protocol::delegation_audience::clock_moved(record.clock.as_ref(), read.as_ref());
        let change = reported
            .audience
            .change_with_clock(record.audience.as_ref(), moved);
        if matches!(
            change,
            HeldAudienceChange::Learned(_)
                | HeldAudienceChange::Changed(_)
                | HeldAudienceChange::Reclocked
        ) {
            record.clock = read;
        } else if change == HeldAudienceChange::Forgotten {
            record.clock = None;
        }
        record.audience = change.clone().held_after(record.audience.take());
        change
    }

    pub(super) fn get(&self) -> Option<DelegationAudience> {
        self.record().audience
    }

    fn resolving(&self, node: String, resolver: Arc<dyn ResolveAudience>) -> Self {
        Self(Arc::new(Held {
            record: RwLock::new(self.record()),
            reads: nuclei::sync::Mutex::new(()),
            resolver: Some((node, resolver)),
            device: self.0.device.clone(),
        }))
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    fn on_device_clock(&self, device: Arc<dyn Fn() -> u64 + Send + Sync>) -> Self {
        Self(Arc::new(Held {
            record: RwLock::new(self.record()),
            reads: nuclei::sync::Mutex::new(()),
            resolver: self.0.resolver.clone(),
            device: DeviceClock(Some(device)),
        }))
    }
}

impl PartialEq for HeldAudienceCell {
    fn eq(&self, other: &Self) -> bool {
        self.get() == other.get()
            && match (&self.0.resolver, &other.0.resolver) {
                (None, None) => true,
                (Some((left_node, left)), Some((right_node, right))) => {
                    left_node == right_node && Arc::ptr_eq(left, right)
                }
                _ => false,
            }
    }
}

impl Eq for HeldAudienceCell {}

impl std::fmt::Debug for HeldAudienceCell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HeldAudienceCell")
            .field("audience", &self.get())
            .field("resolves", &self.0.resolver.is_some())
            .finish()
    }
}

impl GraphqlEndpoint {
    /// Read the status of the home whose node is `node` through `resolver`
    /// when a request is refused for its credential
    /// (`Identity.HeldAudience.resend`).
    pub fn with_audience_resolver(
        mut self,
        node: impl Into<String>,
        resolver: Arc<dyn ResolveAudience>,
    ) -> Self {
        self.delegation_audience = self.delegation_audience.resolving(node.into(), resolver);
        self
    }

    /// Mint on `device`, in Unix seconds, in place of this device's clock.
    #[cfg(any(test, feature = "test-fixtures"))]
    #[doc(hidden)]
    pub fn with_device_clock_for_test(
        mut self,
        device: Arc<dyn Fn() -> u64 + Send + Sync>,
    ) -> Self {
        self.delegation_audience = self.delegation_audience.on_device_clock(device);
        self
    }

    /// The read is boxed so the futures awaiting it carry no nesting of
    /// what it reports.
    fn read_status(&self) -> StatusRead {
        // A task of its own keeps a caller's future `Sync`, as a tool's
        // definition future must be, whatever future the read returns.
        let read = match self.delegation_audience.0.resolver.clone() {
            Some((node, resolver)) => nuclei::spawn(async move {
                let nonce = home_status::fresh_nonce();
                let status = resolver.resolve(&nonce).await?;
                match home_status::authenticate(&status, &node, &nonce)
                    .and_then(|home| home.resolved())
                {
                    Ok(home) => home.map(Ok),
                    Err(refusal) => Some(Err(refusal)),
                }
            }),
            None => {
                let endpoint = self.clone();
                nuclei::spawn(async move { endpoint.fetch_runtime_home().await })
            }
        };
        let abort = read.abort_handle();
        let mut join = read.join();
        Box::pin(async move {
            match nuclei::time::timeout(STATUS_READ_LIMIT, &mut join).await {
                Ok(answered) => answered.ok().flatten(),
                Err(_) => {
                    abort.abort();
                    None
                }
            }
        })
    }

    /// Read the home's status and keep what it reports when it is the
    /// home's; the caller holds the cell's status lock from the read's nonce
    /// until it is kept (TLA+ `HeldAudienceReads`). `None` when no status
    /// could be read.
    async fn read_and_keep(&self) -> Option<Result<HeldAudienceChange, HomeStatusRefusal>> {
        Some(match self.read_status().await? {
            Ok(home) => Ok(self.keep_status(&home).await),
            Err(refusal) => Err(refusal),
        })
    }

    async fn keep_status(&self, home: &AuthenticatedHome) -> HeldAudienceChange {
        match self.delegation_audience.0.resolver {
            Some(_) => self.delegation_audience.observe(home),
            None => self.keep_runtime_status(home).await,
        }
    }

    /// The credential a request minted from `presented` carried.
    pub(super) fn presented_credential(&self, presented: &HeldRecord) -> PresentedCredential {
        if self.delegated_authorization.is_some()
            || self.principal_did.is_none()
            || self.client_signing_capability.is_none()
        {
            PresentedCredential::None
        } else if presented.audience.is_some() {
            PresentedCredential::Delegation
        } else {
            PresentedCredential::IdentityToken
        }
    }

    /// Read the home's status again after its node answered a request this
    /// endpoint minted from `presented` with `answer`, keep the audience and
    /// clock it reports when it is the home's, and say how the record kept
    /// differs from `presented` (`Identity.HeldAudience.changeSince`);
    /// otherwise why the status is not the home's. `None` when the answer
    /// refuses no credential this endpoint presented
    /// (`Identity.HeldAudience.refusalOf`) or no status could be read.
    pub(super) async fn reread_after_refusal(
        &self,
        answer: CredentialAnswer,
        presented: &HeldRecord,
    ) -> Option<(
        CredentialRefusal,
        Result<HeldAudienceChange, HomeStatusRefusal>,
    )> {
        let refusal = CredentialRefusal::of(answer, self.presented_credential(presented));
        if refusal == CredentialRefusal::Other {
            return None;
        }
        let _reading = self.delegation_audience.reading().await;
        let read = self.read_and_keep().await?;
        Some((
            refusal,
            read.map(|_| change_since(presented, &self.delegation_audience.record())),
        ))
    }

    /// The audience this endpoint mints request-bound delegations for, with
    /// the deployment's genesis identity, and the provider's time it issues
    /// them at; the home's status is read again first when the held audience
    /// names no genesis or no clock of its home is held
    /// (`Identity.HeldAudience.rereadBeforeRequestBound`). `None` when the
    /// endpoint mints no delegations.
    pub(super) async fn request_bound_audience(
        &self,
    ) -> Result<Option<RequestBoundAudience>, ConfigClientError> {
        self.runtime_authentication().await?;
        if !self.mints_delegations() {
            return Ok(None);
        }
        let reread = || {
            let record = self.delegation_audience.record();
            gents_protocol::delegation_audience::reread_before_request_bound(
                record.audience.as_ref(),
                record.clock.is_some(),
            )
        };
        if reread() {
            let _reading = self.delegation_audience.reading().await;
            if reread() {
                if let Some(Err(refusal)) = self.read_and_keep().await {
                    return Err(ConfigClientError::HomeStatusUnauthenticated(refusal));
                }
            }
        }
        let record = self.delegation_audience.record();
        let now = self.delegation_audience.device_now();
        match record.audience {
            Some(audience) if audience.genesis_id.is_some() => Ok(Some(RequestBoundAudience {
                audience,
                issued_at: gents_protocol::delegation_audience::issue_at(
                    record.clock.as_ref(),
                    now,
                ),
            })),
            _ => Err(super::DelegationError::AudienceUnavailable.into()),
        }
    }

    /// The provider's time a client dates what it signs at, in Unix seconds
    /// (`Identity.UserDelegation.storedCommandWindow`); the home's status is
    /// read first when this endpoint mints delegations and holds no clock of
    /// its home.
    pub(super) async fn home_time(&self) -> u64 {
        let unclocked =
            || self.mints_delegations() && self.delegation_audience.minting_clock().0.is_none();
        if unclocked() {
            let _reading = self.delegation_audience.reading().await;
            if unclocked() {
                self.read_and_keep().await;
            }
        }
        let (clock, now) = self.delegation_audience.minting_clock();
        gents_protocol::delegation_audience::issue_at(clock.as_ref(), now)
    }

    /// Whether a request this endpoint minted from `presented` and its node
    /// answered with `answer` is to be sent once more, after the home's
    /// status was read again and the audience and clock it reports kept
    /// (`Identity.HeldAudience.recovery`); a status that is not the home's
    /// fails the request.
    pub async fn recovers(
        &self,
        answer: CredentialAnswer,
        presented: &HeldRecord,
    ) -> Result<bool, ConfigClientError> {
        let Some((refusal, read)) = self.reread_after_refusal(answer, presented).await else {
            return Ok(false);
        };
        let (authenticated, record) = match &read {
            Ok(record) => (true, record.clone()),
            Err(_) => (false, HeldAudienceChange::Unchanged),
        };
        match (recovery(false, refusal, authenticated, &record), read) {
            (Recovery::Resend, _) => Ok(true),
            (Recovery::Unauthenticated, Err(refusal)) => {
                Err(ConfigClientError::HomeStatusUnauthenticated(refusal))
            }
            _ => Ok(false),
        }
    }

    /// `recovers` for an answer's HTTP status.
    pub async fn recovers_refusal(
        &self,
        status: net::http::StatusCode,
        presented: &HeldRecord,
    ) -> Result<bool, ConfigClientError> {
        self.recovers(CredentialAnswer::of_status(status.as_u16()), presented)
            .await
    }

    /// Send the request `build` makes, and once more when its refusal is
    /// recovered (`recovers_refusal`).
    pub async fn send_resolving<F>(
        &self,
        build: F,
    ) -> Result<Result<net::http::Response, net::Error>, ConfigClientError>
    where
        F: Fn(&Self) -> Result<net::http::RequestBuilder, ConfigClientError>,
    {
        Ok(self.send_counting_resends(build).await?.response)
    }

    #[inline(never)]
    async fn authenticate_for_send(&self) -> Result<HeldRecord, ConfigClientError> {
        self.runtime_authentication().await?;
        Ok(self.delegation_audience.record())
    }

    #[inline(never)]
    async fn send_and_check_refusal(
        &self,
        request: net::http::RequestBuilder,
        presented: &HeldRecord,
    ) -> Result<(Result<net::http::Response, net::Error>, bool), ConfigClientError> {
        let response = request.send().await;
        let recovered = match &response {
            Ok(answered) => self.recovers_refusal(answered.status(), presented).await?,
            Err(_) => false,
        };
        Ok((response, recovered))
    }

    #[inline(never)]
    async fn send_request(
        request: net::http::RequestBuilder,
    ) -> Result<net::http::Response, net::Error> {
        request.send().await
    }

    /// `send_resolving`, and whether the request was sent once more.
    pub(super) async fn send_counting_resends<F>(&self, build: F) -> Result<Sent, ConfigClientError>
    where
        F: Fn(&Self) -> Result<net::http::RequestBuilder, ConfigClientError>,
    {
        let presented = self.authenticate_for_send().await?;
        let request = build(self)?;
        let (response, recovered) = self.send_and_check_refusal(request, &presented).await?;
        if recovered {
            let presented = self.delegation_audience.record();
            let request = build(self)?;
            Ok(Sent {
                response: Self::send_request(request).await,
                resent: true,
                presented,
            })
        } else {
            Ok(Sent {
                response,
                resent: false,
                presented,
            })
        }
    }
}

/// A request sent through [`GraphqlEndpoint::send_counting_resends`].
pub(super) struct Sent {
    pub(super) response: Result<net::http::Response, net::Error>,
    /// Whether it was sent once more.
    pub(super) resent: bool,
    /// The record its last sending was minted from, or one taken before
    /// it: the record only moves forward, so a record taken earlier differs
    /// from a newer one whenever the one it was minted from does
    /// (`Identity.HeldAudience.changeSince`).
    pub(super) presented: HeldRecord,
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use base64::Engine as _;
    use gents_protocol::delegation_audience::{DelegationAudience, ReportedDelegationAudience};
    use std::sync::Mutex;

    use axum::http::{HeaderMap, StatusCode};

    use crate::config_client::GraphqlEndpoint;
    use crate::test_support::doubles::{
        test_delegation_audience as audience, AudienceForgery as Forgery,
        ContradictoryStatusResolver as Contradictory, ImpostorStatusResolver as Impostor,
        SignedStatusResolver as Status,
    };

    #[nuclei::test]
    async fn a_signed_status_that_contradicts_itself_is_refused_not_read_as_absent() {
        use crate::identity::NodeIdentity as _;
        let node = home_key().await;
        let user = nuclei::task::spawn_blocking(|| {
            crate::test_support::test_identity("contradicted-user")
        })
        .join()
        .await
        .unwrap();
        let home = node.did().to_owned();
        let status = Arc::new(Contradictory {
            node,
            reads: AtomicUsize::new(0),
        });
        let held = DelegationAudience {
            genesis_id: Some("0x02".into()),
            ..audience(2)
        };
        let endpoint =
            GraphqlEndpoint::as_principal("http://127.0.0.1:1/api/v0/graphql", user.did())
                .with_client_signing_capability(user.client_signing_capability().unwrap())
                .unwrap()
                .with_reported_delegation_audience(ReportedDelegationAudience::Named(held))
                .unwrap()
                .with_audience_resolver(home, status.clone());
        let refused = endpoint.request_bound_audience().await;
        assert!(
            matches!(
                refused,
                Err(
                    crate::config_client::ConfigClientError::HomeStatusUnauthenticated(
                        gents_protocol::home_attestation::HomeStatusRefusal::Contradictory
                    )
                )
            ),
            "{refused:?}"
        );
        assert_eq!(status.reads.load(Ordering::SeqCst), 1);
        assert!(refused
            .unwrap_err()
            .to_string()
            .contains("update Gents on the home"));
    }

    async fn home_key() -> crate::identity::KeyIdentity {
        nuclei::task::spawn_blocking(|| crate::test_support::test_identity("held-home"))
            .join()
            .await
            .unwrap()
    }

    fn presented_for(headers: &HeaderMap) -> Option<u64> {
        let bearer = headers.get("authorization")?.to_str().ok()?;
        let token = bearer.strip_prefix("Bearer ")?;
        let claims = token.split('.').nth(1)?;
        let claims: serde_json::Value = serde_json::from_slice(
            &base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(claims)
                .ok()?,
        )
        .ok()?;
        claims["aud"].as_str()?.strip_prefix("vera:")?.parse().ok()
    }

    /// A node that takes only a delegation for its deployment: 401 to an
    /// identity token, 403 to a delegation for another deployment.
    struct Node {
        url: String,
        presented: Arc<Mutex<Vec<Option<u64>>>>,
        _server: Option<nuclei::Task<()>>,
    }

    impl Node {
        fn presented(&self) -> Vec<Option<u64>> {
            self.presented.lock().unwrap().clone()
        }
    }

    async fn node_taking(deployment: u64) -> Node {
        let presented = Arc::new(Mutex::new(Vec::new()));
        let seen = presented.clone();
        let router = axum::Router::new().fallback(move |headers: HeaderMap| {
            let seen = seen.clone();
            async move {
                let audience = presented_for(&headers);
                seen.lock().unwrap().push(audience);
                match audience {
                    Some(presented) if presented == deployment => (
                        StatusCode::OK,
                        axum::Json(serde_json::json!({"data": {"Node": []}})),
                    ),
                    Some(_) => (StatusCode::FORBIDDEN, axum::Json(serde_json::json!({}))),
                    None => (StatusCode::UNAUTHORIZED, axum::Json(serde_json::json!({}))),
                }
            }
        });
        let (address, server) = crate::test_support::spawn_test_router(router).await;
        Node {
            url: format!("http://{address}/api/v0/graphql"),
            presented,
            _server: Some(server),
        }
    }

    async fn endpoint(
        server: &Node,
        held: ReportedDelegationAudience,
        status: &Arc<Status>,
    ) -> GraphqlEndpoint {
        let user = nuclei::task::spawn_blocking(|| crate::test_support::test_identity("held-user"))
            .join()
            .await
            .unwrap();
        let capability = crate::identity::NodeIdentity::client_signing_capability(&user).unwrap();
        GraphqlEndpoint::as_principal(&server.url, capability.did())
            .with_client_signing_capability(capability)
            .unwrap()
            .with_reported_delegation_audience(held)
            .unwrap()
            .with_audience_resolver(
                crate::identity::NodeIdentity::did(&status.node),
                status.clone(),
            )
    }

    async fn status(reports: ReportedDelegationAudience) -> Arc<Status> {
        Arc::new(Status {
            node: home_key().await,
            reports,
            provider_time: None,
            reads: AtomicUsize::new(0),
        })
    }

    #[nuclei::test]
    async fn a_status_the_home_did_not_sign_changes_no_record_and_mints_nothing() {
        for forgery in [Forgery::Unsigned, Forgery::OtherKey, Forgery::Replayed] {
            for held in [None, Some(audience(1))] {
                let server = node_taking(2).await;
                let impostor = Arc::new(Impostor {
                    home: home_key().await,
                    other: home_key().await,
                    forgery,
                    reports: audience(2),
                    reads: AtomicUsize::new(0),
                });
                let user = nuclei::task::spawn_blocking(|| {
                    crate::test_support::test_identity("held-user")
                })
                .join()
                .await
                .unwrap();
                let capability =
                    crate::identity::NodeIdentity::client_signing_capability(&user).unwrap();
                let endpoint = GraphqlEndpoint::as_principal(&server.url, capability.did())
                    .with_client_signing_capability(capability)
                    .unwrap()
                    .with_reported_delegation_audience(match &held {
                        Some(audience) => ReportedDelegationAudience::Named(audience.clone()),
                        None => ReportedDelegationAudience::Absent,
                    })
                    .unwrap()
                    .with_audience_resolver(
                        crate::identity::NodeIdentity::did(&impostor.home),
                        impostor.clone(),
                    );
                let answered = super::super::graphql::query_with_options(
                    &endpoint,
                    "query { Node { _docID } }",
                    None,
                    gents_protocol::graphql::GraphqlRequestOptions {
                        max_attempts: 1,
                        ..Default::default()
                    },
                )
                .await;
                assert!(
                    matches!(
                        answered,
                        Err(crate::config_client::ConfigClientError::HomeStatusUnauthenticated(_))
                    ),
                    "{forgery:?} {held:?}: {answered:?}"
                );
                assert_eq!(impostor.reads.load(Ordering::SeqCst), 1);
                assert_eq!(
                    server.presented(),
                    vec![held.as_ref().map(|audience| audience.deployment)],
                    "{forgery:?}: nothing is minted for the audience the home did not sign"
                );
                assert_eq!(endpoint.delegation_audience.get(), held, "{forgery:?}");
            }
        }
    }

    async fn query(endpoint: &GraphqlEndpoint) -> bool {
        super::super::graphql::query_with_options(
            endpoint,
            "query { Node { _docID } }",
            None,
            gents_protocol::graphql::GraphqlRequestOptions {
                max_attempts: 1,
                ..Default::default()
            },
        )
        .await
        .is_ok()
    }

    #[nuclei::test]
    async fn a_client_that_knew_no_audience_learns_it_from_the_refusal() {
        let server = node_taking(1).await;
        let status = status(ReportedDelegationAudience::Named(audience(1))).await;
        let endpoint = endpoint(&server, ReportedDelegationAudience::Absent, &status).await;
        assert!(query(&endpoint).await);
        assert_eq!(server.presented().len(), 2);
        assert!(endpoint.clone().mints_delegations(), "its clones keep it");
    }

    #[nuclei::test]
    async fn a_client_recovers_from_a_restart_under_another_audience() {
        let server = node_taking(2).await;
        let status = status(ReportedDelegationAudience::Named(audience(2))).await;
        let endpoint = endpoint(
            &server,
            ReportedDelegationAudience::Named(audience(1)),
            &status,
        )
        .await;
        assert!(query(&endpoint).await);
        assert_eq!(server.presented(), vec![Some(1), Some(2)]);
    }

    #[nuclei::test]
    async fn a_refusal_the_status_does_not_change_is_sent_once() {
        for (node, held, reports) in [
            (
                2,
                ReportedDelegationAudience::Absent,
                ReportedDelegationAudience::Absent,
            ),
            (
                2,
                ReportedDelegationAudience::Named(audience(1)),
                ReportedDelegationAudience::Named(audience(1)),
            ),
            (
                2,
                ReportedDelegationAudience::Absent,
                ReportedDelegationAudience::Unavailable,
            ),
        ] {
            let server = node_taking(node).await;
            let status = status(reports).await;
            let endpoint = endpoint(&server, held, &status).await;
            assert!(!query(&endpoint).await);
            assert_eq!(server.presented().len(), 1);
            assert_eq!(status.reads.load(Ordering::SeqCst), 1);
        }
    }

    /// A node whose transactions outlive no restart: it opens one for any
    /// caller and refuses a statement inside it that presents a delegation
    /// for another deployment, as the runtime that replaced it would.
    async fn transacting_node(deployment: u64) -> Node {
        let presented = Arc::new(Mutex::new(Vec::new()));
        let seen = presented.clone();
        let router = axum::Router::new().fallback(
            move |method: axum::http::Method, uri: axum::http::Uri, headers: HeaderMap| {
                let seen = seen.clone();
                async move {
                    let ok = |body| (StatusCode::OK, axum::Json(body));
                    if uri.path().ends_with("/tx") {
                        return ok(serde_json::json!({"id": 7}));
                    }
                    if uri.path().contains("/tx/") || method == axum::http::Method::DELETE {
                        return ok(serde_json::json!({}));
                    }
                    let audience = presented_for(&headers);
                    seen.lock().unwrap().push(audience);
                    if audience == Some(deployment) {
                        ok(serde_json::json!({"data": {"Node": []}}))
                    } else {
                        (StatusCode::FORBIDDEN, axum::Json(serde_json::json!({})))
                    }
                }
            },
        );
        let (address, server) = crate::test_support::spawn_test_router(router).await;
        Node {
            url: format!("http://{address}/api/v0/graphql"),
            presented,
            _server: Some(server),
        }
    }

    async fn transact(endpoint: GraphqlEndpoint) -> (bool, usize) {
        let runs = AtomicUsize::new(0);
        let access = crate::config_client::ConfigAccess::Graphql(endpoint);
        let committed = access
            .transact_readonly("held_audience.unit", |txn| {
                runs.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move {
                    txn.execute("query { Node { _docID } }").await?;
                    Ok::<_, crate::config_client::ConfigClientError>(())
                })
            })
            .await
            .is_ok();
        (committed, runs.load(Ordering::SeqCst))
    }

    #[nuclei::test]
    async fn a_transaction_refused_after_a_restart_runs_again_whole_once() {
        let server = transacting_node(2).await;
        let status = status(ReportedDelegationAudience::Named(audience(2))).await;
        let endpoint = endpoint(
            &server,
            ReportedDelegationAudience::Named(audience(1)),
            &status,
        )
        .await;
        assert_eq!(transact(endpoint).await, (true, 2));
        assert_eq!(server.presented(), vec![Some(1), Some(2)]);
    }

    #[nuclei::test]
    async fn a_transaction_whose_refusal_the_status_does_not_change_runs_once() {
        for reports in [
            ReportedDelegationAudience::Named(audience(1)),
            ReportedDelegationAudience::Absent,
            ReportedDelegationAudience::Unavailable,
        ] {
            let server = transacting_node(2).await;
            let status = status(reports).await;
            let endpoint = endpoint(
                &server,
                ReportedDelegationAudience::Named(audience(1)),
                &status,
            )
            .await;
            assert_eq!(transact(endpoint).await, (false, 1));
            assert_eq!(status.reads.load(Ordering::SeqCst), 1);
        }
    }

    #[nuclei::test]
    async fn a_transaction_whose_home_status_is_not_signed_fails_saying_so_and_runs_once() {
        for forgery in [Forgery::Unsigned, Forgery::OtherKey, Forgery::Replayed] {
            let server = transacting_node(2).await;
            let impostor = Arc::new(Impostor {
                home: home_key().await,
                other: home_key().await,
                forgery,
                reports: audience(2),
                reads: AtomicUsize::new(0),
            });
            let user =
                nuclei::task::spawn_blocking(|| crate::test_support::test_identity("held-user"))
                    .join()
                    .await
                    .unwrap();
            let capability =
                crate::identity::NodeIdentity::client_signing_capability(&user).unwrap();
            let endpoint = GraphqlEndpoint::as_principal(&server.url, capability.did())
                .with_client_signing_capability(capability)
                .unwrap()
                .with_reported_delegation_audience(ReportedDelegationAudience::Named(audience(1)))
                .unwrap()
                .with_audience_resolver(
                    crate::identity::NodeIdentity::did(&impostor.home),
                    impostor.clone(),
                );
            let runs = AtomicUsize::new(0);
            let committed = crate::config_client::ConfigAccess::Graphql(endpoint.clone())
                .transact_readonly("held_audience.unsigned", |txn| {
                    runs.fetch_add(1, Ordering::SeqCst);
                    Box::pin(async move {
                        txn.execute("query { Node { _docID } }").await?;
                        Ok::<_, crate::config_client::ConfigClientError>(())
                    })
                })
                .await;
            assert!(
                matches!(
                    committed,
                    Err(crate::config_client::ConfigClientError::HomeStatusUnauthenticated(_))
                ),
                "{forgery:?}: {committed:?}"
            );
            assert_eq!(runs.load(Ordering::SeqCst), 1, "{forgery:?}");
            assert_eq!(server.presented(), vec![Some(1)], "{forgery:?}");
            assert_eq!(endpoint.delegation_audience.get(), Some(audience(1)));
        }
    }

    #[nuclei::test]
    async fn a_transaction_refused_again_is_run_only_twice() {
        let server = transacting_node(3).await;
        let status = status(ReportedDelegationAudience::Named(audience(2))).await;
        let endpoint = endpoint(
            &server,
            ReportedDelegationAudience::Named(audience(1)),
            &status,
        )
        .await;
        assert_eq!(transact(endpoint).await, (false, 2));
    }

    async fn edge_answering(body: serde_json::Value) -> (String, nuclei::Task<()>) {
        let router = axum::Router::new().fallback(move || {
            let body = body.clone();
            async move { (StatusCode::UNAUTHORIZED, axum::Json(body)) }
        });
        let (address, server) = crate::test_support::spawn_test_router(router).await;
        (format!("http://{address}/api/v0/graphql"), server)
    }

    #[nuclei::test]
    async fn an_identity_token_the_edge_refuses_is_told_as_an_update_of_gents() {
        for (body, update) in [
            (
                serde_json::json!({
                    "code": gents_protocol::delegation_audience::DELEGATION_REQUIRED_CODE,
                    "error": "refused",
                }),
                true,
            ),
            (serde_json::json!({ "error": "refused" }), false),
        ] {
            let (url, _server) = edge_answering(body).await;
            let server = Node {
                url,
                presented: Arc::default(),
                _server: Some(_server),
            };
            let status = status(ReportedDelegationAudience::Absent).await;
            let endpoint = endpoint(&server, ReportedDelegationAudience::Absent, &status).await;
            let told = crate::config_client::post_graphql(&endpoint, "query { Node { _docID } }")
                .await
                .unwrap_err()
                .to_string();
            assert_eq!(
                told == crate::local::document_acp::DocumentAcpError::DelegationRequired
                    .to_string(),
                update,
                "{told}"
            );
            assert_eq!(told.contains("Next:"), !update, "{told}");
        }
    }

    #[nuclei::test]
    async fn a_second_refusal_is_told() {
        let server = node_taking(3).await;
        let status = status(ReportedDelegationAudience::Named(audience(2))).await;
        let endpoint = endpoint(
            &server,
            ReportedDelegationAudience::Named(audience(1)),
            &status,
        )
        .await;
        assert!(!query(&endpoint).await);
        assert_eq!(server.presented().len(), 2);
    }

    fn claim(headers: &HeaderMap, name: &str) -> Option<u64> {
        let bearer = headers.get("authorization")?.to_str().ok()?;
        let claims = bearer.strip_prefix("Bearer ")?.split('.').nth(1)?;
        let claims: serde_json::Value = serde_json::from_slice(
            &base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(claims)
                .ok()?,
        )
        .ok()?;
        claims[name].as_u64()
    }

    /// A node whose clock is `provider_time`: it refuses a mutation whose
    /// delegation does not hold then with DefraDB's window refusal, and
    /// records each delegation's expiry.
    async fn node_at(
        provider_time: u64,
    ) -> (String, Arc<Mutex<Vec<Option<u64>>>>, nuclei::Task<()>) {
        let expiries = Arc::new(Mutex::new(Vec::new()));
        let seen = expiries.clone();
        let router = axum::Router::new().fallback(move |headers: HeaderMap| {
            let seen = seen.clone();
            async move {
                let expires = claim(&headers, "exp");
                seen.lock().unwrap().push(expires);
                let holds = claim(&headers, "nbf").is_some_and(|nbf| nbf <= provider_time)
                    && expires.is_some_and(|exp| provider_time <= exp);
                axum::Json(if holds {
                    serde_json::json!({"data": {"create_Node": [{"_docID": "bae-1"}]}})
                } else {
                    serde_json::json!({"errors": [{
                        "message": "verified write refused",
                        "extensions": {
                            "code": gents_protocol::delegation_audience::DELEGATION_OUTSIDE_WINDOW_CODE,
                            "providerTime": provider_time,
                        },
                    }]})
                })
            }
        });
        let (address, server) = crate::test_support::spawn_test_router(router).await;
        (format!("http://{address}/api/v0/graphql"), expiries, server)
    }

    #[nuclei::test]
    async fn a_delegation_refused_for_its_window_is_minted_again_at_the_home_clock() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let provider_time = now + 600;
        let (url, expiries, _server) = node_at(provider_time).await;
        let status = Arc::new(Status {
            node: home_key().await,
            reports: ReportedDelegationAudience::Named(audience(1)),
            provider_time: Some(provider_time),
            reads: AtomicUsize::new(0),
        });
        let server = Node {
            url,
            presented: Arc::default(),
            _server: Some(_server),
        };
        let endpoint = endpoint(
            &server,
            ReportedDelegationAudience::Named(audience(1)),
            &status,
        )
        .await;
        let created = super::super::graphql::auto_commit(
            &endpoint,
            "mutation { create_Node(input: {}) { _docID } }",
            None,
        )
        .await;
        assert!(created.is_ok(), "{created:?}");
        assert_eq!(status.reads.load(Ordering::SeqCst), 1);
        let expiries = expiries.lock().unwrap().clone();
        assert_eq!(expiries.len(), 2);
        assert!(expiries[1].unwrap() >= provider_time + 120, "{expiries:?}");
    }
}

#[cfg(test)]
mod ordering_tests;
