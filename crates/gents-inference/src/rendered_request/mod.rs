pub mod commits;
pub mod encoding;
#[cfg(feature = "embedded-node")]
pub mod sink;

pub use gents_loop::rendered_request::{
    build_rendered_completion_request, canonical_json, canonical_json_string, capture_key,
    sha256_canonical_json,
};
pub use gents_loop::rendered_request::{
    scope, transport, AdmissionJoin, AssemblyBuildPath, AssemblyTrace, AssistantMessageId,
    CaptureOrderKey, CaptureScope, CaptureScopeKind, CaptureSeam, ContextAccounting,
    ContextCompactionReason, ContextInputComponents, ParsedProvenance, ProvenanceManifest,
    ProvenanceStatus, ProviderRoute, RenderedAttempt, RenderedCompletionRequest,
    RenderedRequestCaptureFactory, RenderedRequestCaptureSink, RenderedRequestCapturingHttpClient,
    RenderedRequestComponents, RenderedRequestContext, RenderedRequestSource, ThreadedToolResult,
    ASSEMBLY_TRACE_VERSION, CAPTURE_VERSION, CONTEXT_ACCOUNTING_VERSION,
    PROVENANCE_MANIFEST_VERSION,
};
#[cfg(all(feature = "embedded-node", any(test, feature = "test-fixtures")))]
pub use sink::defra_rendered_request_capture_factory_for_signer;
#[cfg(feature = "embedded-node")]
pub use sink::{
    defra_rendered_request_capture_factory_for_agent,
    defra_rendered_request_capture_factory_for_agent_with_cache, BlockPinCache,
    DefraRenderedRequestSink,
};

/// The kind guard keeps the sending call's admission join honest if a caller
/// wires the wrong capture scope. One-shot captures never join because their
/// calls carry no admission.
fn admission_join_for_scope(
    capture_scope: &str,
    admission: Option<&gents_loop::provider_call::admission::AdmissionCallContext>,
) -> Option<AdmissionJoin> {
    let join = admission?.current_join()?;
    let scope_kind = capture_scope.parse::<CaptureScope>().ok()?.kind;
    admission_kind_matches_scope(join.call_kind, scope_kind).then_some(AdmissionJoin {
        call_id: join.call_id,
        call_seq: join.call_seq,
    })
}

/// produces captures of which [`CaptureScopeKind`]. `OneShot` maps to nothing:
/// one-shot runs have no admission scope at all, so a join observed under a
/// oneshot capture could only be another loop's call.
pub(crate) fn admission_kind_matches_scope(
    call_kind: gents_loop::provider_call::admission::CallKind,
    scope_kind: CaptureScopeKind,
) -> bool {
    use gents_loop::provider_call::admission::CallKind;

    matches!(
        (call_kind, scope_kind),
        (CallKind::Inference, CaptureScopeKind::Inference)
            | (CallKind::Compaction, CaptureScopeKind::Compaction)
            | (CallKind::Compaction, CaptureScopeKind::CompactionFallback)
            | (CallKind::OneOff, CaptureScopeKind::Title)
            | (CallKind::OneOff, CaptureScopeKind::AccessReview)
    )
}

pub fn context_for_claimed_request(
    request: &gents_protocol::row::AgentRequest,
    request_commit_cid: &str,
    model_name: String,
    provider_family: Option<String>,
) -> RenderedRequestContext {
    RenderedRequestContext {
        request_doc_id: request.doc_id.clone(),
        request_commit_cid: request_commit_cid.to_string(),
        request_id: request.request_id.clone(),
        node_did: request.node_did.clone(),
        requester_did: request.requester_did.clone().unwrap_or_default(),
        agent_did: request.agent_did.clone(),
        session_id: request.session_id.clone(),
        model_name,
        provider_family,
    }
}

pub fn scope_from_factory(
    context: RenderedRequestContext,
    factory: Option<&RenderedRequestCaptureFactory>,
) -> Option<std::sync::Arc<scope::RequestCaptureScope>> {
    let factory = factory?;
    let sink = factory(context.clone());
    Some(std::sync::Arc::new(
        scope::RequestCaptureScope::new(context, sink)
            .with_admission_join_lookup(std::sync::Arc::new(admission_join_for_scope)),
    ))
}

pub async fn load_scope_allocations(
    access: &gents_store::config_client::ConfigAccess,
    request: &gents_protocol::row::AgentRequest,
) -> anyhow::Result<Vec<CaptureScope>> {
    use anyhow::Context;
    let doc = gents_store::graphql::escape_graphql_string(&request.doc_id);
    let response = access
        .execute(&format!(r#"{{ RenderedRequest(filter: {{ request_doc_id: {{ _eq: "{doc}" }} }}) {{ request_doc_id node_did requester_did session_id capture_scope }} }}"#))
        .await?;
    let rows = response
        .pointer("/data/RenderedRequest")
        .and_then(serde_json::Value::as_array)
        .context("resumed capture scope query omitted rows")?;
    rows.iter()
        .map(|row| {
            anyhow::ensure!(
                row["request_doc_id"].as_str() == Some(request.doc_id.as_str())
                    && row["node_did"].as_str() == Some(request.node_did.as_str())
                    && row["session_id"].as_str() == Some(request.session_id.as_str())
                    && row["requester_did"].as_str().unwrap_or_default()
                        == request.requester_did.as_deref().unwrap_or_default(),
                "resumed capture crossed its request scope"
            );
            let label = row["capture_scope"]
                .as_str()
                .context("capture omitted its scope")?;
            label.parse::<CaptureScope>().map_err(anyhow::Error::new)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[nuclei::test]
    async fn manifest_block_batch_reads_only_requested_physical_documents() {
        use gents_store::config_client::ConfigAccess;
        use gents_store::graphql::escape_graphql_string;

        let node = std::sync::Arc::new(
            gents_store::test_support::node_builder()
                .build()
                .await
                .unwrap(),
        );
        gents_store::schema::ensure_runtime_schemas(&node)
            .await
            .unwrap();

        async fn create_block(
            node: &std::sync::Arc<defra_node::Node>,
            text: &str,
        ) -> (String, Vec<u8>) {
            let bytes = text.as_bytes().to_vec();
            let key = encoding::block_content_key(&bytes);
            let mutation = format!(
                r#"mutation {{ create_RenderedRequestBlock(input: {{
                    content_key: "{key}", payload: "{}", byte_len: {}
                }}) {{ _docID }} }}"#,
                escape_graphql_string(text),
                bytes.len(),
            );
            let created = ConfigAccess::write_local_response(node, "test.capture_block", &mutation)
                .await
                .unwrap();
            let data = created.data.unwrap();
            let doc_id = data.as_object().unwrap().values().next().unwrap()[0]["_docID"]
                .as_str()
                .unwrap()
                .to_owned();
            (doc_id, bytes)
        }

        let (requested_id, requested_bytes) = create_block(&node, "requested block").await;
        let (unrequested_id, _) = create_block(&node, "unrequested block").await;
        let requested_entry = encoding::ManifestEntry {
            doc_id: requested_id.clone(),
            content_key: encoding::block_content_key(&requested_bytes),
            field_commit_cid: String::new(),
            byte_len: requested_bytes.len() as u64,
        };
        let missing_entry = encoding::ManifestEntry {
            doc_id: document::DocID::new_v0_from_seed("missing-manifest-block").to_string(),
            content_key: "missing-content-key".into(),
            field_commit_cid: "missing-commit".into(),
            byte_len: 10,
        };
        let missing_id = missing_entry.doc_id.clone();

        let mut cache = std::collections::BTreeMap::new();
        read_manifest_blocks(
            &ConfigAccess::local(node.clone()),
            &[requested_entry.clone(), missing_entry],
            &mut cache,
        )
        .await
        .unwrap();

        let cached = cache
            .get(&requested_id)
            .expect("requested block was loaded");
        assert_eq!(cached.bytes, requested_bytes);
        assert_eq!(cached.content_key, requested_entry.content_key);
        assert!(!cache.contains_key(&missing_id));
        assert!(!cache.contains_key(&unrequested_id));
        node.shutdown().await.expect("node shutdown");
    }

    fn capture_text(len: usize) -> String {
        let mut state = 0x243F_6A88_85A3_08D3_u64;
        let mut out = String::with_capacity(len);
        while out.len() < len {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            out.push(char::from(b'a' + (state % 26) as u8));
        }
        out
    }

    fn manifest_body() -> Value {
        let mut body = serde_json::json!({"model": "m", "stream": true, "request": 7});
        body["padding"] = serde_json::json!(capture_text(6000));
        body
    }

    /// A capture of `manifest_body()` whose blocks `block-{n}` are committed
    /// as `witness-{n}`, under a root node stored as the last block.
    fn manifest_capture() -> (String, Vec<(String, String, Vec<u8>)>) {
        let canonical = canonical_json_string(&manifest_body()).unwrap();
        let chunks = encoding::chunk_capture_body(&canonical);
        assert!(chunks.len() > 1, "fixture must span several blocks");
        let mut blocks = chunks
            .into_iter()
            .enumerate()
            .map(|(index, chunk)| (format!("witness-{index}"), chunk.content_key, chunk.bytes))
            .collect::<Vec<_>>();
        let entries = blocks
            .iter()
            .enumerate()
            .map(|(index, (witness, key, bytes))| encoding::ManifestEntry {
                doc_id: format!("block-{index}"),
                content_key: key.clone(),
                field_commit_cid: witness.clone(),
                byte_len: u64::try_from(bytes.len()).unwrap(),
            })
            .collect::<Vec<_>>();
        let root = root_node(
            format!("block-{}", blocks.len()),
            format!("witness-{}", blocks.len()),
            &entries,
        );
        blocks.push((
            root.field_commit_cid.clone(),
            root.content_key.clone(),
            serde_json::to_vec(&entries).unwrap(),
        ));
        let tree = encode_root_tree(root, entries.len());
        (encoding::encode_container(&tree, &tree).unwrap(), blocks)
    }

    /// The entry pinning a manifest node document holding `children`.
    fn root_node(
        doc_id: String,
        field_commit_cid: String,
        children: &[encoding::ManifestEntry],
    ) -> encoding::ManifestEntry {
        let bytes = serde_json::to_vec(children).unwrap();
        encoding::ManifestEntry {
            doc_id,
            content_key: encoding::block_content_key(&bytes),
            field_commit_cid,
            byte_len: u64::try_from(bytes.len()).unwrap(),
        }
    }

    fn encode_root_tree(root: encoding::ManifestEntry, leaves: usize) -> encoding::EncodedJson {
        encoding::encode_tree(encoding::ManifestTree {
            root,
            height: 1,
            leaves,
        })
        .unwrap()
    }

    use crate::test_support::doubles::{ManifestStore, MisreferencingBlockStore};

    /// Decodes `stored` uncached and through a cache that already read
    /// `captured`, the unfaulted capture of `expected`, through the same
    /// reader: a cached block must not skip the witness checks.
    async fn stored_decode_observation(
        reader: &(dyn CaptureBlockReader + Sync),
        version: u32,
        captured: &str,
        stored: &str,
        expected: &Value,
        kinds: &[CapturePayloadKind],
    ) -> (Option<u64>, Option<String>) {
        let mut observed = Vec::new();
        for kind in kinds {
            let mut cache = CaptureReadCache::default();
            let _ =
                decode_capture_json_from_cached(reader, version, captured, *kind, &mut cache).await;
            for decoded in [
                decode_capture_json_from(reader, version, stored, *kind).await,
                decode_capture_json_from_cached(reader, version, stored, *kind, &mut cache).await,
            ] {
                observed.push(match decoded {
                    Ok(value) => {
                        assert_eq!(
                            &value, expected,
                            "decoded value is not the captured request"
                        );
                        (
                            Some(value["request"].as_u64().expect("decoded request")),
                            None,
                        )
                    }
                    Err(error) => (
                        None,
                        Some(
                            match error {
                                CaptureReadError::Store(_) => "store_read",
                                CaptureReadError::Unverified(_) => "unverified",
                            }
                            .to_owned(),
                        ),
                    ),
                });
            }
        }
        assert!(
            observed.windows(2).all(|pair| pair[0] == pair[1]),
            "every payload kind and the cached read must agree: {observed:?}"
        );
        observed.remove(0)
    }

    #[nuclei::test]
    async fn stored_capture_reads_match_the_lean_decode_model() {
        use std::collections::BTreeMap;
        let (manifest, blocks) = manifest_capture();
        for case in gents_lean_vocab::families::contract_cases_rendered_capture_stored_decode::cases::<
            String,
            String,
        >() {
            let byte_len = blocks[0].2.len();
            let mut store = ManifestStore::healthy(&blocks);
            match case.input.fault.as_str() {
                "intact" => {}
                "store_unavailable" => store.fail_queries = true,
                "absent" => {
                    store = ManifestStore::broken(&blocks, BTreeMap::from([(0usize, None)]))
                }
                "rewritten" => {
                    store = ManifestStore::broken(
                        &blocks,
                        BTreeMap::from([(0usize, Some((blocks[0].2.clone(), "changed".into())))]),
                    )
                }
                "short" => {
                    store = ManifestStore::broken(
                        &blocks,
                        BTreeMap::from([(
                            0usize,
                            Some((blocks[0].2[..byte_len - 1].to_vec(), blocks[0].0.clone())),
                        )]),
                    )
                }
                other => panic!("stored decode fault {other}"),
            }
            let (decoded_request, failure) = stored_decode_observation(
                &store,
                CAPTURE_VERSION,
                &manifest,
                &manifest,
                &manifest_body(),
                &[
                    CapturePayloadKind::RequestBody,
                    CapturePayloadKind::ProvenancePayload,
                ],
            )
            .await;
            case.check(gents_lean_vocab::families::contract_cases_rendered_capture_stored_decode::StoredDecodeOutput {
                decoded_request,
                failure,
            });
        }
    }

    #[nuclei::test]
    async fn rendered_capture_block_turns_match_the_lean_model() {
        let mut body = serde_json::json!({"model": "m", "stream": true});
        body["padding"] = serde_json::json!(capture_text(6000));
        let canonical = canonical_json_string(&body).unwrap();
        let chunks = encoding::chunk_capture_body(&canonical);
        assert!(chunks.len() > 1, "fixture must span several blocks");

        let wrong_payload = "z".repeat(chunks[0].bytes.len());
        assert_ne!(
            encoding::block_content_key(wrong_payload.as_bytes()),
            chunks[0].content_key
        );
        let mut docs = vec![(
            "block-wrong".to_string(),
            wrong_payload,
            "wrong-commit".to_string(),
        )];
        let healthy = chunks
            .iter()
            .enumerate()
            .map(|(index, chunk)| {
                docs.push((
                    format!("block-{index}"),
                    String::from_utf8(chunk.bytes.clone()).unwrap(),
                    format!("witness-{index}"),
                ));
                encoding::ManifestEntry {
                    doc_id: format!("block-{index}"),
                    content_key: chunk.content_key.clone(),
                    field_commit_cid: format!("witness-{index}"),
                    byte_len: u64::try_from(chunk.bytes.len()).unwrap(),
                }
            })
            .collect::<Vec<_>>();
        let mut turns = std::collections::BTreeMap::new();
        for state in ["healthy", "wrong_payload", "absent"] {
            let mut entries = healthy.clone();
            match state {
                "wrong_payload" => {
                    entries[0].doc_id = "block-wrong".into();
                    entries[0].field_commit_cid = "wrong-commit".into();
                }
                "absent" => entries[0].doc_id = "block-absent".into(),
                _ => {}
            }
            let root = root_node(
                format!("root-{state}"),
                format!("root-{state}-commit"),
                &entries,
            );
            docs.push((
                root.doc_id.clone(),
                serde_json::to_string(&entries).unwrap(),
                root.field_commit_cid.clone(),
            ));
            let tree = encode_root_tree(root, entries.len());
            turns.insert(state, encoding::encode_container(&tree, &tree).unwrap());
        }
        let store = MisreferencingBlockStore { docs };
        let outcome_of = |decoded: std::result::Result<Value, CaptureReadError>| -> String {
            match decoded {
                Ok(value) if value == body => "verbatim".into(),
                Ok(_) => "altered".into(),
                Err(CaptureReadError::Store(_)) => "store_failure".into(),
                Err(error)
                    if error
                        .to_string()
                        .contains("does not hash to its content key") =>
                {
                    "content_key_mismatch".into()
                }
                Err(_) => "verification_failure".into(),
            }
        };

        let cases = gents_lean_vocab::families::rendered_capture_block_turns_sequence::cases::<
            String,
            String,
        >();
        for case in &cases {
            let mut cache = CaptureReadCache::default();
            let mut outcomes = Vec::new();
            for state in [&case.input.first, &case.input.second, &case.input.third] {
                let turn = turns
                    .get(state.as_str())
                    .unwrap_or_else(|| panic!("unknown block state {state}"));
                let decoded = decode_capture_json_from_cached(
                    &store,
                    CAPTURE_VERSION,
                    turn,
                    CapturePayloadKind::RequestBody,
                    &mut cache,
                )
                .await;
                outcomes.push(outcome_of(decoded));
            }
            case.check(
                gents_lean_vocab::families::rendered_capture_block_turns_sequence::BlockTurnOutput {
                    first: outcomes[0].clone(),
                    second: outcomes[1].clone(),
                    third: outcomes[2].clone(),
                },
            );
        }
    }

    fn agent_request() -> gents_protocol::row::AgentRequest {
        gents_protocol::row::AgentRequest {
            retry_parent_request_doc_id: None,
            purpose: gents_protocol::request_admission::RequestPurpose::Normal,
            doc_id: "doc-1".to_string(),
            request_id: "request-1".to_string(),
            node_did: "did:key:test".to_string(),
            requester_did: None,
            agent_did: "behavior".to_string(),
            session_id: "session".to_string(),
            content: "hi".to_string(),
            max_total_tokens: None,
            max_turns: None,
            input: Default::default(),
            execution_origin: None,
            created_at: String::new(),
            deadline: None,
            execution_generation: None,
            execution_lease_expires_at: None,
            execution_lease_secs: None,
            request_hop: 0,
            interrupt_generation: None,
            caused_by_parent_request_id: None,
            caused_by_parent_request_doc_id: None,
            caused_by_parent_tool_call_id: None,
            caused_by_parent_tool_call_doc_id: None,
            caused_by_trigger_id: None,
            caused_by_trigger_kind: None,
            caused_by_source_doc_id: None,
            caused_by_correlation: None,
            caused_by_trigger_context: None,
            workspace_id: None,
            workspace_authority: None,
            workspace_owner_node_did: None,
            workspace_seal_hash: None,
            executed_model_name: None,
            executed_reasoning_effort: None,
            executed_service_tier: None,
            executed_inference_profile_id: None,
            executed_runtime_generation: None,
        }
    }

    #[test]
    fn context_for_request_carries_an_absent_requester_as_empty() {
        let mut request = agent_request();
        request.requester_did = None;
        let context = context_for_claimed_request(&request, "", "test-model".to_string(), None);
        assert_eq!(context.requester_did, "");

        request.requester_did = Some("did:key:requester".to_string());
        let context = context_for_claimed_request(&request, "", "test-model".to_string(), None);
        assert_eq!(context.requester_did, "did:key:requester");
    }

    #[test]
    fn admission_kinds_map_to_their_capture_scopes() {
        use gents_loop::provider_call::admission::CallKind;

        let cases = [
            (CallKind::Inference, CaptureScopeKind::Inference, true),
            (CallKind::Inference, CaptureScopeKind::Compaction, false),
            (CallKind::Compaction, CaptureScopeKind::Compaction, true),
            (
                CallKind::Compaction,
                CaptureScopeKind::CompactionFallback,
                true,
            ),
            (CallKind::Compaction, CaptureScopeKind::Inference, false),
            (CallKind::OneOff, CaptureScopeKind::Title, true),
            (CallKind::OneOff, CaptureScopeKind::OneShot, false),
            (CallKind::Inference, CaptureScopeKind::OneShot, false),
            (CallKind::Scheduled, CaptureScopeKind::Inference, false),
        ];
        for (call_kind, scope_kind, expected) in cases {
            assert_eq!(
                admission_kind_matches_scope(call_kind, scope_kind),
                expected,
                "{call_kind:?} vs {scope_kind:?}"
            );
        }
    }

    #[test]
    fn block_scope_keys_match_the_lean_storage_identity() {
        gents_lean_vocab::families::block_scope_storage_identity::replay(|i| {
            let first = sink::BlockScope {
                session_doc_id: i.first_session.clone(),
                agent_did: String::new(),
            };
            let second = sink::BlockScope {
                session_doc_id: i.second_session.clone(),
                agent_did: String::new(),
            };
            first.key(&i.first_digest) == second.key(&i.second_digest)
        });
    }

    #[test]
    fn capture_store_read_error_preserves_transient_store_classification() {
        let timeout = gents_store::config_client::ConfigClientError::EmbeddedGraphqlErrors {
            errors: vec![query::QueryResponseError::new(
                "query execution timed out after 30 seconds; raise or turn off the node's query timeout: api.query_timeout",
            )],
        };
        let wrapped =
            CaptureReadError::Store(CaptureStoreReadError::new(anyhow::Error::new(timeout)));
        assert_eq!(
            gents_store::config_client::transient_store_class_in(&wrapped),
            gents_store::config_client::StoreTransientClass::TransientUnknownOutcome
        );
        let erased = wrapped.into_anyhow();
        assert_eq!(
            gents_store::config_client::transient_store_class_in(erased.as_ref()),
            gents_store::config_client::StoreTransientClass::TransientUnknownOutcome
        );
        assert!(gents_store::config_client::is_transient_store_failure_in(
            erased.as_ref()
        ));
    }

    #[test]
    fn capture_reconcile_error_preserves_transient_lookup_classification() {
        let timeout = || {
            anyhow::Error::new(
                gents_store::config_client::ConfigClientError::EmbeddedGraphqlErrors {
                    errors: vec![query::QueryResponseError::new(
                        "query execution timed out after 30 seconds; raise or turn off the node's query timeout: api.query_timeout",
                    )],
                },
            )
        };
        let ambiguous_create =
            anyhow::anyhow!("unique constraint violation").context("creating rendered request");
        let combined = anyhow::Error::new(sink::CaptureReconcileError::new(
            ambiguous_create,
            timeout().context("reconciling rendered request"),
        ));
        assert!(gents_store::config_client::is_transient_store_failure_in(
            combined.as_ref()
        ));
        let rendered = combined.to_string();
        assert!(
            rendered.contains("unique constraint violation")
                && rendered.contains("creating rendered request")
                && rendered.contains("query execution timed out after 30 seconds")
                && rendered.contains("reconciling rendered request"),
            "display must preserve full error chains on both causes: {rendered}"
        );

        let denied_create =
            anyhow::Error::new(gents_store::config_client::ConfigClientError::Database(
                gents_protocol::database_error::GraphqlFailure::new(
                    "create",
                    serde_json::json!([{"message": "not authorized to perform operation"}]),
                ),
            ));
        let denied = anyhow::Error::new(sink::CaptureReconcileError::new(denied_create, timeout()));
        assert!(!gents_store::config_client::is_transient_store_failure_in(
            denied.as_ref()
        ));
    }

    #[nuclei::test]
    async fn capture_block_content_key_lookup_uses_exact_match_instead_of_session_prefix_scan() {
        use gents_store::config_client::ConfigAccess;
        use gents_store::graphql::escape_graphql_string;

        let node = std::sync::Arc::new(
            gents_store::test_support::node_builder()
                .build()
                .await
                .unwrap(),
        );
        gents_store::schema::ensure_runtime_schemas(&node)
            .await
            .unwrap();

        async fn seed_block(
            node: &std::sync::Arc<defra_node::Node>,
            session_doc_id: Option<&str>,
            text: &str,
        ) -> (String, String) {
            let key = encoding::block_content_key(text.as_bytes());
            let session_field = session_doc_id
                .map(|id| format!(r#"session_doc_id: "{}","#, escape_graphql_string(id)))
                .unwrap_or_default();
            let mutation = format!(
                r#"mutation {{ create_RenderedRequestBlock(input: {{
                    {session_field}
                    content_key: "{key}",
                    payload: "{}",
                    byte_len: {}
                }}) {{ _docID }} }}"#,
                escape_graphql_string(text),
                text.len(),
            );
            let created =
                ConfigAccess::write_local_response(node, "test.block_scan_seed", &mutation)
                    .await
                    .unwrap();
            let data = created.data.unwrap();
            let doc_id = data.as_object().unwrap().values().next().unwrap()[0]["_docID"]
                .as_str()
                .unwrap()
                .to_owned();
            (doc_id, key)
        }

        let session_a = "bae-session-a";
        let session_b = "bae-session-b";
        for index in 0..24 {
            seed_block(&node, Some(session_a), &format!("unrelated-block-{index}")).await;
        }
        let (doc_a1, key_1) = seed_block(&node, Some(session_a), "shared-system-prompt").await;
        let (doc_a2, key_2) = seed_block(&node, Some(session_a), "shared-tool-schema").await;
        let (_doc_b1, _) = seed_block(&node, Some(session_b), "shared-system-prompt").await;
        let (_doc_b2, _) = seed_block(&node, Some(session_b), "shared-tool-schema").await;
        let (_unbound, _) = seed_block(&node, None, "shared-system-prompt").await;

        fn sum_metric(value: &Value, key: &str) -> u64 {
            match value {
                Value::Object(map) => {
                    let direct = map.get(key).and_then(Value::as_u64).unwrap_or(0);
                    direct + map.values().map(|v| sum_metric(v, key)).sum::<u64>()
                }
                Value::Array(items) => items.iter().map(|v| sum_metric(v, key)).sum(),
                _ => 0,
            }
        }

        fn explain_document(rendered: &gents_protocol::document_query::Rendered) -> String {
            let trimmed = rendered.document.trim_start();
            if let Some(rest) = trimmed.strip_prefix("query") {
                if let Some(brace) = rest.find('{') {
                    return format!(
                        "query {} @explain(type: execute) {}",
                        rest[..brace].trim(),
                        &rest[brace..]
                    );
                }
            }
            format!("query @explain(type: execute) {trimmed}")
        }

        let access = ConfigAccess::local(node.clone());
        let scope = sink::BlockScope {
            session_doc_id: session_a.to_owned(),
            agent_did: String::new(),
        };

        // Multi-key lookup: exact composite `(content_key, session_doc_id)`
        // `ExactMatch` per alias — neither the 24 unrelated session_a blocks,
        // nor session_b's copies, nor the unbound row are fetched.
        let multi = sink::stored_blocks_query(&scope, &[key_1.as_str(), key_2.as_str()]);
        let rows = access.read(&multi).await.unwrap();
        let data = rows["data"].as_object().unwrap();
        let found: std::collections::BTreeMap<String, String> = ["view_0", "view_1"]
            .into_iter()
            .flat_map(|alias| data[alias].as_array().unwrap().iter())
            .map(|row| {
                (
                    row["content_key"].as_str().unwrap().to_owned(),
                    row["_docID"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        assert_eq!(
            found,
            std::collections::BTreeMap::from([
                (key_1.clone(), doc_a1.clone()),
                (key_2.clone(), doc_a2)
            ])
        );
        let explained = access
            .execute_with_variables(&explain_document(&multi), &multi.variables)
            .await
            .unwrap();
        let explain = &explained["data"]["explain"];
        let doc_fetches = sum_metric(explain, "docFetches");
        let index_fetches = sum_metric(explain, "indexFetches");
        assert!(
            doc_fetches == 2 && index_fetches == 2,
            "multi-key lookup must fetch only the 2 matching composite entries (docFetches={doc_fetches}, indexFetches={index_fetches}): {explain:#}"
        );

        // Singleton lookup: exact composite match.
        let single = sink::stored_blocks_query(&scope, &[key_1.as_str()]);
        let single_rows = access.read(&single).await.unwrap();
        let single_arr = single_rows["data"]["view_0"].as_array().unwrap();
        assert_eq!(single_arr.len(), 1);
        assert_eq!(single_arr[0]["_docID"].as_str(), Some(doc_a1.as_str()));
        let single_explained = access
            .execute_with_variables(&explain_document(&single), &single.variables)
            .await
            .unwrap();
        let single_explain = &single_explained["data"]["explain"];
        let single_docs = sum_metric(single_explain, "docFetches");
        let single_idx = sum_metric(single_explain, "indexFetches");
        assert!(
            single_docs == 1 && single_idx == 1,
            "singleton lookup must fetch only 1 composite entry (docFetches={single_docs}, indexFetches={single_idx}): {single_explain:#}"
        );

        node.shutdown().await.expect("node shutdown");

        // Legacy migrated home with `(session_doc_id, content_key)` unique
        // index plus the reconciled ordinary `(content_key, session_doc_id)`
        // index: exact-match aliases must STILL use `ExactMatch` (1 fetch per
        // key), never a session-wide `PrefixScan`.
        let legacy = std::sync::Arc::new(
            gents_store::test_support::node_builder()
                .build()
                .await
                .unwrap(),
        );
        for policy in gents_protocol::schemas::BuiltInPolicy::ALL {
            legacy
                .add_dac_policy_with_counter(policy.definition(), 0)
                .await
                .unwrap();
        }
        let ids = gents_protocol::schemas::HomePolicyIds::node_store();
        legacy
            .add_collection(
                &ids.render(gents_store::test_support::LEGACY_RENDERED_REQUEST_BLOCK_SDL),
            )
            .await
            .unwrap();
        gents_store::schema::ensure_runtime_schemas(&legacy)
            .await
            .unwrap();
        for index in 0..48 {
            seed_block(
                &legacy,
                Some(session_a),
                &format!("legacy-unrelated-{index}"),
            )
            .await;
        }
        let (legacy_doc_1, legacy_key_1) =
            seed_block(&legacy, Some(session_a), "legacy-shared-1").await;
        let (legacy_doc_2, legacy_key_2) =
            seed_block(&legacy, Some(session_a), "legacy-shared-2").await;
        let legacy_access = ConfigAccess::local(legacy.clone());
        let legacy_query =
            sink::stored_blocks_query(&scope, &[legacy_key_1.as_str(), legacy_key_2.as_str()]);
        let legacy_rows = legacy_access.read(&legacy_query).await.unwrap();
        let legacy_data = legacy_rows["data"].as_object().unwrap();
        let legacy_found: std::collections::BTreeMap<String, String> = ["view_0", "view_1"]
            .into_iter()
            .flat_map(|alias| legacy_data[alias].as_array().unwrap().iter())
            .map(|row| {
                (
                    row["content_key"].as_str().unwrap().to_owned(),
                    row["_docID"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        assert_eq!(
            legacy_found,
            std::collections::BTreeMap::from([
                (legacy_key_1, legacy_doc_1),
                (legacy_key_2, legacy_doc_2),
            ])
        );
        let legacy_explained = legacy_access
            .execute_with_variables(&explain_document(&legacy_query), &legacy_query.variables)
            .await
            .unwrap();
        let legacy_explain = &legacy_explained["data"]["explain"];
        let legacy_docs = sum_metric(legacy_explain, "docFetches");
        let legacy_idx = sum_metric(legacy_explain, "indexFetches");
        assert!(
            legacy_docs == 2 && legacy_idx == 2,
            "legacy migrated home must fetch only 2 exact entries without scanning session blocks (docFetches={legacy_docs}, indexFetches={legacy_idx}): {legacy_explain:#}"
        );
        legacy.shutdown().await.expect("legacy node shutdown");
    }
}

use anyhow::{Context, Result};
pub use encoding::CapturePayloadKind;
use serde_json::Value;

#[derive(Debug, thiserror::Error)]
#[error("reading a rendered-request capture dependency from the store")]
pub struct CaptureStoreReadError(#[source] pub gents_protocol::error_chain::PassedThrough);

impl CaptureStoreReadError {
    pub fn new(error: anyhow::Error) -> Self {
        Self(gents_protocol::error_chain::PassedThrough::new(error))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CaptureReadError {
    #[error(transparent)]
    Store(#[from] CaptureStoreReadError),
    #[error(fmt = gents_protocol::error_chain::held)]
    Unverified(#[from] anyhow::Error),
}

impl CaptureReadError {
    /// `?` into `anyhow::Error` would keep this enum as the root, and its
    /// transparent variants hide the wrapped error from a downcast and from
    /// `source()`; this returns the wrapped error itself.
    pub fn into_anyhow(self) -> anyhow::Error {
        match self {
            Self::Store(error) => anyhow::Error::new(error),
            Self::Unverified(error) => error,
        }
    }
}

#[async_trait::async_trait]
pub trait CaptureBlockReader {
    async fn execute_capture_query(&self, query: &str) -> Result<Value>;
}

#[async_trait::async_trait]
impl CaptureBlockReader for gents_store::config_client::ConfigAccess {
    async fn execute_capture_query(&self, query: &str) -> Result<Value> {
        Ok(self.execute(query).await?)
    }
}

pub struct CachedCaptureBlock {
    pub content_key: String,
    pub bytes: Vec<u8>,
    field_commit_cid: String,
}

#[derive(Default)]
pub struct CaptureReadCache {
    blocks: std::collections::BTreeMap<String, CachedCaptureBlock>,
}

pub async fn load_shared_json(
    reader: &(dyn CaptureBlockReader + Sync),
    stored: &str,
    cache: &mut CaptureReadCache,
) -> Result<String> {
    if stored.trim_start().starts_with('[') {
        return Ok(stored.to_owned());
    }
    let tree = encoding::decode_tree_record(stored)?;
    let value = resolve_cached_tree(reader, tree, cache)
        .await
        .map_err(CaptureReadError::into_anyhow)?;
    Ok(canonical_json_string(&value)?)
}

pub async fn decode_capture_json_from_cached(
    reader: &(dyn CaptureBlockReader + Sync),
    capture_version: u32,
    stored: &str,
    kind: CapturePayloadKind,
    cache: &mut CaptureReadCache,
) -> std::result::Result<Value, CaptureReadError> {
    let tree = encoding::decode_capture_record(capture_version, stored, kind)?;
    resolve_cached_tree(reader, tree, cache).await
}

/// Reads every block of `tree` not yet in `cache`, then reassembles its JSON
/// from the cache: a cached block is still checked against the pin its
/// parent holds.
async fn resolve_cached_tree(
    reader: &(dyn CaptureBlockReader + Sync),
    tree: encoding::ManifestTree,
    cache: &mut CaptureReadCache,
) -> std::result::Result<Value, CaptureReadError> {
    read_manifest_tree(reader, &tree, &mut cache.blocks).await?;
    Ok(encoding::resolve_tree(tree, |entry| {
        let block = cache
            .blocks
            .get(&entry.doc_id)
            .context("capture manifest block was not read")?;
        anyhow::ensure!(
            block.content_key == entry.content_key,
            "capture manifest block {} was read under another content key",
            entry.doc_id
        );
        Ok((block.bytes.clone(), block.field_commit_cid.clone()))
    })?)
}

async fn read_manifest_tree(
    reader: &(dyn CaptureBlockReader + Sync),
    tree: &encoding::ManifestTree,
    cache: &mut std::collections::BTreeMap<String, CachedCaptureBlock>,
) -> std::result::Result<(), CaptureReadError> {
    let leaves = manifest_tree_leaves(reader, tree, cache).await?;
    read_manifest_blocks(reader, &leaves, cache).await
}

pub async fn manifest_tree_leaves(
    reader: &(dyn CaptureBlockReader + Sync),
    tree: &encoding::ManifestTree,
    cache: &mut std::collections::BTreeMap<String, CachedCaptureBlock>,
) -> std::result::Result<Vec<encoding::ManifestEntry>, CaptureReadError> {
    tree.validate()?;
    let mut entries = vec![tree.root.clone()];
    let mut remaining = encoding::TREE_RESOLUTION_FUEL;
    for _ in 0..tree.height {
        if entries.len() > remaining {
            return Err(anyhow::anyhow!("capture manifest exhausted resolution fuel").into());
        }
        remaining -= entries.len();
        read_manifest_blocks(reader, &entries, cache).await?;
        entries = manifest_children_cached(&entries, cache)?;
    }
    if entries.len() != tree.leaves || entries.len() > remaining {
        return Err(anyhow::anyhow!("capture manifest leaf count mismatch").into());
    }
    Ok(entries)
}

fn manifest_children_cached(
    entries: &[encoding::ManifestEntry],
    cache: &std::collections::BTreeMap<String, CachedCaptureBlock>,
) -> Result<Vec<encoding::ManifestEntry>> {
    let mut children = Vec::new();
    for entry in entries {
        let block = cache
            .get(&entry.doc_id)
            .context("capture manifest node is missing")?;
        encoding::verify_manifest_block(entry, &block.bytes, &block.field_commit_cid)?;
        children.extend(encoding::manifest_children(&block.bytes)?);
        anyhow::ensure!(
            children.len() <= encoding::MAX_MANIFEST_BLOCKS,
            "capture manifest exceeds leaf bound"
        );
    }
    Ok(children)
}

async fn read_manifest_blocks(
    reader: &(dyn CaptureBlockReader + Sync),
    entries: &[encoding::ManifestEntry],
    cache: &mut std::collections::BTreeMap<String, CachedCaptureBlock>,
) -> std::result::Result<(), CaptureReadError> {
    if entries.len() > encoding::MAX_MANIFEST_BLOCKS {
        return Err(anyhow::anyhow!(
            "capture manifest names {} blocks, above the {} the reader resolves",
            entries.len(),
            encoding::MAX_MANIFEST_BLOCKS
        )
        .into());
    }
    let mut unread = std::collections::BTreeMap::new();
    for entry in entries {
        if !cache.contains_key(&entry.doc_id) {
            unread.entry(entry.doc_id.as_str()).or_insert(entry);
        }
    }
    if unread.is_empty() {
        return Ok(());
    }
    let doc_ids = unread
        .keys()
        .map(|doc_id| {
            format!(
                "\"{}\"",
                gents_store::graphql::escape_graphql_string(doc_id)
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    let query = format!(
        r#"{{ RenderedRequestBlock(docIDs: [{doc_ids}]) {{
            _docID payload byte_len
        }} }}"#,
    );
    let response = reader
        .execute_capture_query(&query)
        .await
        .map_err(CaptureStoreReadError::new)?;
    let rows = response
        .get("data")
        .and_then(|data| data.get("RenderedRequestBlock"))
        .and_then(Value::as_array)
        .context("reading capture manifest blocks returned an unexpected shape")?;
    let mut found = Vec::new();
    for row in rows {
        let doc_id = row
            .get("_docID")
            .and_then(Value::as_str)
            .context("capture manifest block row lacks _docID")?;
        let Some(entry) = unread.remove(doc_id) else {
            continue;
        };
        let payload = row
            .get("payload")
            .and_then(Value::as_str)
            .context("capture manifest block row lacks payload")?;
        if let Some(byte_len) = row.get("byte_len").and_then(Value::as_u64) {
            if byte_len != entry.byte_len {
                return Err(anyhow::anyhow!(
                    "capture manifest block {} stores byte_len {byte_len}, manifest pins {}",
                    entry.doc_id,
                    entry.byte_len
                )
                .into());
            }
        }
        if encoding::block_content_key(payload.as_bytes()) != entry.content_key {
            return Err(anyhow::anyhow!(
                "capture manifest block {} stores a payload that does not hash to its content key",
                entry.doc_id
            )
            .into());
        }
        found.push((entry, payload.as_bytes().to_vec()));
    }
    let found_doc_ids = found
        .iter()
        .map(|(entry, _)| entry.doc_id.clone())
        .collect::<Vec<_>>();
    let witnesses = commits::field_commits(&found_doc_ids, "payload", |query| async move {
        reader.execute_capture_query(&query).await
    })
    .await
    .map_err(CaptureStoreReadError::new)?;
    for ((entry, bytes), commit) in found.into_iter().zip(witnesses) {
        let commit = commit.with_context(|| {
            format!(
                "capture manifest block {} lacks a payload field commit",
                entry.doc_id
            )
        })?;
        cache.insert(
            entry.doc_id.clone(),
            CachedCaptureBlock {
                content_key: entry.content_key.clone(),
                bytes,
                field_commit_cid: commit.cid,
            },
        );
    }
    Ok(())
}

async fn preload_manifest_blocks(
    reader: &(dyn CaptureBlockReader + Sync),
    manifests: &[Vec<encoding::ManifestEntry>],
    cache: &mut CaptureReadCache,
) -> Result<()> {
    let mut union = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for entries in manifests {
        if entries.len() > encoding::MAX_MANIFEST_BLOCKS {
            continue;
        }
        for entry in entries {
            if seen.insert(entry.doc_id.clone()) {
                union.push(entry.clone());
            }
        }
    }
    for chunk in union.chunks(encoding::MAX_MANIFEST_BLOCKS) {
        if let Err(error) = read_manifest_blocks(reader, chunk, &mut cache.blocks).await {
            return preload_isolate_verification_failures(reader, manifests, error, cache).await;
        }
    }
    Ok(())
}

pub async fn preload_manifest_trees(
    reader: &(dyn CaptureBlockReader + Sync),
    trees: &[encoding::ManifestTree],
    cache: &mut CaptureReadCache,
) -> Result<()> {
    let mut pending = trees
        .iter()
        .filter(|tree| tree.validate().is_ok())
        .map(|tree| {
            (
                vec![tree.root.clone()],
                tree.height,
                tree.leaves,
                encoding::TREE_RESOLUTION_FUEL,
            )
        })
        .collect::<Vec<_>>();
    while !pending.is_empty() {
        let manifests = pending
            .iter()
            .map(|(entries, _, _, _)| entries.clone())
            .collect::<Vec<_>>();
        preload_manifest_blocks(reader, &manifests, cache).await?;
        pending = pending
            .into_iter()
            .filter_map(|(entries, height, leaves, remaining)| {
                if height == 0 || entries.len() > remaining {
                    return None;
                }
                let remaining = remaining - entries.len();
                let children = manifest_children_cached(&entries, &cache.blocks).ok()?;
                if children.len() > remaining || (height == 1 && children.len() != leaves) {
                    return None;
                }
                Some((children, height - 1, leaves, remaining))
            })
            .collect();
    }
    Ok(())
}

async fn preload_isolate_verification_failures(
    reader: &(dyn CaptureBlockReader + Sync),
    manifests: &[Vec<encoding::ManifestEntry>],
    error: CaptureReadError,
    cache: &mut CaptureReadCache,
) -> Result<()> {
    if let CaptureReadError::Store(error) = error {
        return Err(error.into());
    }
    for entries in manifests {
        if entries.len() > encoding::MAX_MANIFEST_BLOCKS {
            continue;
        }
        if let Err(CaptureReadError::Store(error)) =
            read_manifest_blocks(reader, entries, &mut cache.blocks).await
        {
            return Err(error.into());
        }
    }
    Ok(())
}

async fn decode_capture_json_from(
    reader: &(dyn CaptureBlockReader + Sync),
    capture_version: u32,
    stored: &str,
    kind: CapturePayloadKind,
) -> std::result::Result<Value, CaptureReadError> {
    decode_capture_json_from_cached(
        reader,
        capture_version,
        stored,
        kind,
        &mut CaptureReadCache::default(),
    )
    .await
}

async fn decode_capture_pair_selected_from(
    reader: &(dyn CaptureBlockReader + Sync),
    capture_version: u32,
    stored: &str,
    want_request: bool,
    want_provenance: bool,
) -> Result<(Option<Value>, Option<Value>)> {
    let mut cache = CaptureReadCache::default();
    let request = if want_request {
        Some(
            decode_capture_json_from_cached(
                reader,
                capture_version,
                stored,
                CapturePayloadKind::RequestBody,
                &mut cache,
            )
            .await
            .map_err(CaptureReadError::into_anyhow)?,
        )
    } else {
        None
    };
    let provenance = if want_provenance {
        Some(
            decode_capture_json_from_cached(
                reader,
                capture_version,
                stored,
                CapturePayloadKind::ProvenancePayload,
                &mut cache,
            )
            .await
            .map_err(CaptureReadError::into_anyhow)?,
        )
    } else {
        None
    };
    Ok((request, provenance))
}

async fn decode_capture_pair_from(
    reader: &(dyn CaptureBlockReader + Sync),
    capture_version: u32,
    stored: &str,
) -> Result<(Value, Value)> {
    let (request, provenance) =
        decode_capture_pair_selected_from(reader, capture_version, stored, true, true).await?;
    Ok((
        request.context("capture pair omitted request body")?,
        provenance.context("capture pair omitted provenance payload")?,
    ))
}

pub async fn decode_capture_pair(
    access: &gents_store::config_client::ConfigAccess,
    capture_version: u32,
    stored: &str,
) -> Result<(Value, Value)> {
    decode_capture_pair_from(access, capture_version, stored).await
}

pub async fn decode_capture_json(
    access: &gents_store::config_client::ConfigAccess,
    capture_version: u32,
    stored: &str,
    kind: CapturePayloadKind,
) -> Result<Value> {
    decode_capture_json_from(access, capture_version, stored, kind)
        .await
        .map_err(CaptureReadError::into_anyhow)
}

#[cfg(test)]
mod pushdown_tests;

#[cfg(all(test, feature = "embedded-node", feature = "provider-clients"))]
mod sink_tests;
