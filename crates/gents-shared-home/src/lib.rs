//! Shared-home multi-device coordination, pairing, role settlement,
//! switchover, handover, device channel, device hub, and sleep handover.

mod account_recovery;
#[cfg(feature = "vera")]
mod autoswitch;
#[cfg(feature = "vera")]
pub mod device_channel;
#[cfg(feature = "vera")]
mod device_desk;
#[cfg(feature = "hub")]
pub mod device_hub;
#[cfg(feature = "vera")]
mod device_state;
#[cfg(feature = "vera")]
mod device_sync;
#[cfg(feature = "vera")]
pub mod device_transport;
mod devices;
#[cfg(feature = "vera")]
mod hybrid_switch;
#[cfg(feature = "embedded-node")]
mod lifecycle;
#[cfg(feature = "vera")]
mod offline_recovery;
#[cfg(feature = "vera")]
mod pairing;
mod reach;
#[cfg(feature = "embedded-node")]
mod role;
#[cfg(feature = "vera")]
pub mod runtime;
#[cfg(any(all(target_os = "linux", feature = "vera"), test))]
pub(crate) mod sleep_handover;
#[cfg(feature = "vera")]
mod switch;
#[cfg(feature = "vera")]
mod terms;
#[cfg(any(test, feature = "test-fixtures"))]
pub mod test_support;
#[cfg(feature = "vera")]
mod voter;

pub use account_recovery::{
    recover_home_with_account, Account, AccountRecoveryApproval, AccountRecoveryProposal,
};
#[cfg(feature = "vera")]
pub use autoswitch::{leave, take_over_when_gone, Moved};
#[cfg(feature = "vera")]
pub use device_desk::{
    sign_letter, signed_by, ApprovalError, DevicePeer, HomeDesk, Standing, TakeOverError,
    NONCES_FILE_NAME,
};
#[cfg(feature = "vera")]
pub use device_state::{change_device, home_devices, remove_device, withdraw_unenrolled_device};
pub use devices::{list_device, list_own_hub, listed_hubs, recorded_devices};
pub use gents_store::config_client::account_recovery::{AccountRecoveryError, RecoveryExpectation};
#[cfg(feature = "embedded-node")]
pub use gents_store::local::document_acp::SharedHomeLifecycle;
pub use gents_store::local::document_acp::{
    DevicePart, DocumentAcpError, HomeDevice, RelayedAddress,
};
#[cfg(feature = "embedded-node")]
pub use lifecycle::lifecycle;
#[cfg(feature = "vera")]
pub use offline_recovery::{recover_locked, OfflineRecoveryError};
#[cfg(feature = "vera")]
pub use pairing::{
    complete_pairing, initialize_paired, open_pairing, pair_and_seal_device,
    pair_and_seal_device_with_key, pair_device, seal_pairing, Pairing, PairingKey,
};
#[cfg(feature = "vera")]
pub use reach::active_reach;
pub use reach::{home_reach, state_reach, HomeReach, Reach, StatedReach};
#[cfg(feature = "vera")]
pub use runtime::{hand_over_on_leave, hand_over_on_leave_bounded, watch_device_switches};
#[cfg(feature = "vera")]
pub use switch::{follow, take_over};
#[cfg(feature = "vera")]
pub use terms::{hand_over, take_over_alone, TermApprover};
#[cfg(feature = "vera")]
pub use voter::enroll_voter;

type Result<T> = std::result::Result<T, DocumentAcpError>;
