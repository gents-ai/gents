/// A Tools document can lower the budget for each presented stream, but cannot
/// exceed this provider-output ceiling. Process capture has a separate owner.
pub(crate) const MAX_CONFIGURED_COMMAND_CHARS: usize = 1_000_000;

/// Limit a configured file read so one result cannot consume unbounded model
/// context or result storage.
pub(crate) const MAX_CONFIGURED_FILE_CHARS: usize = 1_000_000;
/// Limit configured list and search results so path collections cannot consume
/// unbounded model context or result storage.
pub(crate) const MAX_CONFIGURED_FILE_RESULTS: usize = 5_000;
/// Workspace instruction text placed in provider context when the Tools
/// document leaves `host.max_instruction_chars` unset, so instructions cannot
/// consume the context before the request is assembled.
pub const DEFAULT_MAX_INSTRUCTION_CHARS: usize = 32 * 1024;
/// Limit configured instruction text, and what a workspace freezes at
/// creation, so one repository cannot fill provider context or the workspace
/// document.
pub const MAX_CONFIGURED_INSTRUCTION_CHARS: usize = 256 * 1024;

/// A Tools document's `host.max_instruction_chars`; unset is
/// [`DEFAULT_MAX_INSTRUCTION_CHARS`], and a value validation would reject never
/// exceeds [`MAX_CONFIGURED_INSTRUCTION_CHARS`].
pub fn resolve_instruction_chars(configured: Option<i64>) -> usize {
    configured
        .and_then(|value| usize::try_from(value).ok())
        .unwrap_or(DEFAULT_MAX_INSTRUCTION_CHARS)
        .min(MAX_CONFIGURED_INSTRUCTION_CHARS)
}
/// Default fact count for `memory search` tool calls when omitted and for
/// automatic recall injection when `Tools.built_ins.memory_recall.top_k` is unset.
pub const DEFAULT_MEMORY_TOP_K: usize = 8;
/// Bound one memory search so its result cannot fill a tool response.
pub const MAX_MEMORY_TOP_K: usize = 50;
pub const DEFAULT_MEMORY_FACT_CHARS: usize = 2_400;
pub const DEFAULT_MEMORY_EXPERIENCE_CHARS: usize = 1_600;
pub const DEFAULT_MEMORY_SESSION_CHARS: usize = 2_400;
/// Limit configured recall so stored memory cannot consume the context before
/// the request is assembled.
pub const MAX_CONFIGURED_MEMORY_RECALL_CHARS: usize = 32_000;

/// A Tools document's `built_ins.memory_recall`, resolved: unset fields take
/// their defaults, and a value validation would reject never exceeds its
/// maximum.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryRecallLimits {
    pub inject: bool,
    pub top_k: usize,
    pub max_fact_chars: usize,
    pub max_experience_chars: usize,
    pub inject_sessions: bool,
    pub inject_imported_sessions: bool,
    pub max_session_chars: usize,
}

impl Default for MemoryRecallLimits {
    fn default() -> Self {
        Self::resolve(None)
    }
}

impl MemoryRecallLimits {
    pub fn resolve(configured: Option<&crate::MemoryRecall>) -> Self {
        fn bounded(value: Option<i64>, default: usize, maximum: usize) -> usize {
            value
                .and_then(|value| usize::try_from(value).ok())
                .filter(|value| *value > 0)
                .unwrap_or(default)
                .min(maximum)
        }
        Self {
            inject: configured.and_then(|recall| recall.inject).unwrap_or(false),
            top_k: bounded(
                configured.and_then(|recall| recall.top_k),
                DEFAULT_MEMORY_TOP_K,
                MAX_MEMORY_TOP_K,
            ),
            max_fact_chars: bounded(
                configured.and_then(|recall| recall.max_fact_chars),
                DEFAULT_MEMORY_FACT_CHARS,
                MAX_CONFIGURED_MEMORY_RECALL_CHARS,
            ),
            max_experience_chars: bounded(
                configured.and_then(|recall| recall.max_experience_chars),
                DEFAULT_MEMORY_EXPERIENCE_CHARS,
                MAX_CONFIGURED_MEMORY_RECALL_CHARS,
            ),
            inject_sessions: configured
                .and_then(|recall| recall.inject_sessions)
                .unwrap_or(false),
            inject_imported_sessions: configured
                .and_then(|recall| recall.inject_imported_sessions)
                .unwrap_or(false),
            max_session_chars: bounded(
                configured.and_then(|recall| recall.max_session_chars),
                DEFAULT_MEMORY_SESSION_CHARS,
                MAX_CONFIGURED_MEMORY_RECALL_CHARS,
            ),
        }
    }
}

pub const DEFAULT_COMMAND_TIMEOUT_SECS: u64 = 120;

/// Default wait when neither the call nor the Tools group sets one; the
/// timeout reports the process as still running without cancelling it.
pub const DEFAULT_WAIT_PROCESS_TIMEOUT_SECS: u64 = 30;
/// Bound one foreground wait even when the background work continues; the
/// Tools group can set a lower maximum without stopping that work.
pub const MAX_WAIT_PROCESS_TIMEOUT_SECS: u64 = 600;

pub const DEFAULT_ACTION_TIMEOUT_SECS: u64 = 20;
/// Bound the time one language-server action can hold a runtime resource.
pub const MAX_ACTION_TIMEOUT_SECS: u64 = 300;
