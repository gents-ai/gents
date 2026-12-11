use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum CacheEvidenceKindWire {
    Unknown,
    NoPriorTouch,
    Touched,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum CandidateRowKindWire {
    Ordinary,
    RuntimeContext,
    AssistantCall,
    ToolResult,
}

#[test]
fn should_advance_prune_cursor_matches_lean() {
    use gents_lean_vocab::families::compaction_prune_cursor_should_advance_prune_cursor as family;
    family::replay(|input: &family::Input<PruningMode>| {
        should_advance_prune_cursor(
            input.mode,
            input.resume_same_request,
            input.cache_cold,
            input.meets_reclaim_floor,
            input.has_candidate,
        )
    });
}

#[test]
fn preserve_result_gate_matches_lean() {
    use gents_lean_vocab::families::compaction_prune_cursor_preserve_result_gate as family;
    family::replay(|input: &family::Input| {
        preserve_result_gate(
            input.covered_by_prune_cursor,
            input.protected_tool,
            input.below_min_bytes,
        )
    });
}

#[test]
fn decide_prune_write_finite_matches_lean() {
    use gents_lean_vocab::families::compaction_prune_cursor_decide_prune_write_finite as family;
    family::replay(|input: &family::Input<ExistingMatch>| {
        decide_prune_write_finite(
            input.prune_tip_matches,
            input.compaction_tip_matches,
            input.cursor_valid,
            input.source_manifest_valid,
            input.reclaim_meets_floor,
            input.existing,
        )
    });
}

#[test]
fn cold_reclaim_floor_matches_lean() {
    use gents_lean_vocab::families::prune_cursor_cold_reclaim_floor_cases as family;
    family::replay(|input: &family::ColdReclaimFloorInput| {
        meets_cold_reclaim_floor(input.net_reclaimed_bytes)
    });
}

#[test]
fn cache_freshness_matches_lean() {
    use gents_lean_vocab::families::prune_cursor_cache_freshness_cases as family;
    family::replay(
        |input: &family::CacheFreshnessInput<CacheEvidenceKindWire>| {
            let evidence = match (input.kind, input.started_at_sec, input.write_ttl_sec) {
                (CacheEvidenceKindWire::Unknown, _, _) => CacheEvidence::Unknown,
                (CacheEvidenceKindWire::NoPriorTouch, _, _) => CacheEvidence::NoPriorTouch,
                (CacheEvidenceKindWire::Touched, Some(started_at_sec), Some(write_ttl_sec)) => {
                    CacheEvidence::Touched {
                        started_at_sec,
                        write_ttl_sec,
                    }
                }
                (CacheEvidenceKindWire::Touched, _, _) => CacheEvidence::Unknown,
            };
            classify_cache(evidence, input.now_sec)
        },
    );
}

#[test]
fn provider_ttl_matches_lean() {
    use gents_lean_vocab::families::prune_cursor_provider_ttl_cases as family;
    family::replay(|input: &family::ProviderTtlInput<OpenAiRetention>| {
        effective_ttl_seconds(
            &input.provider,
            input.claude_subscriber,
            input.claude_main_thread,
            input.claude_using_overage,
            input.open_ai_retention,
            input.override_seconds,
        )
    });
}

#[test]
fn anchor_compatible_matches_lean() {
    use gents_lean_vocab::families::prune_cursor_anchor_compatible_cases as family;
    family::replay(|input: &family::AnchorCompatibleInput| {
        anchor_compatible(input.anchor_prune_gen, input.active_prune_gen)
    });
}

#[test]
fn effective_prune_cursor_matches_lean() {
    use gents_lean_vocab::families::prune_cursor_effective_prune_cursor_cases as family;
    family::replay(|input: &family::EffectiveCursorInput| {
        let chain = input
            .latest_prune_cursor
            .map(|c| {
                vec![PruneFact {
                    request_doc_id: "1".to_owned(),
                    pruned_through_sequence: c,
                    compaction_generation_len: 0,
                    messages_pruned: 1,
                    bytes_reclaimed: COLD_MIN_RECLAIM_BYTES as u64,
                    source_messages: Vec::new(),
                }]
            })
            .unwrap_or_default();
        effective_prune_cursor(input.compaction_cursor, &chain)
    });
}

#[test]
fn candidate_prune_cursor_matches_lean() {
    use gents_lean_vocab::families::prune_cursor_candidate_prune_cursor_cases as family;
    family::replay(
        |input: &family::CandidateCursorInput<CandidateRowKindWire>| {
            let rows: Vec<CandidateRow> = input
                .rows
                .iter()
                .map(|row| CandidateRow {
                    sequence: row.sequence,
                    kind: match row.kind {
                        CandidateRowKindWire::Ordinary => CandidateRowKind::Ordinary,
                        CandidateRowKindWire::RuntimeContext => CandidateRowKind::RuntimeContext,
                        CandidateRowKindWire::AssistantCall => {
                            CandidateRowKind::AssistantCalls(vec![row
                                .call_id
                                .unwrap_or(0)
                                .to_string()])
                        }
                        CandidateRowKindWire::ToolResult => {
                            CandidateRowKind::ToolResult(row.call_id.unwrap_or(0).to_string())
                        }
                    },
                    tokens: row.tokens,
                })
                .collect();
            candidate_prune_cursor(
                &rows,
                input.compaction_cursor,
                input.prior_prune_cursor,
                input.active_request_min_seq,
                input.keep_recent_tokens,
            )
        },
    );
}

#[test]
fn prune_write_matches_lean() {
    use gents_lean_vocab::families::prune_cursor_prune_write_cases as family;
    let to_pinned = |w: &family::PinnedMessageWire| PinnedSourceMessage {
        doc_id: w.doc_id.to_string(),
        sequence: w.sequence,
        commit_cid: w.commit_cid.to_string(),
    };
    let to_fact = |w: &family::PruneFactWire| PruneFact {
        request_doc_id: w.request_doc_id.to_string(),
        pruned_through_sequence: w.pruned_through_sequence,
        compaction_generation_len: w.compaction_generation_len,
        messages_pruned: w.messages_pruned,
        bytes_reclaimed: w.bytes_reclaimed,
        source_messages: w.source_messages.iter().map(to_pinned).collect(),
    };
    family::replay(|input: &family::PruneWriteInput| {
        let chain: Vec<PruneFact> = input.prior_entries.iter().map(to_fact).collect();
        let candidate = to_fact(&input.candidate);
        let stored: Vec<PinnedSourceMessage> = input.stored.iter().map(to_pinned).collect();
        decide_write(
            &chain,
            input.expected_prune_gen_len as usize,
            input.actual_compaction_gen_len,
            input.compaction_cursor,
            input.active_request_min_seq,
            input.pair_safe,
            &candidate,
            &stored,
        )
    });
}
