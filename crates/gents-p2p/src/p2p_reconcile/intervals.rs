use std::time::Duration;

pub const DEFAULT_SWEEP: Duration = Duration::from_secs(30);

/// Cadence of the P2P reconcile loops, built by the server from its flags.
/// The interval is non-zero: a zero interval panics `nuclei::time::interval`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct P2pIntervals {
    pub sweep: Duration,
}

impl Default for P2pIntervals {
    fn default() -> Self {
        Self::with_overrides(None)
    }
}

impl P2pIntervals {
    pub fn with_overrides(sweep: Option<Duration>) -> Self {
        Self {
            sweep: sweep.unwrap_or(DEFAULT_SWEEP),
        }
    }
}
