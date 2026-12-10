use std::sync::Arc;

use nuclei::sync::watch;

use super::{hand_over_on_leave_bounded, Moved, SLEEP_ALLOWANCE};
use crate::runtime::sleep_handover::{hand_over_before_sleep, logind::LogindSleep};

pub(super) async fn watch(node: Arc<defra_node::Node>, shutdown: watch::Receiver<bool>) {
    let signals = match LogindSleep::connect().await {
        Ok(signals) => signals,
        Err(error) => {
            tracing::debug!(%error, "no login manager announces sleep to hand the shared home over");
            return;
        }
    };
    let leave = |budget| {
        let node = node.clone();
        async move {
            match hand_over_on_leave_bounded(&node, budget).await {
                Ok(Moved::To(_)) => tracing::info!("handed the shared home over for sleep"),
                Ok(Moved::Stayed) => {}
                Err(error) => {
                    tracing::warn!(%error, "could not hand the shared home over for sleep")
                }
            }
        }
    };
    hand_over_before_sleep(signals, SLEEP_ALLOWANCE, leave, shutdown).await;
}
