#[cfg(test)]
#[path = "compaction/budget_tests.rs"]
mod budget_tests;
#[cfg(any(test, feature = "test-fixtures"))]
#[path = "compaction/test_fixtures.rs"]
pub mod test_fixtures;
#[cfg(test)]
#[path = "compaction/tests.rs"]
mod tests;

use std::sync::Arc;

use futures::future::BoxFuture;

pub use gents_loop::compaction::*;

pub fn reduction_options_for_agent(
    behavior: &crate::resolved::ResolvedAgent,
) -> anyhow::Result<ReductionOptions> {
    let mut options = ReductionOptions {
        mode: behavior.compaction_strategy().reduction_mode(),
        ..ReductionOptions::default()
    };
    if let Some(config) = &behavior.compaction {
        fn setting(value: Option<i64>, fallback: usize, name: &str) -> anyhow::Result<usize> {
            match value {
                None => Ok(fallback),
                Some(value) if value > 0 => Ok(usize::try_from(value)?),
                Some(_) => anyhow::bail!("compaction {name} must be positive"),
            }
        }
        options.tool_result_max_chars = setting(
            config.tool_result_max_chars,
            options.tool_result_max_chars,
            "tool_result_max_chars",
        )?;
        options.keep_recent_tokens = setting(
            config.keep_recent_tokens,
            options.keep_recent_tokens,
            "keep_recent_tokens",
        )?;
        options.summary_max_output_tokens = setting(
            config.summary_max_output_tokens,
            options.summary_max_output_tokens,
            "summary_max_output_tokens",
        )?;
        options.summary_file_list_max = setting(
            config.summary_file_list_max,
            options.summary_file_list_max,
            "summary_file_list_max",
        )?;
    }
    Ok(options)
}

struct BackendScopedReductionEngine {
    inner: Arc<dyn ReductionEngine>,
    backend_id: String,
}

impl ReductionEngine for BackendScopedReductionEngine {
    fn retention_target(
        &self,
        configured_keep_recent: usize,
        messages: &[gents_protocol::message::Message],
        admission: ReductionAdmission,
        options: &ReductionOptions,
        context_window: usize,
    ) -> Result<usize, CompactionError> {
        self.inner.retention_target(
            configured_keep_recent,
            messages,
            admission,
            options,
            context_window,
        )
    }

    fn message_tokens(
        &self,
        message: &gents_protocol::message::Message,
    ) -> Result<usize, CompactionError> {
        self.inner.message_tokens(message)
    }

    fn kept_messages_room(
        &self,
        compactable: &[gents_protocol::message::Message],
        retained: &[gents_protocol::message::Message],
        admission: ReductionAdmission,
        options: &ReductionOptions,
        context_window: usize,
    ) -> Result<usize, CompactionError> {
        self.inner
            .kept_messages_room(compactable, retained, admission, options, context_window)
    }

    fn admission_for_view(
        &self,
        admission: ReductionAdmission,
        measured: &[gents_protocol::message::Message],
        view: &[gents_protocol::message::Message],
    ) -> Result<ReductionAdmission, CompactionError> {
        self.inner.admission_for_view(admission, measured, view)
    }

    fn reduce<'a>(
        &'a self,
        messages: Vec<gents_protocol::message::Message>,
        context_window: usize,
        options: &'a ReductionOptions,
        admission: ReductionAdmission,
    ) -> BoxFuture<'a, Result<ReductionResult, CompactionError>> {
        Box::pin(async move {
            let mut options = options.clone();
            options.provider_call.admission = Some(
                options
                    .provider_call
                    .admission
                    .as_ref()
                    .expect("backend selection requires request admission context")
                    .with_backend(&self.backend_id),
            );
            self.inner
                .reduce(messages, context_window, &options, admission)
                .await
        })
    }
}

pub fn backend_scoped_reduction_engine(
    inner: Arc<dyn ReductionEngine>,
    backend_id: String,
) -> Arc<dyn ReductionEngine> {
    Arc::new(BackendScopedReductionEngine { inner, backend_id })
}

#[cfg(test)]
use gents_loop::provider_input::budget::{rolling_summary_input_budget, summary_output_ceiling};
