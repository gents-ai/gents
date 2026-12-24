use gents_protocol::usage::{TokenUsage, UsageCompleteness};
use rapidhash::RapidHashMap;
use serde_json::Value;

use super::types::DiscoveredInferenceCall;

const MAX_INFERENCE_CALLS_PER_SESSION: usize = 50_000;

fn max_opt(current: Option<u64>, incoming: Option<u64>) -> Option<u64> {
    match (current, incoming) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

/// Deduplicates streaming Claude Code assistant lines that repeat `message.usage`
/// across multiple content blocks for the same `message.id`.
#[derive(Default)]
pub(crate) struct ClaudeUsageAccumulator {
    calls: Vec<ClaudeCallSlot>,
    index: RapidHashMap<String, usize>,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct UncachedInputCounts {
    pub(crate) raw_input: Option<u64>,
    pub(crate) cache_read: Option<u64>,
    pub(crate) cache_write: Option<u64>,
    pub(crate) output: Option<u64>,
}

struct ClaudeCallSlot {
    native_call_id: String,
    model_name: Option<String>,
    timestamp: String,
    raw_input: Option<u64>,
    cache_read: Option<u64>,
    cache_write: Option<u64>,
    output: Option<u64>,
}

impl ClaudeUsageAccumulator {
    pub(crate) fn record(
        &mut self,
        native_call_id: String,
        model_name: Option<&str>,
        timestamp: &str,
        usage_obj: &serde_json::Map<String, Value>,
    ) {
        let raw_input = usage_obj.get("input_tokens").and_then(Value::as_u64);
        let cache_read = usage_obj
            .get("cache_read_input_tokens")
            .and_then(Value::as_u64);
        let cache_write = usage_obj
            .get("cache_creation_input_tokens")
            .and_then(Value::as_u64);
        let output = usage_obj.get("output_tokens").and_then(Value::as_u64);
        self.record_counts(
            native_call_id,
            model_name,
            timestamp,
            UncachedInputCounts {
                raw_input,
                cache_read,
                cache_write,
                output,
            },
        );
    }

    /// Records one call whose `raw_input` excludes `cache_read` and `cache_write`,
    /// the accounting shared by Claude Code and Oh My Pi (`pi-ai` `Usage`).
    pub(crate) fn record_counts(
        &mut self,
        native_call_id: String,
        model_name: Option<&str>,
        timestamp: &str,
        counts: UncachedInputCounts,
    ) {
        let UncachedInputCounts {
            raw_input,
            cache_read,
            cache_write,
            output,
        } = counts;
        if raw_input.is_none() && cache_read.is_none() && cache_write.is_none() && output.is_none()
        {
            return;
        }
        if let Some(&slot_idx) = self.index.get(&native_call_id) {
            let slot = &mut self.calls[slot_idx];
            slot.raw_input = max_opt(slot.raw_input, raw_input);
            slot.cache_read = max_opt(slot.cache_read, cache_read);
            slot.cache_write = max_opt(slot.cache_write, cache_write);
            slot.output = max_opt(slot.output, output);
            if slot.model_name.is_none() {
                slot.model_name = model_name.filter(|m| !m.is_empty()).map(str::to_owned);
            }
            if !timestamp.is_empty() {
                slot.timestamp = timestamp.to_owned();
            }
            return;
        }
        if self.calls.len() >= MAX_INFERENCE_CALLS_PER_SESSION {
            return;
        }
        let slot_idx = self.calls.len();
        self.index.insert(native_call_id.clone(), slot_idx);
        self.calls.push(ClaudeCallSlot {
            native_call_id,
            model_name: model_name.filter(|m| !m.is_empty()).map(str::to_owned),
            timestamp: timestamp.to_owned(),
            raw_input,
            cache_read,
            cache_write,
            output,
        });
    }

    pub(crate) fn finish(self, fallback_ts: &str) -> Vec<DiscoveredInferenceCall> {
        self.calls
            .into_iter()
            .enumerate()
            .filter_map(|(idx, slot)| {
                let input_tokens = slot.raw_input.and_then(|raw| {
                    raw.checked_add(slot.cache_read.unwrap_or(0))?
                        .checked_add(slot.cache_write.unwrap_or(0))
                });
                let output_tokens = slot.output;
                let usage = TokenUsage {
                    input_tokens,
                    output_tokens,
                    cached_input_tokens: slot.cache_read,
                    cache_creation_input_tokens: slot.cache_write,
                    reasoning_output_tokens: None,
                    provider_total_tokens: None,
                    final_response: input_tokens.is_some() && output_tokens.is_some(),
                }
                .for_storage();
                if usage.completeness() == UsageCompleteness::Missing {
                    return None;
                }
                let call_seq = u32::try_from(idx).ok()?;
                Some(DiscoveredInferenceCall {
                    call_seq,
                    native_call_id: slot.native_call_id,
                    model_name: slot.model_name,
                    timestamp: if slot.timestamp.is_empty() {
                        fallback_ts.to_owned()
                    } else {
                        slot.timestamp
                    },
                    usage,
                })
            })
            .collect()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CodexTokenCounters {
    input_tokens: Option<u64>,
    cached_input_tokens: Option<u64>,
    cache_write_input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    reasoning_output_tokens: Option<u64>,
    total_tokens: Option<u64>,
}

impl CodexTokenCounters {
    fn from_value(value: &Value) -> Option<Self> {
        let obj = value.as_object()?;
        let counters = Self {
            input_tokens: obj.get("input_tokens").and_then(Value::as_u64),
            cached_input_tokens: obj.get("cached_input_tokens").and_then(Value::as_u64),
            cache_write_input_tokens: obj.get("cache_write_input_tokens").and_then(Value::as_u64),
            output_tokens: obj.get("output_tokens").and_then(Value::as_u64),
            reasoning_output_tokens: obj.get("reasoning_output_tokens").and_then(Value::as_u64),
            total_tokens: obj.get("total_tokens").and_then(Value::as_u64),
        };
        if counters.has_any() {
            Some(counters)
        } else {
            None
        }
    }

    fn has_any(self) -> bool {
        self.input_tokens.is_some()
            || self.cached_input_tokens.is_some()
            || self.cache_write_input_tokens.is_some()
            || self.output_tokens.is_some()
            || self.reasoning_output_tokens.is_some()
            || self.total_tokens.is_some()
    }

    fn is_all_zero(self) -> bool {
        self.input_tokens.unwrap_or(0) == 0
            && self.cached_input_tokens.unwrap_or(0) == 0
            && self.cache_write_input_tokens.unwrap_or(0) == 0
            && self.output_tokens.unwrap_or(0) == 0
            && self.reasoning_output_tokens.unwrap_or(0) == 0
            && self.total_tokens.unwrap_or(0) == 0
    }

    fn delta_from(self, prev: Self) -> Self {
        let sub = |cur: Option<u64>, old: Option<u64>| match (cur, old) {
            (Some(c), Some(o)) if c >= o => Some(c - o),
            (Some(c), _) => Some(c),
            (None, _) => None,
        };
        Self {
            input_tokens: sub(self.input_tokens, prev.input_tokens),
            cached_input_tokens: sub(self.cached_input_tokens, prev.cached_input_tokens),
            cache_write_input_tokens: sub(
                self.cache_write_input_tokens,
                prev.cache_write_input_tokens,
            ),
            output_tokens: sub(self.output_tokens, prev.output_tokens),
            reasoning_output_tokens: sub(
                self.reasoning_output_tokens,
                prev.reasoning_output_tokens,
            ),
            total_tokens: sub(self.total_tokens, prev.total_tokens),
        }
    }

    fn into_token_usage(self) -> TokenUsage {
        TokenUsage {
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
            cached_input_tokens: self.cached_input_tokens,
            cache_creation_input_tokens: self.cache_write_input_tokens,
            reasoning_output_tokens: self.reasoning_output_tokens,
            provider_total_tokens: self.total_tokens,
            final_response: self.input_tokens.is_some() && self.output_tokens.is_some(),
        }
        .for_storage()
    }
}

/// Deduplicates Codex `event_msg/token_count` updates (which repeat identical
/// `total_token_usage` snapshots on rate-limit ticks) and records per-call
/// `last_token_usage` deltas (handling cumulative counter resets on resume
/// and inherited pre-fork baselines).
#[derive(Default)]
pub(crate) struct CodexUsageAccumulator {
    prev_total: Option<CodexTokenCounters>,
    calls: Vec<DiscoveredInferenceCall>,
}

impl CodexUsageAccumulator {
    /// Seeds the cumulative baseline from an inherited pre-fork `token_count`
    /// snapshot without emitting an `InferenceCall` for the parent's work.
    pub(crate) fn seed_baseline(&mut self, info: &serde_json::Map<String, Value>) {
        if let Some(total) = info
            .get("total_token_usage")
            .and_then(CodexTokenCounters::from_value)
        {
            self.prev_total = Some(total);
        }
    }

    pub(crate) fn record(
        &mut self,
        native_call_id: String,
        model_name: Option<&str>,
        timestamp: &str,
        info: &serde_json::Map<String, Value>,
    ) {
        if self.calls.len() >= MAX_INFERENCE_CALLS_PER_SESSION {
            return;
        }
        let total = info
            .get("total_token_usage")
            .and_then(CodexTokenCounters::from_value);
        let last = info
            .get("last_token_usage")
            .and_then(CodexTokenCounters::from_value);

        if let Some(current_total) = total {
            if self.prev_total == Some(current_total) {
                return;
            }
        }
        let selected = match (last, total, self.prev_total) {
            (Some(last_counters), _, _) if !last_counters.is_all_zero() => last_counters,
            (_, Some(cur_total), Some(prev)) => cur_total.delta_from(prev),
            (_, Some(cur_total), None) => cur_total,
            (Some(last_counters), _, _) => last_counters,
            (None, None, _) => return,
        };
        self.prev_total = total;
        if selected.is_all_zero() {
            return;
        }
        let usage = selected.into_token_usage();
        if usage.completeness() == UsageCompleteness::Missing {
            return;
        }
        let Ok(call_seq) = u32::try_from(self.calls.len()) else {
            return;
        };
        self.calls.push(DiscoveredInferenceCall {
            call_seq,
            native_call_id,
            model_name: model_name.filter(|m| !m.is_empty()).map(str::to_owned),
            timestamp: timestamp.to_owned(),
            usage,
        });
    }

    pub(crate) fn finish(mut self, fallback_ts: &str) -> Vec<DiscoveredInferenceCall> {
        for call in &mut self.calls {
            if call.timestamp.is_empty() {
                call.timestamp = fallback_ts.to_owned();
            }
        }
        self.calls
    }
}

/// Deduplicates Antigravity `PLANNER_RESPONSE` rows by `step_index`.
/// Antigravity reports `input_tokens` excluding `cache_read_tokens`.
#[derive(Default)]
pub(crate) struct AgyUsageAccumulator {
    calls: Vec<AgyCallSlot>,
    index: RapidHashMap<String, usize>,
}

struct AgyCallSlot {
    native_call_id: String,
    model_name: Option<String>,
    timestamp: String,
    raw_input: Option<u64>,
    cache_read: Option<u64>,
    output: Option<u64>,
}

impl AgyUsageAccumulator {
    pub(crate) fn record(
        &mut self,
        native_call_id: String,
        model_name: Option<&str>,
        timestamp: &str,
        value: &Value,
    ) {
        let raw_input = value.get("input_tokens").and_then(Value::as_u64);
        let cache_read = value.get("cache_read_tokens").and_then(Value::as_u64);
        let output = value.get("output_tokens").and_then(Value::as_u64);
        if raw_input.is_none() && cache_read.is_none() && output.is_none() {
            return;
        }
        if let Some(&slot_idx) = self.index.get(&native_call_id) {
            let slot = &mut self.calls[slot_idx];
            slot.raw_input = max_opt(slot.raw_input, raw_input);
            slot.cache_read = max_opt(slot.cache_read, cache_read);
            slot.output = max_opt(slot.output, output);
            if slot.model_name.is_none() {
                slot.model_name = model_name.filter(|m| !m.is_empty()).map(str::to_owned);
            }
            if !timestamp.is_empty() {
                slot.timestamp = timestamp.to_owned();
            }
            return;
        }
        if self.calls.len() >= MAX_INFERENCE_CALLS_PER_SESSION {
            return;
        }
        let slot_idx = self.calls.len();
        self.index.insert(native_call_id.clone(), slot_idx);
        self.calls.push(AgyCallSlot {
            native_call_id,
            model_name: model_name.filter(|m| !m.is_empty()).map(str::to_owned),
            timestamp: timestamp.to_owned(),
            raw_input,
            cache_read,
            output,
        });
    }

    pub(crate) fn finish(self, fallback_ts: &str) -> Vec<DiscoveredInferenceCall> {
        self.calls
            .into_iter()
            .enumerate()
            .filter_map(|(idx, slot)| {
                let input_tokens = slot
                    .raw_input
                    .and_then(|raw| raw.checked_add(slot.cache_read.unwrap_or(0)));
                let usage = TokenUsage {
                    input_tokens,
                    output_tokens: slot.output,
                    cached_input_tokens: slot.cache_read,
                    cache_creation_input_tokens: None,
                    reasoning_output_tokens: None,
                    provider_total_tokens: None,
                    final_response: input_tokens.is_some() && slot.output.is_some(),
                }
                .for_storage();
                if usage.completeness() == UsageCompleteness::Missing {
                    return None;
                }
                let call_seq = u32::try_from(idx).ok()?;
                Some(DiscoveredInferenceCall {
                    call_seq,
                    native_call_id: slot.native_call_id,
                    model_name: slot.model_name,
                    timestamp: if slot.timestamp.is_empty() {
                        fallback_ts.to_owned()
                    } else {
                        slot.timestamp
                    },
                    usage,
                })
            })
            .collect()
    }
}

/// Deduplicates Grok `updates.jsonl` `turn_completed` events by `prompt_id`.
#[derive(Default)]
pub(crate) struct GrokUsageAccumulator {
    calls: Vec<GrokCallSlot>,
    index: RapidHashMap<String, usize>,
}

struct GrokCallSlot {
    native_call_id: String,
    model_name: Option<String>,
    timestamp: String,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cached_input_tokens: Option<u64>,
    cache_creation_input_tokens: Option<u64>,
    reasoning_output_tokens: Option<u64>,
    provider_total_tokens: Option<u64>,
}

impl GrokUsageAccumulator {
    pub(crate) fn record_usage_object(
        &mut self,
        native_call_id: String,
        model_name: Option<&str>,
        timestamp: &str,
        usage_obj: &serde_json::Map<String, Value>,
    ) {
        let input_tokens = usage_obj.get("inputTokens").and_then(Value::as_u64);
        let output_tokens = usage_obj.get("outputTokens").and_then(Value::as_u64);
        let cached_input_tokens = usage_obj.get("cachedReadTokens").and_then(Value::as_u64);
        let cache_creation_input_tokens =
            usage_obj.get("cacheCreationTokens").and_then(Value::as_u64);
        let reasoning_output_tokens = usage_obj.get("reasoningTokens").and_then(Value::as_u64);
        let provider_total_tokens = usage_obj.get("totalTokens").and_then(Value::as_u64);
        if input_tokens.is_none()
            && output_tokens.is_none()
            && cached_input_tokens.is_none()
            && cache_creation_input_tokens.is_none()
            && reasoning_output_tokens.is_none()
            && provider_total_tokens.is_none()
        {
            return;
        }
        if let Some(&slot_idx) = self.index.get(&native_call_id) {
            let slot = &mut self.calls[slot_idx];
            slot.input_tokens = max_opt(slot.input_tokens, input_tokens);
            slot.output_tokens = max_opt(slot.output_tokens, output_tokens);
            slot.cached_input_tokens = max_opt(slot.cached_input_tokens, cached_input_tokens);
            slot.cache_creation_input_tokens = max_opt(
                slot.cache_creation_input_tokens,
                cache_creation_input_tokens,
            );
            slot.reasoning_output_tokens =
                max_opt(slot.reasoning_output_tokens, reasoning_output_tokens);
            slot.provider_total_tokens = max_opt(slot.provider_total_tokens, provider_total_tokens);
            if slot.model_name.is_none() {
                slot.model_name = model_name.filter(|m| !m.is_empty()).map(str::to_owned);
            }
            if !timestamp.is_empty() {
                slot.timestamp = timestamp.to_owned();
            }
            return;
        }
        if self.calls.len() >= MAX_INFERENCE_CALLS_PER_SESSION {
            return;
        }
        let slot_idx = self.calls.len();
        self.index.insert(native_call_id.clone(), slot_idx);
        self.calls.push(GrokCallSlot {
            native_call_id,
            model_name: model_name.filter(|m| !m.is_empty()).map(str::to_owned),
            timestamp: timestamp.to_owned(),
            input_tokens,
            output_tokens,
            cached_input_tokens,
            cache_creation_input_tokens,
            reasoning_output_tokens,
            provider_total_tokens,
        });
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.calls.is_empty()
    }

    pub(crate) fn finish(self, fallback_ts: &str) -> Vec<DiscoveredInferenceCall> {
        self.calls
            .into_iter()
            .enumerate()
            .filter_map(|(idx, slot)| {
                let usage = TokenUsage {
                    input_tokens: slot.input_tokens,
                    output_tokens: slot.output_tokens,
                    cached_input_tokens: slot.cached_input_tokens,
                    cache_creation_input_tokens: slot.cache_creation_input_tokens,
                    reasoning_output_tokens: slot.reasoning_output_tokens,
                    provider_total_tokens: slot.provider_total_tokens,
                    final_response: slot.input_tokens.is_some() && slot.output_tokens.is_some(),
                }
                .for_storage();
                if usage.completeness() == UsageCompleteness::Missing {
                    return None;
                }
                let call_seq = u32::try_from(idx).ok()?;
                Some(DiscoveredInferenceCall {
                    call_seq,
                    native_call_id: slot.native_call_id,
                    model_name: slot.model_name,
                    timestamp: if slot.timestamp.is_empty() {
                        fallback_ts.to_owned()
                    } else {
                        slot.timestamp
                    },
                    usage,
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn claude_deduplicates_streaming_chunks_and_sums_prompt_tokens() {
        let mut acc = ClaudeUsageAccumulator::default();
        let chunk1 = json!({
            "input_tokens": 3,
            "cache_read_input_tokens": 22021,
            "cache_creation_input_tokens": 6186,
            "output_tokens": 2
        });
        let chunk2 = json!({
            "input_tokens": 3,
            "cache_read_input_tokens": 22021,
            "cache_creation_input_tokens": 6186,
            "output_tokens": 999
        });
        acc.record(
            "msg_1".into(),
            Some("claude-opus-4-6"),
            "2026-11-01T10:00:01Z",
            chunk1.as_object().unwrap(),
        );
        acc.record(
            "msg_1".into(),
            Some("claude-opus-4-6"),
            "2026-11-01T10:00:05Z",
            chunk2.as_object().unwrap(),
        );
        let calls = acc.finish("2026-11-01T10:00:00Z");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].usage.input_tokens, Some(28210));
        assert_eq!(calls[0].usage.cached_input_tokens, Some(22021));
        assert_eq!(calls[0].usage.cache_creation_input_tokens, Some(6186));
        assert_eq!(calls[0].usage.output_tokens, Some(999));
        assert_eq!(calls[0].usage.provider_total_tokens, None);
        assert_eq!(calls[0].usage.completeness(), UsageCompleteness::Complete);
        assert_eq!(calls[0].timestamp, "2026-11-01T10:00:05Z");
    }

    #[test]
    fn claude_without_raw_input_tokens_stays_partial() {
        let mut acc = ClaudeUsageAccumulator::default();
        let partial = json!({
            "cache_read_input_tokens": 2000,
            "output_tokens": 120
        });
        acc.record(
            "msg_partial".into(),
            Some("claude-opus-4-6"),
            "2026-11-01T10:00:01Z",
            partial.as_object().unwrap(),
        );
        let calls = acc.finish("2026-11-01T10:00:00Z");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].usage.input_tokens, None);
        assert_eq!(calls[0].usage.output_tokens, Some(120));
        assert_eq!(calls[0].usage.completeness(), UsageCompleteness::Partial);
    }

    #[test]
    fn codex_deduplicates_repeated_totals_and_handles_resume_resets_and_fork_baseline() {
        let mut acc = CodexUsageAccumulator::default();
        let inherited = json!({
            "total_token_usage": { "input_tokens": 5000, "cached_input_tokens": 3000, "cache_write_input_tokens": 0, "output_tokens": 100, "reasoning_output_tokens": 20, "total_tokens": 5100 },
            "last_token_usage": { "input_tokens": 5000, "cached_input_tokens": 3000, "cache_write_input_tokens": 0, "output_tokens": 100, "reasoning_output_tokens": 20, "total_tokens": 5100 }
        });
        acc.seed_baseline(inherited.as_object().unwrap());

        let ev1 = json!({
            "total_token_usage": { "input_tokens": 20764, "cached_input_tokens": 14008, "cache_write_input_tokens": 0, "output_tokens": 369, "reasoning_output_tokens": 88, "total_tokens": 21133 },
            "last_token_usage": { "input_tokens": 15764, "cached_input_tokens": 11008, "cache_write_input_tokens": 0, "output_tokens": 269, "reasoning_output_tokens": 68, "total_tokens": 16033 }
        });
        let ev2_dup = ev1.clone();
        let ev3_reset = json!({
            "total_token_usage": { "input_tokens": 8000, "cached_input_tokens": 4000, "cache_write_input_tokens": 0, "output_tokens": 71, "reasoning_output_tokens": 0, "total_tokens": 8071 },
            "last_token_usage": { "input_tokens": 8000, "cached_input_tokens": 4000, "cache_write_input_tokens": 0, "output_tokens": 71, "reasoning_output_tokens": 0, "total_tokens": 8071 }
        });
        acc.record(
            "line-1".into(),
            Some("gpt-5.4"),
            "2026-11-01T10:00:01Z",
            ev1.as_object().unwrap(),
        );
        acc.record(
            "line-2".into(),
            Some("gpt-5.4"),
            "2026-11-01T10:00:02Z",
            ev2_dup.as_object().unwrap(),
        );
        acc.record(
            "line-3".into(),
            Some("gpt-5.4"),
            "2026-11-01T10:00:03Z",
            ev3_reset.as_object().unwrap(),
        );
        let calls = acc.finish("2026-11-01T10:00:00Z");
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].usage.input_tokens, Some(15764));
        assert_eq!(calls[0].usage.cached_input_tokens, Some(11008));
        assert_eq!(calls[0].usage.output_tokens, Some(269));
        assert_eq!(calls[0].usage.reasoning_output_tokens, Some(68));
        assert_eq!(calls[1].usage.input_tokens, Some(8000));
        assert_eq!(calls[1].usage.output_tokens, Some(71));
    }

    #[test]
    fn agy_sums_uncached_and_cache_read_input_tokens_and_merges_sparse_duplicates() {
        let mut acc = AgyUsageAccumulator::default();
        let full = json!({
            "input_tokens": 6201,
            "cache_read_tokens": 10458,
            "output_tokens": 640
        });
        let sparse_dup = json!({
            "output_tokens": 700
        });
        acc.record(
            "step-5".into(),
            Some("gemini-4-neon-high"),
            "2026-11-30T18:58:13Z",
            &full,
        );
        acc.record(
            "step-5".into(),
            Some("gemini-4-neon-high"),
            "2026-11-30T18:58:14Z",
            &sparse_dup,
        );
        let calls = acc.finish("2026-11-30T18:58:00Z");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].usage.input_tokens, Some(16659));
        assert_eq!(calls[0].usage.cached_input_tokens, Some(10458));
        assert_eq!(calls[0].usage.output_tokens, Some(700));
        assert_eq!(calls[0].usage.provider_total_tokens, None);
    }

    #[test]
    fn grok_deduplicates_by_prompt_id_without_erasing_counters() {
        let mut acc = GrokUsageAccumulator::default();
        let u = json!({
            "inputTokens": 685805,
            "outputTokens": 9691,
            "totalTokens": 695496,
            "cachedReadTokens": 557696,
            "cacheCreationTokens": 0,
            "reasoningTokens": 1200
        });
        let sparse = json!({
            "outputTokens": 9700
        });
        acc.record_usage_object(
            "p1".into(),
            Some("grok-4.6"),
            "2026-11-01T10:00:01Z",
            u.as_object().unwrap(),
        );
        acc.record_usage_object(
            "p1".into(),
            Some("grok-4.6"),
            "2026-11-01T10:00:02Z",
            sparse.as_object().unwrap(),
        );
        let calls = acc.finish("2026-11-01T10:00:00Z");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].usage.input_tokens, Some(685805));
        assert_eq!(calls[0].usage.cached_input_tokens, Some(557696));
        assert_eq!(calls[0].usage.output_tokens, Some(9700));
        assert_eq!(calls[0].usage.reasoning_output_tokens, Some(1200));
        assert_eq!(calls[0].usage.provider_total_tokens, Some(695496));
    }
}
