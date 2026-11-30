use chrono::Utc;
use serde_json::{json, Value};

use super::experience::{
    merge_admitted, normalize, problem_key, score_admitted, MergeDecision, ScoreDecision,
};
use super::experience_rows::{alias_chain_in_txn, ATTEMPT_COLLECTION, OUTCOME_COLLECTION};
use super::experience_store::{caller_context_in_txn, ensure_problem_in_txn, NewProblem};
use super::{
    agent_doc_id_in_txn, digest_key, nullable_string, nullable_string_list, ExperienceArgs,
    ExperienceTarget, MemoryParams, MemoryStore, StagedAttempt,
};

/// The facts one attempt is staged with: the agent whose memory it joins, the
/// request its provenance reads, and what the committed write changed.
pub(crate) struct AttemptContext<'a> {
    pub node_did: &'a str,
    pub agent_did: &'a str,
    pub embedder: &'a gents_memory_embed::StaticEmbedder,
    pub request_id: Option<&'a str>,
    pub session_id: Option<&'a str>,
    pub correlation: Option<&'a str>,
    pub targets: &'a [ExperienceTarget],
    pub accepted: bool,
    pub summary: &'a str,
    pub item_index: usize,
}

/// The identity a retried write has to reproduce: the runtime's correlation
/// when it supplies a distinct one, otherwise the content the call records.
/// The content is always folded in, so two attempts in one request that share
/// a correlation cannot collide, while an identical retry keeps its key.
fn attempt_key(
    agent_did: &str,
    request_id: &str,
    correlation: Option<&str>,
    item_index: usize,
    content: &str,
) -> String {
    digest_key(&[
        agent_did,
        request_id,
        correlation.unwrap_or(""),
        &item_index.to_string(),
        content,
    ])
}

fn outcome_key(
    agent_did: &str,
    attempt_key: &str,
    request_id: Option<&str>,
    correlation: Option<&str>,
    item_index: usize,
    content: &str,
) -> String {
    digest_key(&[
        agent_did,
        attempt_key,
        request_id.unwrap_or(""),
        correlation.unwrap_or(""),
        &item_index.to_string(),
        content,
    ])
}

fn attempt_content(
    experience: &ExperienceArgs,
    accepted: bool,
    summary: &str,
    targets: &[ExperienceTarget],
) -> String {
    let predicted = experience.predicted.join("\n");
    let targets = serde_json::to_string(targets).unwrap_or_default();
    digest_key(&[
        experience.problem_key.as_deref().unwrap_or(""),
        experience.new_problem.as_deref().unwrap_or(""),
        experience.what.as_deref().unwrap_or(""),
        &experience.rationale,
        &predicted,
        &accepted.to_string(),
        summary,
        &targets,
    ])
}

/// Stages one attempt row inside `txn`, after the write it records has
/// succeeded in that transaction. The cited problem must exist, or a new one
/// is opened through the same path `memory problem` uses.
pub(crate) async fn stage_attempt_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    experience: &ExperienceArgs,
    context: &AttemptContext<'_>,
) -> anyhow::Result<StagedAttempt> {
    let AttemptContext {
        node_did,
        agent_did,
        embedder,
        request_id,
        session_id,
        correlation,
        targets,
        accepted,
        summary,
        item_index,
    } = *context;
    experience.validate()?;
    let request_id = request_id.ok_or_else(|| {
        anyhow::anyhow!(
            "experience needs a request; record it from a session request so provenance is stored"
        )
    })?;
    let (problem_key, new_name) = match (&experience.problem_key, &experience.new_problem) {
        (Some(key), None) => (key.clone(), None),
        (None, Some(name)) => {
            let normalized = normalize(name);
            if normalized.is_empty() {
                anyhow::bail!("experience.new_problem must contain non-whitespace text");
            }
            (
                problem_key(agent_did, name),
                Some((name.clone(), normalized)),
            )
        }
        (Some(_), Some(_)) => {
            anyhow::bail!(
                "experience takes problem_key or new_problem, not both; call memory problems for an index"
            )
        }
        (None, None) => {
            anyhow::bail!(
                "experience needs problem_key from memory problems, or new_problem when none explains the failure"
            )
        }
    };
    let what = match experience
        .what
        .as_deref()
        .map(str::trim)
        .filter(|what| !what.is_empty())
    {
        Some(what) => what.to_owned(),
        None => {
            anyhow::ensure!(
                !summary.trim().is_empty(),
                "attempt requires what: the committed change, in one line"
            );
            summary.to_owned()
        }
    };
    let rationale = experience.rationale.trim().to_owned();
    let context = caller_context_in_txn(txn, Some(request_id), session_id).await?;
    let session_id = context.session_id.clone();
    let agent_doc_id = agent_doc_id_in_txn(txn, node_did, agent_did).await?;
    if let Some((name, normalized)) = new_name {
        let vector = embedder
            .embed_one(name.clone())
            .await
            .map_err(|error| anyhow::anyhow!("embedding failed: {error}"))?;
        ensure_problem_in_txn(
            txn,
            &agent_doc_id,
            agent_did,
            &NewProblem {
                problem_key: &problem_key,
                name: &name,
                normalized: &normalized,
                vector: &vector,
                request_id: Some(request_id),
                session_id: session_id.as_deref(),
                provenance: &context.provenance,
                created_at: &Utc::now().to_rfc3339(),
            },
        )
        .await?;
    } else {
        let existing = txn
            .execute(&format!(
                "{{AgentMemoryProblem(filter: {{_and: [{{agent_did: {{_eq: \"{agent}\"}}}}, {{agent_doc_id: {{_eq: \"{doc}\"}}}}, {{problem_key: {{_eq: \"{key}\"}}}}]}}, limit: 1) {{ problem_key }}}}",
                agent = gents_store::graphql::escape_graphql_string(agent_did),
                doc = gents_store::graphql::escape_graphql_string(&agent_doc_id),
                key = gents_store::graphql::escape_graphql_string(&problem_key),
            ))
            .await?;
        if existing
            .pointer("/data/AgentMemoryProblem/0/problem_key")
            .is_none()
        {
            anyhow::bail!(
                "no problem {problem_key}; call memory problems to list the index or memory problem with name to open one"
            );
        }
    }
    let content = attempt_content(experience, accepted, summary, targets);
    let attempt_key = attempt_key(agent_did, request_id, correlation, item_index, &content);
    let existing = txn
        .execute(&format!(
            "{{AgentMemoryAttempt(filter: {{_and: [{{agent_did: {{_eq: \"{agent}\"}}}}, {{agent_doc_id: {{_eq: \"{doc}\"}}}}, {{attempt_key: {{_eq: \"{attempt}\"}}}}]}}, limit: 1) {{ attempt_key }}}}",
            agent = gents_store::graphql::escape_graphql_string(agent_did),
            doc = gents_store::graphql::escape_graphql_string(&agent_doc_id),
            attempt = gents_store::graphql::escape_graphql_string(&attempt_key),
        ))
        .await?;
    if existing
        .pointer("/data/AgentMemoryAttempt/0/attempt_key")
        .is_some()
    {
        return Ok(StagedAttempt {
            attempt_key,
            problem_key,
        });
    }
    let targets = gents_protocol::graphql::graphql_input_literal(
        &serde_json::to_value(targets).map_err(anyhow::Error::from)?,
    )?;
    let mutation = format!(
        "mutation {{ add_AgentMemoryAttempt(input: {{ attempt_key: \"{attempt_key}\", agent_did: \"{agent}\", agent_doc_id: \"{agent_doc_id}\", problem_key: \"{problem}\", what: \"{what}\", rationale: \"{rationale}\", targets: {targets}, predicted: {predicted}, accepted: {accepted}, provenance: {provenance}, request_id: \"{request}\", session_id: {session_id}, created_at: \"{created_at}\" }}) {{ _docID }} }}",
        attempt_key = gents_store::graphql::escape_graphql_string(&attempt_key),
        agent = gents_store::graphql::escape_graphql_string(agent_did),
        agent_doc_id = gents_store::graphql::escape_graphql_string(&agent_doc_id),
        problem = gents_store::graphql::escape_graphql_string(&problem_key),
        what = gents_store::graphql::escape_graphql_string(&what),
        rationale = gents_store::graphql::escape_graphql_string(&rationale),
        predicted = nullable_string_list(&experience.predicted),
        request = gents_store::graphql::escape_graphql_string(request_id),
        session_id = nullable_string(session_id.as_deref()),
        provenance = context.provenance,
        created_at = gents_store::graphql::escape_graphql_string(&Utc::now().to_rfc3339()),
    );
    let created = txn.execute(&mutation).await?;
    created
        .pointer(&format!("/data/add_{ATTEMPT_COLLECTION}/0/_docID"))
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("attempt write returned no document id"))?;
    Ok(StagedAttempt {
        attempt_key,
        problem_key,
    })
}

/// One merge's outcome: the Lean `mergeAdmitted` decision, and the guard's
/// merge count when the alias was admitted.
pub(super) struct AliasAdmission {
    pub decision: MergeDecision,
    pub merges: i64,
}

/// The one admission and write both `memory merge` and `memory carry` run:
/// read this agent's aliases reachable from the two keys and the two problem
/// rows inside `txn`, ask Lean `mergeAdmitted`, and on admission insert the
/// alias and write the agent's one guard document. A refusal writes nothing.
pub(super) async fn admit_alias_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    agent_did: &str,
    agent_doc_id: &str,
    from: &str,
    to: &str,
    request: Option<&str>,
    created_at: &str,
) -> anyhow::Result<AliasAdmission> {
    let problems_value = txn
        .execute(&format!(
            "{{AgentMemoryProblem(filter: {{_and: [{{agent_did: {{_eq: \"{agent}\"}}}}, {{agent_doc_id: {{_eq: \"{doc}\"}}}}, {{problem_key: {{_in: [\"{from}\", \"{to}\"]}}}}]}}) {{ problem_key }}}}",
            agent = gents_store::graphql::escape_graphql_string(agent_did),
            doc = gents_store::graphql::escape_graphql_string(agent_doc_id),
            from = gents_store::graphql::escape_graphql_string(from),
            to = gents_store::graphql::escape_graphql_string(to),
        ))
        .await?;
    let problems: Vec<String> = problems_value
        .pointer("/data/AgentMemoryProblem")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|row| {
                    row.get("problem_key")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .collect()
        })
        .unwrap_or_default();
    let keys = [from.to_owned(), to.to_owned()];
    let aliases = alias_chain_in_txn(txn, agent_did, agent_doc_id, &keys).await?;
    let decision = merge_admitted(&problems, &aliases, from, to);
    if decision != MergeDecision::Admitted {
        return Ok(AliasAdmission {
            decision,
            merges: 0,
        });
    }
    let guard_value = txn
        .execute(&format!(
            "{{AgentMemoryAliasGuard(filter: {{_and: [{{agent_did: {{_eq: \"{agent}\"}}}}, {{agent_doc_id: {{_eq: \"{doc}\"}}}}]}}, limit: 1) {{ _docID merges }}}}",
            agent = gents_store::graphql::escape_graphql_string(agent_did),
            doc = gents_store::graphql::escape_graphql_string(agent_doc_id),
        ))
        .await?;
    let guard = guard_value.pointer("/data/AgentMemoryAliasGuard/0");
    let guard_doc_id = guard
        .and_then(|row| row.get("_docID"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let merges = guard
        .and_then(|row| row.get("merges"))
        .and_then(Value::as_i64)
        .unwrap_or(0)
        + 1;
    let alias_mutation = format!(
        "mutation {{ add_AgentMemoryAlias(input: {{ from_problem_key: \"{from}\", agent_did: \"{agent}\", agent_doc_id: \"{agent_doc_id}\", to_problem_key: \"{to}\", request_id: {request}, created_at: \"{created_at}\" }}) {{ _docID }} }}",
        from = gents_store::graphql::escape_graphql_string(from),
        agent = gents_store::graphql::escape_graphql_string(agent_did),
        agent_doc_id = gents_store::graphql::escape_graphql_string(agent_doc_id),
        to = gents_store::graphql::escape_graphql_string(to),
        request = nullable_string(request),
        created_at = gents_store::graphql::escape_graphql_string(created_at),
    );
    txn.execute(&alias_mutation).await?;
    match guard_doc_id {
        Some(doc_id) => {
            txn.execute(&format!(
                "mutation {{ update_AgentMemoryAliasGuard(filter: {{ _docID: {{ _eq: \"{}\" }} }}, input: {{ merges: {merges}, updated_at: \"{updated_at}\" }}) {{ _docID }} }}",
                gents_store::graphql::escape_graphql_string(&doc_id),
                updated_at = gents_store::graphql::escape_graphql_string(created_at),
            ))
            .await?;
        }
        None => {
            let guard_mutation = format!(
                "mutation {{ add_AgentMemoryAliasGuard(input: {{ agent_did: \"{agent}\", agent_doc_id: \"{agent_doc_id}\", merges: 1, updated_at: \"{updated_at}\" }}) {{ _docID }} }}",
                agent = gents_store::graphql::escape_graphql_string(agent_did),
                agent_doc_id = gents_store::graphql::escape_graphql_string(agent_doc_id),
                updated_at = gents_store::graphql::escape_graphql_string(created_at),
            );
            txn.execute(&guard_mutation).await?;
        }
    }
    Ok(AliasAdmission { decision, merges })
}

impl MemoryStore<'_> {
    pub(super) async fn attempt(
        &self,
        args: MemoryParams,
        runtime: Option<&gents_loop::tool_call_lifecycle::runtime::CurrentToolRuntimeContext>,
    ) -> anyhow::Result<Value> {
        let experience = ExperienceArgs {
            problem_key: args.problem_key,
            new_problem: args.new_problem,
            what: args.what,
            rationale: args.rationale.unwrap_or_default(),
            predicted: args.predicted.unwrap_or_default(),
        };
        experience.validate()?;
        let request_id = runtime
            .and_then(|runtime| runtime.request_id.as_deref())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "attempt needs a request; call it from a session request so provenance is recorded"
                )
            })?
            .to_owned();
        let correlation = runtime
            .and_then(|runtime| runtime.correlation.as_deref())
            .unwrap_or("");
        let accepted = args.accepted.unwrap_or(true);
        let agent_did = self.agent_did.to_owned();
        let node_did = self.node_did.to_owned();
        let session_id = runtime.and_then(|runtime| runtime.session_id.clone());
        let embedder = &self.embedder;
        let staged = self
            .access
            .transact_write("tool.memory.attempt", move |txn| {
                let experience = experience.clone();
                let agent_did = agent_did.clone();
                let node_did = node_did.clone();
                let request_id = request_id.clone();
                let session_id = session_id.clone();
                let correlation = correlation.to_owned();
                Box::pin(async move {
                    stage_attempt_in_txn(
                        txn,
                        &experience,
                        &AttemptContext {
                            node_did: &node_did,
                            agent_did: &agent_did,
                            embedder,
                            request_id: Some(&request_id),
                            session_id: session_id.as_deref(),
                            correlation: Some(&correlation),
                            targets: &[],
                            accepted,
                            summary: "",
                            item_index: 0,
                        },
                    )
                    .await
                })
            })
            .await?;
        Ok(json!({"attempt_key": staged.attempt_key, "problem_key": staged.problem_key}))
    }

    pub(super) async fn outcome(
        &self,
        args: MemoryParams,
        runtime: Option<&gents_loop::tool_call_lifecycle::runtime::CurrentToolRuntimeContext>,
    ) -> anyhow::Result<Value> {
        let attempt_key = args
            .attempt_key
            .as_deref()
            .filter(|key| !key.trim().is_empty())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "outcome requires attempt_key from memory attempt; call memory problems to find the problem"
                )
            })?
            .to_owned();
        let fixed = args.fixed.clone().unwrap_or_default();
        let missed = args.missed.clone().unwrap_or_default();
        let admission = score_admitted(args.passed, args.total);
        match admission.decision {
            ScoreDecision::Scored | ScoreDecision::Unscored => {}
            ScoreDecision::Unpaired => anyhow::bail!(
                "outcome needs both passed and total, or neither for an unscored outcome; pass both counts from the same run"
            ),
            ScoreDecision::Negative => anyhow::bail!(
                "outcome counts cannot be negative; pass passed and total from the same run"
            ),
            ScoreDecision::ExceedsTotal => anyhow::bail!(
                "outcome passed cannot exceed total; pass the counts from the same run"
            ),
        }
        let (passed, total) = match admission.score {
            Some(score) => (score.passed.to_string(), score.total.to_string()),
            None => ("null".to_owned(), "null".to_owned()),
        };
        let note = args.note.clone().unwrap_or_default();
        let request_id = runtime.and_then(|runtime| runtime.request_id.as_deref());
        let session_id = runtime.and_then(|runtime| runtime.session_id.as_deref());
        let correlation = runtime
            .and_then(|runtime| runtime.correlation.as_deref())
            .map(str::to_owned);
        let context = self.caller_context(request_id, session_id).await?;
        let agent_did = self.agent_did.to_owned();
        let node_did = self.node_did.to_owned();
        let provenance = context.provenance.clone();
        let request_id_owned = context.request_id.clone();
        let fixed_literal = nullable_string_list(&fixed);
        let missed_literal = nullable_string_list(&missed);
        let passed_literal = passed.clone();
        let total_literal = total.clone();
        let created_at = Utc::now().to_rfc3339();
        let content = digest_key(&[
            &fixed.join("\n"),
            &missed.join("\n"),
            &passed,
            &total,
            &note,
        ]);
        let outcome_key = self
            .access
            .transact_write("tool.memory.outcome", move |txn| {
                let agent_did = agent_did.clone();
                let node_did = node_did.clone();
                let attempt_key = attempt_key.clone();
                let provenance = provenance.clone();
                let fixed = fixed_literal.clone();
                let missed = missed_literal.clone();
                let passed = passed_literal.clone();
                let total = total_literal.clone();
                let note = note.clone();
                let created_at = created_at.clone();
                let request_id = request_id_owned.clone();
                let correlation = correlation.clone();
                let content = content.clone();
                Box::pin(async move {
                    let agent_doc_id = agent_doc_id_in_txn(txn, &node_did, &agent_did).await?;
                    let attempt = txn
                        .execute(&format!(
                            "{{AgentMemoryAttempt(filter: {{_and: [{{agent_did: {{_eq: \"{agent}\"}}}}, {{agent_doc_id: {{_eq: \"{doc}\"}}}}, {{attempt_key: {{_eq: \"{attempt}\"}}}}]}}, limit: 1) {{ attempt_key }}}}",
                            agent = gents_store::graphql::escape_graphql_string(&agent_did),
                            doc = gents_store::graphql::escape_graphql_string(&agent_doc_id),
                            attempt = gents_store::graphql::escape_graphql_string(&attempt_key),
                        ))
                        .await?;
                    if attempt
                        .pointer("/data/AgentMemoryAttempt/0/attempt_key")
                        .is_none()
                    {
                        anyhow::bail!(
                            "no attempt {attempt_key} under this agent; call memory problem with problem_key to show its attempts, or memory attempt to record one"
                        );
                    }
                    let outcome_key = outcome_key(
                        &agent_did,
                        &attempt_key,
                        request_id.as_deref(),
                        correlation.as_deref(),
                        0,
                        &content,
                    );
                    let existing = txn
                        .execute(&format!(
                            "{{AgentMemoryOutcome(filter: {{_and: [{{agent_did: {{_eq: \"{agent}\"}}}}, {{agent_doc_id: {{_eq: \"{doc}\"}}}}, {{outcome_key: {{_eq: \"{outcome}\"}}}}]}}, limit: 1) {{ outcome_key }}}}",
                            agent = gents_store::graphql::escape_graphql_string(&agent_did),
                            doc = gents_store::graphql::escape_graphql_string(&agent_doc_id),
                            outcome = gents_store::graphql::escape_graphql_string(&outcome_key),
                        ))
                        .await?;
                    if existing
                        .pointer("/data/AgentMemoryOutcome/0/outcome_key")
                        .is_some()
                    {
                        return Ok::<String, anyhow::Error>(outcome_key);
                    }
                    let mutation = format!(
                        "mutation {{ add_AgentMemoryOutcome(input: {{ outcome_key: \"{outcome_key}\", agent_did: \"{agent}\", agent_doc_id: \"{agent_doc_id}\", attempt_key: \"{attempt}\", fixed: {fixed}, missed: {missed}, passed: {passed}, total: {total}, note: \"{note}\", provenance: {provenance}, request_id: {request}, created_at: \"{created_at}\" }}) {{ _docID }} }}",
                        outcome_key = gents_store::graphql::escape_graphql_string(&outcome_key),
                        agent = gents_store::graphql::escape_graphql_string(&agent_did),
                        agent_doc_id = gents_store::graphql::escape_graphql_string(&agent_doc_id),
                        attempt = gents_store::graphql::escape_graphql_string(&attempt_key),
                        note = gents_store::graphql::escape_graphql_string(&note),
                        request = nullable_string(request_id.as_deref()),
                        created_at = gents_store::graphql::escape_graphql_string(&created_at),
                    );
                    let created = txn.execute(&mutation).await?;
                    created
                        .pointer(&format!("/data/add_{OUTCOME_COLLECTION}/0/_docID"))
                        .and_then(Value::as_str)
                        .ok_or_else(|| anyhow::anyhow!("outcome write returned no document id"))?;
                    Ok::<String, anyhow::Error>(outcome_key)
                })
            })
            .await?;
        Ok(json!({"outcome_key": outcome_key, "attempt_key": args.attempt_key}))
    }

    pub(super) async fn merge(
        &self,
        args: MemoryParams,
        runtime: Option<&gents_loop::tool_call_lifecycle::runtime::CurrentToolRuntimeContext>,
    ) -> anyhow::Result<Value> {
        let from = args
            .from
            .as_deref()
            .filter(|key| !key.trim().is_empty())
            .ok_or_else(|| anyhow::anyhow!("merge requires from: the problem to merge away"))?
            .to_owned();
        let to = args
            .to
            .as_deref()
            .filter(|key| !key.trim().is_empty())
            .ok_or_else(|| anyhow::anyhow!("merge requires to: the problem that remains"))?
            .to_owned();
        let request_id = runtime.and_then(|runtime| runtime.request_id.as_deref());
        let session_id = runtime.and_then(|runtime| runtime.session_id.as_deref());
        let context = self.caller_context(request_id, session_id).await?;
        let agent_did = self.agent_did.to_owned();
        let node_did = self.node_did.to_owned();
        let created_at = Utc::now().to_rfc3339();
        let request = context.request_id.clone();
        let operation = self
            .access
            .transact_write("tool.memory.merge", move |txn| {
                let agent_did = agent_did.clone();
                let node_did = node_did.clone();
                let from = from.clone();
                let to = to.clone();
                let created_at = created_at.clone();
                let request = request.clone();
                Box::pin(async move {
                    let agent_doc_id = agent_doc_id_in_txn(txn, &node_did, &agent_did).await?;
                    admit_alias_in_txn(
                        txn,
                        &agent_did,
                        &agent_doc_id,
                        &from,
                        &to,
                        request.as_deref(),
                        &created_at,
                    )
                    .await
                })
            })
            .await?;
        match (operation.decision, operation.merges) {
            (MergeDecision::Admitted, merges) => Ok(json!({
                "decision": "admitted",
                "from": args.from,
                "to": args.to,
                "merges": merges,
            })),
            (decision, _) => Ok(json!({
                "decision": decision.as_str(),
                "message": merge_message(decision, &args),
                "from": args.from,
                "to": args.to,
            })),
        }
    }
}

fn merge_message(decision: MergeDecision, args: &MemoryParams) -> String {
    let from = args.from.as_deref().unwrap_or("");
    let to = args.to.as_deref().unwrap_or("");
    match decision {
        MergeDecision::Admitted => "merge admitted".to_owned(),
        MergeDecision::UnknownKey => format!(
            "merge refused (unknown_key): {from} or {to} names no problem of this agent; call memory problems to list the index or memory problem with name to open one"
        ),
        MergeDecision::SameKey => format!(
            "merge refused (same_key): {from} and {to} are one problem; cite two different problem keys from memory problems"
        ),
        MergeDecision::AlreadyMerged => format!(
            "merge refused (already_merged): {from} is already merged into another problem; call memory problems to read the index, and merge that target instead"
        ),
        MergeDecision::ClosesCycle => format!(
            "merge refused (closes_cycle): merging {from} into {to} would close an alias cycle; choose the problem that should remain and merge the other into it"
        ),
    }
}
