use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use anyhow::{anyhow, bail, Result};
use futures::FutureExt;
use nuclei::sync::watch;
use nuclei::task::JoinSet;

use crate::runtime::agent::retry::RetryPolicy;
use gents_inference::resolved::ResolvedAgent;

pub(super) async fn supervise_behaviors_with_runner<F, Fut>(
    agents: Vec<Arc<ResolvedAgent>>,
    mut shutdown: watch::Receiver<bool>,
    retry_policy: RetryPolicy,
    runner: F,
) -> Result<()>
where
    F: Fn(Arc<ResolvedAgent>, watch::Receiver<bool>) -> Fut + Send + Sync + Clone + 'static,
    Fut: std::future::Future<Output = Result<()>> + Send + 'static,
{
    let mut join_set = JoinSet::new();
    let mut running = rapidhash::RapidHashSet::default();
    let mut failure_counts = rapidhash::RapidHashMap::<String, u32>::default();

    for behavior in agents {
        spawn_behavior(
            &mut join_set,
            &mut running,
            behavior,
            shutdown.clone(),
            runner.clone(),
        );
    }

    loop {
        nuclei::select! {
            _ = shutdown.changed() => return Ok(()),
            Some(joined) = join_set.join_next() => {
                let (behavior, outcome) =
                    joined.map_err(|error| anyhow!("supervised agent task join failed: {error}"))?;
                running.remove(&behavior.agent_did);

                if shutdown.has_changed().unwrap_or(false) {
                    return Ok(());
                }

                match outcome {
                    Ok(Ok(())) => {
                        if running.is_empty() {
                            return Err(anyhow!("all agents exited cleanly"));
                        }
                    }
                    Ok(Err(error)) => {
                        let attempt = failure_counts.entry(behavior.agent_did.clone()).or_default();
                        let delay = retry_policy.delay_for_attempt(*attempt);
                        *attempt += 1;
                        tracing::error!(
                            agent_did = %behavior.agent_did,
                            error = %error,
                            delay_ms = delay.as_millis() as u64,
                            "behavior task failed, scheduling restart"
                        );
                        if running.is_empty() {
                            return Err(anyhow!("all agents failed"));
                        }
                        wait_for_restart(&mut shutdown).await?;
                        spawn_behavior(&mut join_set, &mut running, behavior, shutdown.clone(), runner.clone());
                    }
                    Err(_) => {
                        let attempt = failure_counts.entry(behavior.agent_did.clone()).or_default();
                        let delay = retry_policy.delay_for_attempt(*attempt);
                        *attempt += 1;
                        tracing::error!(
                            agent_did = %behavior.agent_did,
                            delay_ms = delay.as_millis() as u64,
                            "behavior task panicked, scheduling restart"
                        );
                        if running.is_empty() {
                            return Err(anyhow!("all agents failed"));
                        }
                        wait_for_restart(&mut shutdown).await?;
                        spawn_behavior(&mut join_set, &mut running, behavior, shutdown.clone(), runner.clone());
                    }
                }
            }
            else => return Ok(()),
        }
    }
}

fn spawn_behavior<F, Fut>(
    join_set: &mut JoinSet<(Arc<ResolvedAgent>, std::thread::Result<Result<()>>)>,
    running: &mut rapidhash::RapidHashSet<String>,
    behavior: Arc<ResolvedAgent>,
    shutdown: watch::Receiver<bool>,
    runner: F,
) where
    F: Fn(Arc<ResolvedAgent>, watch::Receiver<bool>) -> Fut + Send + Sync + Clone + 'static,
    Fut: std::future::Future<Output = Result<()>> + Send + 'static,
{
    let name = behavior.agent_did.clone();
    running.insert(name);
    join_set.spawn(async move {
        let outcome = AssertUnwindSafe(runner(behavior.clone(), shutdown))
            .catch_unwind()
            .await;
        (behavior, outcome)
    });
}

async fn wait_for_restart(shutdown: &mut watch::Receiver<bool>) -> Result<()> {
    nuclei::select! {
        _ = nuclei::task::yield_now() => Ok(()),
        _ = shutdown.changed() => bail!("shutdown requested"),
    }
}
