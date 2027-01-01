use super::*;

impl ClientStore {
    pub fn merge_snapshot(&self, snapshot: ClientStore) -> Self {
        Self::merge_snapshot_rows(self.to_rows(), snapshot.to_rows())
    }

    fn merge_snapshot_rows(mut rows: ClientStoreRows, incoming: ClientStoreRows) -> Self {
        upsert_rows_by_key(&mut rows.nodes, incoming.nodes, |row| row.node_did.clone());
        upsert_rows_by_key(
            &mut rows.default_agent_selections,
            incoming.default_agent_selections,
            |row| row.node_did.clone(),
        );
        upsert_rows_by_key(&mut rows.agents, incoming.agents, agent_merge_key);
        upsert_rows_by_key(&mut rows.runtimes, incoming.runtimes, |row| {
            row.node_did.clone()
        });
        upsert_rows_by_key(&mut rows.node_readiness, incoming.node_readiness, |row| {
            row.node_did.clone()
        });
        retire_request_placeholders(&mut rows.requests, &incoming.requests);
        upsert_rows_by_key(&mut rows.requests, incoming.requests, request_merge_key);
        upsert_rows_by_key(&mut rows.questions, incoming.questions, |row| {
            row.doc_id.clone()
        });
        upsert_rows_by_key(
            &mut rows.question_answers,
            incoming.question_answers,
            |row| row.doc_id.clone(),
        );
        union_immutable_rows(
            &mut rows.transcript_messages,
            incoming.transcript_messages,
            |row| row.doc_id.as_str(),
        );
        union_immutable_rows(&mut rows.output_segments, incoming.output_segments, |row| {
            row.doc_id.as_str()
        });
        upsert_rows_by_key(&mut rows.sessions, incoming.sessions, session_merge_key);
        upsert_goal_rows(&mut rows.goals, incoming.goals);
        upsert_rows_by_key(
            &mut rows.tool_calls,
            incoming.tool_calls,
            tool_call_merge_key,
        );
        upsert_rows_by_key(
            &mut rows.compaction_entries,
            incoming.compaction_entries,
            compaction_entry_merge_key,
        );
        upsert_rows_by_key(&mut rows.tasks, incoming.tasks, task_merge_key);
        upsert_rows_by_key(&mut rows.schedules, incoming.schedules, schedule_merge_key);
        upsert_rows_by_key(
            &mut rows.schedule_observations,
            incoming.schedule_observations,
            schedule_observation_merge_key,
        );
        upsert_rows_by_key(&mut rows.triggers, incoming.triggers, trigger_merge_key);
        upsert_rows_by_key(
            &mut rows.trigger_observations,
            incoming.trigger_observations,
            trigger_observation_merge_key,
        );
        upsert_rows_by_key(&mut rows.skills, incoming.skills, skill_merge_key);
        upsert_rows_by_key(&mut rows.tools, incoming.tools, tools_merge_key);
        upsert_rows_by_key(&mut rows.contexts, incoming.contexts, context_merge_key);
        upsert_rows_by_key(
            &mut rows.compactions,
            incoming.compactions,
            compaction_merge_key,
        );
        upsert_rows_by_key(
            &mut rows.inference_backends,
            incoming.inference_backends,
            inference_backend_merge_key,
        );
        upsert_rows_by_key(
            &mut rows.backend_observations,
            incoming.backend_observations,
            backend_observation_merge_key,
        );
        upsert_rows_by_key(
            &mut rows.inference_profiles,
            incoming.inference_profiles,
            inference_profile_merge_key,
        );
        upsert_rows_by_key(
            &mut rows.inference_sampling,
            incoming.inference_sampling,
            inference_sampling_merge_key,
        );
        upsert_rows_by_key(
            &mut rows.inference_execution,
            incoming.inference_execution,
            inference_execution_merge_key,
        );
        upsert_rows_by_key(
            &mut rows.tool_service_registries,
            incoming.tool_service_registries,
            tool_service_registry_merge_key,
        );
        upsert_rows_by_key(
            &mut rows.event_sources,
            incoming.event_sources,
            event_source_merge_key,
        );
        upsert_rows_by_key(
            &mut rows.agent_targets,
            incoming.agent_targets,
            agent_target_merge_key,
        );
        upsert_rows_by_key(
            &mut rows.datastore_tool_surfaces,
            incoming.datastore_tool_surfaces,
            datastore_tool_surface_merge_key,
        );

        ClientStore::from_rows(rows)
    }

    pub fn merge_chat_patch(&self, patch: ClientStore) -> Self {
        let mut rows = self.to_rows();
        let patch_rows = patch.to_rows();

        retire_request_placeholders(&mut rows.requests, &patch_rows.requests);
        upsert_rows_by_key(&mut rows.requests, patch_rows.requests, request_merge_key);
        union_immutable_rows(
            &mut rows.transcript_messages,
            patch_rows.transcript_messages,
            |row| row.doc_id.as_str(),
        );
        union_immutable_rows(
            &mut rows.output_segments,
            patch_rows.output_segments,
            |row| row.doc_id.as_str(),
        );
        upsert_rows_by_key(&mut rows.sessions, patch_rows.sessions, session_merge_key);
        upsert_goal_rows(&mut rows.goals, patch_rows.goals);
        upsert_rows_by_key(
            &mut rows.tool_calls,
            patch_rows.tool_calls,
            tool_call_merge_key,
        );
        upsert_rows_by_key(
            &mut rows.compaction_entries,
            patch_rows.compaction_entries,
            compaction_entry_merge_key,
        );

        ClientStore::from_rows(rows)
    }

    /// The store with the session rows and requests of `scopes` replaced by
    /// `sessions` and `incoming`, as a full reload replaces them: a scope's
    /// rows the read lacks are gone, and an unpersisted placeholder an
    /// incoming request answers is retired.
    pub fn replace_session_scopes(
        &self,
        scopes: &std::collections::BTreeSet<gents_protocol::session::SessionScope>,
        sessions: Vec<AgentSession>,
        incoming: Vec<AgentRequestRow>,
    ) -> Self {
        let mut rows = self.to_rows();
        rows.sessions.retain(|row| !session_in_scopes(row, scopes));
        rows.sessions.extend(sessions);
        rows.requests
            .retain(|row| !scopes.iter().any(|scope| request_in_scope(row, scope)));
        retire_request_placeholders(&mut rows.requests, &incoming);
        rows.requests.extend(incoming);
        ClientStore::from_rows(rows)
    }

    /// The store with `goal_sessions` cleared and `incoming_goals` upserted,
    /// keeping every other session's goals intact.
    pub fn patch_goals(
        &self,
        goal_sessions: &std::collections::BTreeSet<String>,
        incoming_goals: Vec<GoalRow>,
    ) -> Self {
        let mut rows = self.to_rows();
        if !goal_sessions.is_empty() {
            rows.goals
                .retain(|row| !goal_sessions.contains(&row.session_id));
        }
        if !incoming_goals.is_empty() {
            upsert_goal_rows(&mut rows.goals, incoming_goals);
        }
        ClientStore::from_rows(rows)
    }

    /// The store with `incoming` requests upserted by physical identity (or
    /// optimistic key), retiring matching optimistic placeholders without
    /// wiping unrelated requests in the store.
    pub fn patch_requests(&self, incoming: Vec<AgentRequestRow>) -> Self {
        if incoming.is_empty() {
            return self.clone();
        }
        let mut rows = self.to_rows();
        retire_request_placeholders(&mut rows.requests, &incoming);
        upsert_rows_by_key(&mut rows.requests, incoming, request_merge_key);
        ClientStore::from_rows(rows)
    }

    /// Whether the store holds a request of `scopes` that a trigger caused
    /// (`SessionRequestReload.derivesAlone`, `heldTriggered`).
    pub fn holds_triggered_request(
        &self,
        scopes: &std::collections::BTreeSet<gents_protocol::session::SessionScope>,
    ) -> bool {
        self.requests.iter().any(|row| {
            row.caused_by_trigger_id.is_some()
                && scopes.iter().any(|scope| request_in_scope(row, scope))
        })
    }

    pub fn to_rows(&self) -> ClientStoreRows {
        ClientStoreRows {
            nodes: self.nodes.clone(),
            default_agent_selections: self.default_agent_selections.clone(),
            agents: self.agents.clone(),
            runtimes: self.runtimes.clone(),
            node_readiness: self.node_readiness.clone(),
            requests: self.requests.clone(),
            questions: self.questions.clone(),
            question_answers: self.question_answers.clone(),
            transcript_messages: self.transcript_messages.clone(),
            output_segments: self.output_segments.clone(),
            sessions: self.sessions.clone(),
            goals: self.goals.clone(),
            tool_calls: self.tool_calls.clone(),
            compaction_entries: self.compaction_entries.clone(),
            tasks: self.tasks.clone(),
            schedules: self.schedules.clone(),
            schedule_observations: self.schedule_observations.clone(),
            triggers: self.triggers.clone(),
            trigger_observations: self.trigger_observations.clone(),
            skills: self.skills.clone(),
            tools: self.tools.clone(),
            contexts: self.contexts.clone(),
            compactions: self.compactions.clone(),
            inference_backends: self.inference_backends.clone(),
            backend_observations: self.backend_observations.clone(),
            inference_profiles: self.inference_profiles.clone(),
            inference_sampling: self.inference_sampling.clone(),
            inference_execution: self.inference_execution.clone(),
            tool_service_registries: self.tool_service_registries.clone(),
            event_sources: self.event_sources.clone(),
            agent_targets: self.agent_targets.clone(),
            datastore_tool_surfaces: self.datastore_tool_surfaces.clone(),
            operator_config_authoritative_node_dids: self
                .operator_config_authoritative_node_dids
                .clone(),
        }
    }
}

/// Whether `session` is the session row of one of `scopes`.
pub(crate) fn session_in_scopes(
    session: &AgentSession,
    scopes: &std::collections::BTreeSet<gents_protocol::session::SessionScope>,
) -> bool {
    scopes.iter().any(|scope| {
        session.node_did == scope.node_did
            && session.session_id == scope.session_id
            && session.requester_did == scope.requester_did
    })
}

pub(crate) fn request_in_scope(
    row: &AgentRequestRow,
    scope: &gents_protocol::session::SessionScope,
) -> bool {
    row.node_did.as_deref() == Some(scope.node_did.as_str())
        && row.session_id.as_deref() == Some(scope.session_id.as_str())
        && row.requester_did == scope.requester_did
}

#[cfg(test)]
mod overlay_tests {
    use super::*;
    use gents_protocol::request_lifecycle::RequestLifecycleState;

    struct IdentityRowInput<'a> {
        doc: Option<u64>,
        request: u64,
        folded_into: Option<u64>,
        state: &'a str,
        node: Option<u64>,
        requester: Option<u64>,
        retry_parent: Option<u64>,
    }

    fn identity_request_row(
        input: IdentityRowInput<'_>,
        all_input_rows: &[(Option<u64>, u64)],
    ) -> AgentRequestRow {
        let IdentityRowInput {
            doc,
            request,
            folded_into,
            state,
            node,
            requester,
            retry_parent,
        } = input;
        let folded_request = folded_into.and_then(|owner_doc| {
            all_input_rows
                .iter()
                .find(|(candidate_doc, _)| *candidate_doc == Some(owner_doc))
                .map(|(_, request)| *request)
        });
        let lifecycle_state = match state {
            "unclaimed" => "pending",
            "active" => "processing",
            "terminal" if folded_into.is_some() => "superseded",
            "terminal" => "completed",
            other => panic!("unexpected modeled request state {other}"),
        };
        serde_json::from_value::<AgentRequestRow>(serde_json::json!({
            "_docID": doc.map(|id| format!("doc-{id}")),
            "request_id": format!("request-{request}"),
            "purpose": "normal",
            "node_did": node.map(|id| format!("did:model:{id}")),
            "requester_did": requester.map(|id| format!("did:model:{id}")),
            "session_id": "session-model",
            "lifecycle_state": lifecycle_state,
            "superseded_by_request": folded_request.map(|id| format!("request-{id}")),
            "superseded_by_request_doc_id": folded_into.map(|id| format!("doc-{id}")),
            "failure_reason": folded_into.map(|_| "folded into claimed request"),
            "retry_parent_request": retry_parent.map(|id| format!("request-{id}")),
        }))
        .expect("modeled request maps to desktop row")
    }

    #[test]
    fn generated_request_identity_cases_preserve_physical_twins_and_fold_owners() {
        gents_lean_vocab::families::client_request_cache_identity_merge::replay::<String>(|case| {
            let all_input_rows = case
                .current
                .iter()
                .chain(case.incoming.iter())
                .map(|row| (row.doc, row.request))
                .collect::<Vec<_>>();
            let rows = |rows: &[gents_lean_vocab::families::client_request_cache_identity_merge::Row<String>]| {
                rows.iter()
                    .map(|row| {
                        identity_request_row(
                            IdentityRowInput {
                                doc: row.doc,
                                request: row.request,
                                folded_into: row.folded_into,
                                state: &row.state,
                                node: row.node,
                                requester: row.requester,
                                retry_parent: row.retry_parent,
                            },
                            &all_input_rows,
                        )
                    })
                    .collect::<Vec<_>>()
            };
            let base = ClientStore::from_rows(ClientStoreRows {
                requests: rows(&case.current),
                ..Default::default()
            });
            let incoming = ClientStore::from_rows(ClientStoreRows {
                requests: rows(&case.incoming),
                ..Default::default()
            });
            let stores = [
                base.clone().merge_snapshot(incoming.clone()),
                base.merge_chat_patch(incoming),
            ];
            let observed = stores
                .iter()
                .map(|store| {
                    gents_lean_vocab::families::client_request_cache_identity_merge::MergeOutput {
                        rows: observed_rows(store),
                        turn_doc: case.selected_doc.map(|selected_doc| {
                            let selected_doc = format!("doc-{selected_doc}");
                            let selected = store
                                .requests
                                .iter()
                                .find(|row| row.doc_id.as_deref() == Some(selected_doc.as_str()))
                                .expect("selected physical request row");
                            let scoped = store
                                .requests
                                .iter()
                                .filter(|row| {
                                    row.node_did == selected.node_did
                                        && row.session_id == selected.session_id
                                })
                                .collect::<Vec<_>>();
                            let tip = super::super::turns::session_turn_request(&scoped, selected);
                            parse_num(tip.doc_id.as_deref(), "doc-").expect("turn document")
                        }),
                    }
                })
                .collect::<Vec<_>>();
            assert_eq!(
                format!("{:?}", observed[0]),
                format!("{:?}", observed[1]),
                "{case:?}"
            );
            observed.into_iter().next().unwrap()
        });
    }

    fn parse_num(value: Option<&str>, prefix: &str) -> Option<u64> {
        value
            .and_then(|value| value.strip_prefix(prefix))
            .and_then(|value| value.parse::<u64>().ok())
    }

    fn observed_rows(
        store: &ClientStore,
    ) -> Vec<gents_lean_vocab::families::client_request_cache_identity_merge::Row<String>> {
        let mut rows = store
            .requests
            .iter()
            .map(|row| {
                let state = if row.lifecycle_state == Some(RequestLifecycleState::Pending) {
                    "unclaimed"
                } else if row.lifecycle_state == Some(RequestLifecycleState::Superseded)
                    || row.lifecycle_state.is_some_and(|state| state.is_terminal())
                {
                    "terminal"
                } else {
                    "active"
                };
                let model_did = |did: Option<&str>| {
                    did.and_then(|did| did.strip_prefix("did:model:"))
                        .and_then(|id| id.parse::<u64>().ok())
                };
                gents_lean_vocab::families::client_request_cache_identity_merge::Row {
                    doc: parse_num(row.doc_id.as_deref(), "doc-"),
                    node: model_did(row.node_did.as_deref()),
                    requester: model_did(row.requester_did.as_deref()),
                    request: parse_num(Some(&row.request_id), "request-").expect("request id"),
                    state: state.to_owned(),
                    folded_into: parse_num(row.superseded_by_request_doc_id.as_deref(), "doc-"),
                    queued_after: None,
                    retry_parent: parse_num(row.retry_parent_request.as_deref(), "request-"),
                }
            })
            .collect::<Vec<_>>();
        rows.sort_by_key(|row| row.doc);
        rows
    }

    #[test]
    fn scoped_chat_patch_replaces_unscoped_optimistic_rows() {
        let local = ClientStore::from_rows(ClientStoreRows {
            requests: vec![request(None, "processing")],
            ..ClientStoreRows::default()
        });
        let remote = ClientStore::from_rows(ClientStoreRows {
            requests: vec![request(Some("did:test:agent"), "completed")],
            ..ClientStoreRows::default()
        });

        let merged = local.merge_chat_patch(remote);

        assert_eq!(merged.requests.len(), 1);
        assert_eq!(
            merged.requests[0].node_did.as_deref(),
            Some("did:test:agent")
        );
        assert!(merged.requests[0].is_terminal());
    }

    fn request(node_did: Option<&str>, lifecycle_state: &str) -> AgentRequestRow {
        serde_json::from_value(serde_json::json!({
            "request_id": "request",
            "purpose": "normal",
            "node_did": node_did,
            "session_id": "session",
            "content": "hello",
            "lifecycle_state": lifecycle_state,
            "created_at": "2026-09-12T00:00:00Z",
        }))
        .expect("request")
    }
}
