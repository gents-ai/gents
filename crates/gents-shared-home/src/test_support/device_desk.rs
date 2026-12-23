//! A device the channel between a home's devices serves, which keeps its
//! transport key in memory, lists the keys it is given and counts what it
//! was asked to do.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use crate::{
    sign_letter, ApprovalError, DocumentAcpError, RelayedAddress, Standing, TakeOverError,
};
use vera_embedded::{
    DeviceApproval, HybridDeviceApproval, HybridRpcRoute, HybridTermCertificate, TermCertificate,
    TermChange,
};

use crate::device_channel::Desk;

/// A device of the home `home` under the transport key whose seed is
/// `seed`.
pub struct MemoryDesk {
    seed: [u8; 32],
    home: String,
    listed: Mutex<Vec<String>>,
    incumbent: Mutex<Option<String>>,
    nonces_path: Option<std::path::PathBuf>,
    unconfirmed_takeover: std::sync::atomic::AtomicBool,
    hybrid_term: Mutex<Option<TermChange>>,
    pub refreshed_addresses: Mutex<Vec<(String, String, String, u64)>>,
    held_addresses: Mutex<Vec<RelayedAddress>>,
    pub approvals: AtomicUsize,
    pub takeovers: AtomicUsize,
}

impl MemoryDesk {
    pub fn new(seed: u8, home: &str) -> Self {
        Self {
            seed: [seed; 32],
            home: home.to_owned(),
            listed: Mutex::new(Vec::new()),
            incumbent: Mutex::new(None),
            nonces_path: None,
            unconfirmed_takeover: std::sync::atomic::AtomicBool::new(false),
            hybrid_term: Mutex::new(None),
            refreshed_addresses: Mutex::default(),
            held_addresses: Mutex::default(),
            approvals: AtomicUsize::new(0),
            takeovers: AtomicUsize::new(0),
        }
    }

    pub fn with_nonces_path(mut self, path: std::path::PathBuf) -> Self {
        self.nonces_path = Some(path);
        self
    }

    pub fn set_unconfirmed_takeover(&self, unconfirmed: bool) {
        self.unconfirmed_takeover
            .store(unconfirmed, Ordering::SeqCst);
    }

    pub fn set_incumbent(&self, key: &str) {
        *self.incumbent.lock().expect("incumbent") = Some(key.to_owned());
    }

    /// List the device with transport key `key`.
    pub fn list(&self, key: &str) {
        self.listed.lock().expect("listed").push(key.to_owned());
    }

    /// Hold `address` of another device, to relay to a device that refreshes
    /// its own.
    pub fn hold_address(&self, address: RelayedAddress) {
        self.held_addresses.lock().expect("held").push(address);
    }

    /// The seed of this device's transport key.
    pub fn seed(&self) -> [u8; 32] {
        self.seed
    }
}

#[async_trait::async_trait]
impl Desk for MemoryDesk {
    fn home(&self) -> &str {
        &self.home
    }

    fn own_key(&self) -> String {
        sign_letter(&self.seed, b"").0
    }

    fn sign(&self, letter: &[u8]) -> String {
        sign_letter(&self.seed, letter).1
    }

    async fn listed(&self, key: &str) -> bool {
        self.listed
            .lock()
            .expect("listed")
            .iter()
            .any(|listed| listed == key)
    }

    async fn is_incumbent(&self, key: &str) -> bool {
        self.incumbent.lock().expect("incumbent").as_deref() == Some(key)
    }

    fn nonces_path(&self) -> Option<std::path::PathBuf> {
        self.nonces_path.clone()
    }

    async fn refresh_peer_address(
        &self,
        key: String,
        peer: String,
        address: String,
        _vera_address: Option<std::net::SocketAddr>,
        written: u64,
    ) -> Result<(), DocumentAcpError> {
        self.refreshed_addresses
            .lock()
            .expect("addresses")
            .push((key, peer, address, written));
        Ok(())
    }

    async fn relayable_addresses(&self, asker: &str) -> Vec<RelayedAddress> {
        self.held_addresses
            .lock()
            .expect("held")
            .iter()
            .filter(|held| held.key != asker)
            .cloned()
            .collect()
    }

    async fn standing(&self) -> Result<Standing, ApprovalError> {
        Ok(Standing {
            active: false,
            height: 7,
            takeover_ready: true,
            certificate: None,
        })
    }

    async fn voter_enrollment(
        &self,
        expires_at: u64,
    ) -> Result<vera_embedded::AdministrativeRequest, ApprovalError> {
        Ok(vera_embedded::AdministrativeRequest {
            genesis_id: [0; 32],
            sequence: 0,
            expires_at,
            command: vera_embedded::AdministrativeCommand::EnrollDeviceVoterKey(Vec::new()),
        })
    }

    async fn approve_term(
        &self,
        _sender: &str,
        change: &TermChange,
    ) -> Result<DeviceApproval, ApprovalError> {
        self.approvals.fetch_add(1, Ordering::SeqCst);
        Ok(DeviceApproval::sign(&self.seed, change))
    }

    async fn approve_hybrid_term(
        &self,
        _sender: &str,
        change: &TermChange,
    ) -> Result<HybridDeviceApproval, ApprovalError> {
        self.approvals.fetch_add(1, Ordering::SeqCst);
        let pq = vera_crypto::mldsa65::SigningKey::from_seed(&self.seed);
        HybridDeviceApproval::sign(&self.seed, change, 1, &pq, &mut rand::rngs::SysRng)
            .map_err(|error| ApprovalError::Refused(error.to_string()))
    }

    async fn take_over(&self, _: TermCertificate) -> Result<(), TakeOverError> {
        self.takeovers.fetch_add(1, Ordering::SeqCst);
        if self.unconfirmed_takeover.load(Ordering::SeqCst) {
            return Err(TakeOverError::Unconfirmed(
                "local role persistence failed after Vera switched".into(),
            ));
        }
        Ok(())
    }

    async fn take_over_hybrid(
        &self,
        certificate: HybridTermCertificate,
    ) -> Result<(), TakeOverError> {
        self.takeovers.fetch_add(1, Ordering::SeqCst);
        *self.hybrid_term.lock().expect("hybrid term") = Some(certificate.change);
        if self.unconfirmed_takeover.load(Ordering::SeqCst) {
            return Err(TakeOverError::Unconfirmed(
                "local role persistence failed after Vera switched".into(),
            ));
        }
        Ok(())
    }

    async fn hybrid_route(&self, challenge: [u8; 32]) -> Result<HybridRpcRoute, ApprovalError> {
        let change = self
            .hybrid_term
            .lock()
            .expect("hybrid term")
            .ok_or_else(|| ApprovalError::Refused("no hybrid term".into()))?;
        let pq = vera_crypto::mldsa65::SigningKey::from_seed(&self.seed);
        HybridRpcRoute::sign(
            &change,
            std::net::SocketAddr::from(([127, 0, 0, 1], 4200)),
            &challenge.into(),
            1,
            &self.seed,
            &pq,
            &mut rand::rngs::SysRng,
        )
        .map_err(|error| ApprovalError::Refused(error.to_string()))
    }
}
