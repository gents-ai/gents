//! The channel between a shared home's devices: one device asks another,
//! over the peer transport their nodes share, and the other answers
//! (`DeviceChannel` in the Lean model, `tla/DeviceChannel.tla`).
//!
//! A letter is signed with the sender's transport key, the key the home's
//! Vera state lists the device by, and names the home, the device it is
//! for, a fresh nonce and the time it was written. A device acts only on a
//! letter a listed device signed for it within the window, under a nonce it
//! has not accepted before, and approves or takes over only for a change or
//! certificate that names the sender, itself, or a successor nominated by
//! the incumbent (the last only for approvals). An answer
//! names the letter it answers and is signed by the device asked.
//!
//! Devices ask each other where they stand, request term approval or a
//! takeover, and announce updated addresses for this channel; the answer to
//! an announcement relays the addresses the device asked holds of the
//! others.

use std::time::Duration;

use defra_node::defra_pinc::{Priority, StreamProtocol};

mod admission;
mod announce;
mod desk;
mod letter;
mod remote;
mod serve;

pub(crate) use admission::approval_names;
pub use admission::{admit, fresh, remembered, takes_answer, AskKind, Verdict};
pub use announce::announce_peer_address;
pub use desk::Desk;
pub use letter::{Answer, Ask};
pub use remote::{ChannelError, RemoteDevice};
pub use serve::DeviceChannelHandler;

/// The largest letter either side reads. A majority of the maximum sixteen
/// listed devices contributes at most nine hybrid approvals; their compact
/// certificate fits with the signed envelope. Each node reads its evidence locally.
pub const MAX_LETTER: usize = 64 * 1024;

/// The stream protocol the channel's letters travel on.
pub const PROTOCOL: StreamProtocol = StreamProtocol {
    tag: b"/gents/device/1",
    priority: Priority::Control,
    max_message: MAX_LETTER,
    deadline: Duration::from_secs(90),
};

#[cfg(test)]
mod tests;
