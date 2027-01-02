use gents_claude::cache::ttl as claude_cache_ttl;
use gents_claude::wire::CacheTtl;
use rapidhash::RapidHashSet;
use serde::{Deserialize, Serialize};

/// Tool results strictly smaller than 2 KiB stay verbatim even behind the
/// sticky prune cursor (Lean `Compaction.PruneCursor.minResultBytes`).
pub const MIN_RESULT_BYTES: usize = 2_048;

/// Minimum net measured bytes (tool-result savings plus dropped `<context>`
/// bytes) required to commit a cold-cache `PruneEntry` (Lean
/// `Compaction.PruneCursor.coldMinReclaimBytes`).
pub const COLD_MIN_RECLAIM_BYTES: usize = 4_096;

/// Cross-request tool-history pruning mode (Lean `Configuration.PruningMode`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub enum PruningMode {
    Off,
    #[default]
    CacheTtl,
}

/// OpenAI / compatible route retention regime (Lean
/// `Compaction.PruneCursor.OpenAiRetention`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenAiRetention {
    LegacyInMemory,
    Default30m,
    Extended24h,
    Unknown,
}

/// Per-session durable evidence of the newest provider-reached `InferenceCall`
/// for `(node_did, session_id, agent_did, model_name, backend_id)` (Lean
/// `Compaction.PruneCursor.CacheEvidence`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheEvidence {
    Unknown,
    NoPriorTouch,
    Touched {
        started_at_sec: u64,
        write_ttl_sec: u64,
    },
}

/// Lean `Compaction.PruneCursor.CacheTemperature`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheTemperature {
    Warm,
    Cold,
}

/// Reachable match against an existing `PruneEntry` at `expected_prune_gen_len`
/// (Lean `Compaction.PruneCursor.ExistingMatch`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExistingMatch {
    Absent,
    DifferentRequest,
    SameRequestDifferentPayload,
    ExactMatch,
}

/// Lean `Compaction.PruneCursor.WriteOutcome`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PruneWriteOutcome {
    Create,
    IdempotentReplay,
    StaleGeneration,
    IntegrityConflict,
    InvalidCursor,
    InvalidSourceVersions,
    BelowReclaimFloor,
}

/// Exact pinned source `AgentMessage` identity for a durable `PruneEntry`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedSourceMessage {
    pub doc_id: String,
    pub sequence: u64,
    pub commit_cid: String,
}

/// Complete immutable payload of one `PruneEntry` fact (Lean
/// `Compaction.PruneCursor.PruneFact`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PruneFact {
    pub request_doc_id: String,
    pub pruned_through_sequence: u64,
    pub compaction_generation_len: u64,
    pub messages_pruned: u64,
    pub bytes_reclaimed: u64,
    pub source_messages: Vec<PinnedSourceMessage>,
}

/// Canonical row projection for `candidate_prune_cursor` (Lean
/// `Compaction.PruneCursor.candidatePruneCursor`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CandidateRowKind {
    Ordinary,
    RuntimeContext,
    AssistantCalls(Vec<String>),
    ToolResult(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateRow {
    pub sequence: u64,
    pub kind: CandidateRowKind,
    pub tokens: u64,
}

/// Lean `Compaction.PruneCursor.meetsColdReclaimFloor`.
pub fn meets_cold_reclaim_floor(net_reclaimed_bytes: u64) -> bool {
    net_reclaimed_bytes >= COLD_MIN_RECLAIM_BYTES as u64
}

/// Lean `Compaction.PruneCursor.defaultTtlSeconds`.
pub fn default_ttl_seconds(
    provider: &str,
    claude_subscriber: bool,
    claude_main_thread: bool,
    claude_using_overage: bool,
    open_ai_retention: OpenAiRetention,
) -> u64 {
    match provider {
        "ClaudeCliSubscription" => {
            match claude_cache_ttl(claude_subscriber, claude_main_thread, claude_using_overage) {
                CacheTtl::OneHour => 3_600,
                CacheTtl::FiveMinutes => 300,
            }
        }
        "AnthropicApiKey"
        | "AnthropicCompatible"
        | "ClaudeBedrock"
        | "ClaudeVertex"
        | "ClaudeFoundry"
        | "ClaudeAnthropicAws"
        | "ClaudeMantle"
        | "ClaudeGoogleCloud"
        | "ClaudeGateway" => 300,
        "ChatGptCodex" | "OpenAiCompatible" => match open_ai_retention {
            OpenAiRetention::LegacyInMemory => 600,
            OpenAiRetention::Default30m | OpenAiRetention::Unknown => 1_800,
            OpenAiRetention::Extended24h => 86_400,
        },
        "Vllm" => 1_800,
        "XaiGrokOAuth" | "OpenRouter" => 300,
        _ => 1_800,
    }
}

/// Lean `Compaction.PruneCursor.effectiveTtlSeconds`.
pub fn effective_ttl_seconds(
    provider: &str,
    claude_subscriber: bool,
    claude_main_thread: bool,
    claude_using_overage: bool,
    open_ai_retention: OpenAiRetention,
    override_seconds: Option<u64>,
) -> u64 {
    override_seconds.unwrap_or_else(|| {
        default_ttl_seconds(
            provider,
            claude_subscriber,
            claude_main_thread,
            claude_using_overage,
            open_ai_retention,
        )
    })
}

/// Lean `Compaction.PruneCursor.classifyCache`.
pub fn classify_cache(evidence: CacheEvidence, now_sec: u64) -> CacheTemperature {
    match evidence {
        CacheEvidence::Unknown => CacheTemperature::Warm,
        CacheEvidence::NoPriorTouch => CacheTemperature::Cold,
        CacheEvidence::Touched {
            started_at_sec,
            write_ttl_sec,
        } => {
            if now_sec >= started_at_sec.saturating_add(write_ttl_sec) {
                CacheTemperature::Cold
            } else {
                CacheTemperature::Warm
            }
        }
    }
}

/// Lean `Compaction.PruneCursor.shouldAdvancePruneCursor`.
pub fn should_advance_prune_cursor(
    mode: PruningMode,
    resume_same_request: bool,
    cache_cold: bool,
    meets_reclaim_floor: bool,
    has_candidate: bool,
) -> bool {
    if resume_same_request || !has_candidate || !meets_reclaim_floor {
        return false;
    }
    match mode {
        PruningMode::Off => false,
        PruningMode::CacheTtl => cache_cold,
    }
}

/// Lean `Compaction.PruneCursor.preserveResultGate`.
pub fn preserve_result_gate(
    covered_by_prune_cursor: bool,
    protected_tool: bool,
    below_min_bytes: bool,
) -> bool {
    !covered_by_prune_cursor || protected_tool || below_min_bytes
}

/// Lean `Compaction.PruneCursor.preserveResult`.
pub fn preserve_result(
    prune_cursor: Option<u64>,
    row_sequence: u64,
    protected_tool: bool,
    original_bytes: usize,
) -> bool {
    let covered = prune_cursor.is_some_and(|cursor| row_sequence <= cursor);
    preserve_result_gate(covered, protected_tool, original_bytes < MIN_RESULT_BYTES)
}

/// Lean `Compaction.PruneCursor.rawTailCutLength`.
pub fn raw_tail_cut_length(rows: &[&CandidateRow], keep_recent_tokens: u64) -> usize {
    if keep_recent_tokens == 0 {
        return rows.len();
    }
    let mut acc = 0u64;
    let mut kept = 0usize;
    for row in rows.iter().rev() {
        acc = acc.saturating_add(row.tokens);
        kept += 1;
        if acc >= keep_recent_tokens {
            return rows.len() - kept;
        }
    }
    rows.len() - kept
}

fn pending_empty(prefix: &[&CandidateRow]) -> bool {
    let mut pending: RapidHashSet<&str> = RapidHashSet::default();
    for row in prefix {
        match &row.kind {
            CandidateRowKind::Ordinary | CandidateRowKind::RuntimeContext => {
                pending.clear();
            }
            CandidateRowKind::AssistantCalls(calls) => {
                pending.clear();
                for call in calls {
                    pending.insert(call.as_str());
                }
            }
            CandidateRowKind::ToolResult(call_id) => {
                pending.remove(call_id.as_str());
            }
        }
    }
    pending.is_empty()
}

fn no_split_tool_calls(prefix: &[&CandidateRow], suffix: &[&CandidateRow]) -> bool {
    let mut prefix_calls: RapidHashSet<&str> = RapidHashSet::default();
    for row in prefix {
        if let CandidateRowKind::AssistantCalls(calls) = &row.kind {
            for call in calls {
                prefix_calls.insert(call.as_str());
            }
        }
    }
    if prefix_calls.is_empty() {
        return true;
    }
    for row in suffix {
        if let CandidateRowKind::ToolResult(call_id) = &row.kind {
            if prefix_calls.contains(call_id.as_str()) {
                return false;
            }
        }
    }
    true
}

/// Lean `Compaction.PruneCursor.candidatePruneCursor`.
pub fn candidate_prune_cursor(
    rows: &[CandidateRow],
    compaction_cursor: Option<u64>,
    prior_prune_cursor: Option<u64>,
    active_request_min_seq: Option<u64>,
    keep_recent_tokens: u64,
) -> Option<u64> {
    let eligible: Vec<&CandidateRow> = rows
        .iter()
        .filter(|row| active_request_min_seq.is_none_or(|min| row.sequence < min))
        .collect();
    let raw_cut = raw_tail_cut_length(&eligible, keep_recent_tokens);
    for k in (1..=raw_cut).rev() {
        let (prefix, suffix) = eligible.split_at(k);
        if !matches!(prefix[k - 1].kind, CandidateRowKind::Ordinary) {
            continue;
        }
        // Rows are in provider order, where a notice stands behind rows
        // published after it: the cursor is the prefix's newest sequence and
        // must cover nothing past it.
        let Some(seq) = prefix.iter().map(|row| row.sequence).max() else {
            continue;
        };
        if suffix.iter().any(|row| row.sequence <= seq)
            || !pending_empty(prefix)
            || !no_split_tool_calls(prefix, suffix)
        {
            continue;
        }
        if compaction_cursor.is_some_and(|cc| seq <= cc) {
            continue;
        }
        if prior_prune_cursor.is_some_and(|pp| seq <= pp) {
            continue;
        }
        if active_request_min_seq.is_some_and(|min| seq >= min) {
            continue;
        }
        return Some(seq);
    }
    None
}

/// Lean `Compaction.PruneCursor.decidePruneWriteFinite`.
pub fn decide_prune_write_finite(
    prune_tip_matches: bool,
    compaction_tip_matches: bool,
    cursor_valid: bool,
    source_manifest_valid: bool,
    reclaim_meets_floor: bool,
    existing: ExistingMatch,
) -> PruneWriteOutcome {
    if prune_tip_matches {
        if !compaction_tip_matches {
            PruneWriteOutcome::StaleGeneration
        } else if !cursor_valid {
            PruneWriteOutcome::InvalidCursor
        } else if !reclaim_meets_floor {
            PruneWriteOutcome::BelowReclaimFloor
        } else if !source_manifest_valid {
            PruneWriteOutcome::InvalidSourceVersions
        } else {
            PruneWriteOutcome::Create
        }
    } else {
        match existing {
            ExistingMatch::ExactMatch => PruneWriteOutcome::IdempotentReplay,
            ExistingMatch::SameRequestDifferentPayload => PruneWriteOutcome::IntegrityConflict,
            ExistingMatch::DifferentRequest | ExistingMatch::Absent => {
                PruneWriteOutcome::StaleGeneration
            }
        }
    }
}

fn valid_source_manifest(
    prior_cursor: Option<u64>,
    cursor: u64,
    stored: &[PinnedSourceMessage],
    manifest: &[PinnedSourceMessage],
) -> bool {
    if prior_cursor.is_some_and(|prior| cursor <= prior) {
        return false;
    }
    if stored
        .windows(2)
        .any(|pair| pair[0].sequence >= pair[1].sequence)
    {
        return false;
    }
    let expected: Vec<&PinnedSourceMessage> = stored
        .iter()
        .filter(|m| prior_cursor.is_none_or(|p| p < m.sequence) && m.sequence <= cursor)
        .collect();
    if expected.is_empty() || expected.last().map(|m| m.sequence) != Some(cursor) {
        return false;
    }
    expected.len() == manifest.len() && expected.iter().zip(manifest).all(|(a, b)| *a == b)
}

/// Lean `Compaction.PruneCursor.decideWrite`.
#[allow(clippy::too_many_arguments)]
pub fn decide_write(
    chain: &[PruneFact],
    expected_prune_gen_len: usize,
    actual_compaction_gen_len: u64,
    compaction_cursor: Option<u64>,
    active_request_min_seq: Option<u64>,
    pair_safe: bool,
    candidate: &PruneFact,
    stored: &[PinnedSourceMessage],
) -> PruneWriteOutcome {
    let prior_prune = chain.last().map(|entry| entry.pruned_through_sequence);
    let effective_prior = match (compaction_cursor, prior_prune) {
        (Some(cc), Some(pp)) => Some(cc.max(pp)),
        (Some(cc), None) => Some(cc),
        (None, Some(pp)) => Some(pp),
        (None, None) => None,
    };
    let prune_tip_matches = expected_prune_gen_len == chain.len();
    let compaction_tip_matches = candidate.compaction_generation_len == actual_compaction_gen_len;
    let cursor_named = stored
        .iter()
        .any(|m| m.sequence == candidate.pruned_through_sequence);
    let cursor_valid = effective_prior.is_none_or(|p| p < candidate.pruned_through_sequence)
        && active_request_min_seq.is_none_or(|min| candidate.pruned_through_sequence < min)
        && pair_safe
        && cursor_named;
    let reclaim_meets_floor = meets_cold_reclaim_floor(candidate.bytes_reclaimed);
    let source_manifest_valid = valid_source_manifest(
        effective_prior,
        candidate.pruned_through_sequence,
        stored,
        &candidate.source_messages,
    );
    let existing = match chain.get(expected_prune_gen_len) {
        None => ExistingMatch::Absent,
        Some(persisted) => {
            if persisted == candidate {
                ExistingMatch::ExactMatch
            } else if persisted.request_doc_id == candidate.request_doc_id {
                ExistingMatch::SameRequestDifferentPayload
            } else {
                ExistingMatch::DifferentRequest
            }
        }
    };
    decide_prune_write_finite(
        prune_tip_matches,
        compaction_tip_matches,
        cursor_valid,
        source_manifest_valid,
        reclaim_meets_floor,
        existing,
    )
}

/// Lean `Compaction.PruneCursor.effectivePruneCursor`.
pub fn effective_prune_cursor(compaction_cursor: Option<u64>, chain: &[PruneFact]) -> Option<u64> {
    let latest = chain.last()?;
    if compaction_cursor.is_none_or(|cc| cc < latest.pruned_through_sequence) {
        Some(latest.pruned_through_sequence)
    } else {
        None
    }
}

/// Lean `Compaction.PruneCursor.anchorCompatible`.
pub fn anchor_compatible(anchor_prune_gen: u64, active_prune_gen: u64) -> bool {
    anchor_prune_gen == active_prune_gen
}

#[cfg(test)]
#[path = "prune_cursor_tests.rs"]
mod tests;
