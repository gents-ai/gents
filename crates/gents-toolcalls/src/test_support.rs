pub mod background_completion;
#[cfg(unix)]
pub mod held_process;
pub mod plugin_job;
pub mod recording_worker;

/// An Agent identity watch that publishes a fixed set of signers and never
/// changes.
pub struct FixedAgentIdentities(Vec<std::sync::Arc<dyn gents_store::identity::NodeIdentity>>);

impl FixedAgentIdentities {
    pub fn boxed(
        identities: Vec<std::sync::Arc<dyn gents_store::identity::NodeIdentity>>,
    ) -> Box<dyn gents_store::agent_identity_watch::AgentIdentityWatch> {
        Box::new(Self(identities))
    }
}

impl gents_store::agent_identity_watch::AgentIdentityWatch for FixedAgentIdentities {
    fn watcher_identities(
        &self,
    ) -> anyhow::Result<Vec<std::sync::Arc<dyn gents_store::identity::NodeIdentity>>> {
        Ok(self.0.clone())
    }

    fn watched_and_active_agents(
        &self,
    ) -> anyhow::Result<gents_store::agent_identity_watch::WatchedAndActiveAgents> {
        Ok((self.0.clone(), Default::default()))
    }

    fn changed(
        &mut self,
    ) -> futures::future::BoxFuture<
        '_,
        Result<(), gents_store::agent_identity_watch::AgentIdentityWatchClosed>,
    > {
        Box::pin(std::future::pending())
    }
}

/// Makes the process retained-record and plugin publication wait events
/// visible to a scoped subscriber:
/// tracing caches callsite interest globally, so a scoped subscriber sees an
/// event only when a global default has enabled its target first.
#[cfg(test)]
pub(crate) fn enable_scoped_event_capture() {
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    INSTALLED.call_once(|| {
        tracing::subscriber::set_global_default(CapturedTargetSubscriber)
            .expect("no other global tracing default in this test binary");
    });
}

#[cfg(test)]
struct CapturedTargetSubscriber;

#[cfg(test)]
impl tracing::Subscriber for CapturedTargetSubscriber {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        metadata.target().starts_with("gents_toolcalls::call::hook")
            || metadata.target() == gents_tools::surface::PLUGIN_PUBLICATION_WAIT_EVENT_TARGET
    }

    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::Id {
        tracing::Id::from_u64(1)
    }

    fn record(&self, _span: &tracing::Id, _values: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _span: &tracing::Id, _follows: &tracing::Id) {}

    fn event(&self, _event: &tracing::Event<'_>) {}

    fn enter(&self, _span: &tracing::Id) {}

    fn exit(&self, _span: &tracing::Id) {}
}

pub fn live_settings(
    policy: gents_protocol::job::JobPolicy,
) -> gents_protocol::job::PluginJobSettings {
    gents_protocol::job::PluginJobSettings {
        agent_targets: vec!["a".into(), "b".into()],
        max_live: 3,
        max_spawns: 10,
        max_messages_per_slot: 2,
        result_bytes: 2048,
        max_wall_secs: 600,
        policy,
    }
}

pub fn caller_agent_did(
    message: &crate::call::lifecycle::admission_fixture::PublishedSessionMessage,
) -> String {
    message.admission.tool.actor().to_string()
}

pub mod stream_processor;

pub mod queue;
pub mod workspace_rejection;

pub mod background_hook;

pub mod script_composition;
