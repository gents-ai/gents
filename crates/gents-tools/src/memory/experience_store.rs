use chrono::Utc;
use gents_protocol::document_query::{
    fields::{agent_memory_alias, agent_memory_problem, agent_request},
    Create, Filter, Input, Query, Rendered, Selection,
};
use serde_json::{json, Map, Value};

use super::experience::{
    flags, fold, lands_on, normalize, problem_key, resolve, unresolved_count, AttemptRow, Current,
    Experience, FoldedProblem, Observation, OutcomeRow, Rows, Score,
};
use super::experience_rows::{
    parse_aliases, parse_attempts, parse_outcomes, parse_problems, string_list, CallerContext,
    ProblemRecord, PROBLEM_COLLECTION,
};
use super::query::{keyed, scoped, PROBLEM_FIELDS};
use super::{
    agent_doc_id_in_txn, created_at_millis, refuse, vector_literal, MemoryParams, MemoryStore,
    MAX_ATTEMPTS_PER_PAGE, MAX_OUTCOMES_PER_PAGE, MAX_PAGE, MAX_RECALL_PROBLEMS, PROBLEM_NEIGHBORS,
};

const DEFAULT_PAGE: usize = 25;
const RRF_K: f64 = 60.0;
const RECALL_ATTEMPTS_PER_PROBLEM: usize = 6;
const RECALL_OUTCOMES_PER_ATTEMPT: usize = 4;
pub(super) const NEWEST_UNRESOLVED_SCAN: usize = 50;
/// Alias links one recall, show or list call follows. Each link is one indexed
/// point read forward or one indexed reverse page, so the work is bounded by
/// the keys the caller cites rather than by every alias the agent ever wrote;
/// a chain longer than this stops resolution and says so.
const MAX_ALIAS_LINKS: usize = 400;

pub(super) struct AliasResolution {
    pub(super) edges: Vec<(String, String)>,
    pub(super) capped: bool,
}

fn page(args: &MemoryParams) -> anyhow::Result<(usize, usize)> {
    let limit = args.limit.unwrap_or(DEFAULT_PAGE).clamp(1, MAX_PAGE);
    let offset = match args.cursor.as_deref() {
        None => 0,
        Some(cursor) => cursor.parse::<usize>().map_err(|_| {
            refuse("cursor must be the next_cursor from the previous page; omit it to start at the first page")
        })?,
    };
    Ok((limit, offset))
}

fn citation_keys(aliases: &[(String, String)], canonical: &str) -> Vec<String> {
    let mut keys: Vec<String> = aliases
        .iter()
        .map(|(from, _)| from.clone())
        .filter(|from| resolve(aliases, from) == canonical)
        .collect();
    keys.push(canonical.to_owned());
    keys.sort();
    keys.dedup();
    keys
}

fn score_json(score: Option<Score>) -> Value {
    match score {
        Some(score) => json!({"passed": score.passed, "total": score.total}),
        None => Value::Null,
    }
}

fn latest_json(latest: Option<Observation>) -> Value {
    match latest {
        Some(observation) => json!({
            "outcome_key": observation.outcome_key,
            "score": score_json(observation.score),
            "provenance": observation.provenance,
        }),
        None => Value::Null,
    }
}

pub(super) struct RecallPage {
    pub(super) ranking: &'static str,
    pub(super) ranks: Vec<String>,
    pub(super) experience: Experience,
    pub(super) history_truncated: bool,
    pub(super) aliases_capped: bool,
    pub(super) retrieval_capped: bool,
    pub(super) unresolved_scan_capped: bool,
}

pub(super) struct NewProblem<'a> {
    pub(super) problem_key: &'a str,
    pub(super) name: &'a str,
    pub(super) normalized: &'a str,
    pub(super) vector: &'a [f32],
    pub(super) request_id: Option<&'a str>,
    pub(super) session_id: Option<&'a str>,
    pub(super) provenance: &'a Value,
    pub(super) created_at: &'a str,
}

pub(super) async fn ensure_problem_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    agent_doc_id: &str,
    agent_did: &str,
    problem: &NewProblem<'_>,
) -> anyhow::Result<ProblemRecord> {
    let existing = txn
        .run(
            &Query::select(Selection::owned(PROBLEM_FIELDS))
                .filter(
                    scoped(
                        agent_memory_problem::AGENT_DID,
                        agent_memory_problem::AGENT_DOC_ID,
                        agent_did,
                        agent_doc_id,
                    )
                    .and(keyed(
                        agent_memory_problem::PROBLEM_KEY,
                        problem.problem_key,
                    )),
                )
                .limit(1)
                .render(),
        )
        .await?;
    if let Some(record) = parse_problems(&existing).into_iter().next() {
        return Ok(record);
    }
    let landing = txn
        .run(
            &Query::select(Selection::owned(PROBLEM_FIELDS))
                .filter(
                    scoped(
                        agent_memory_problem::AGENT_DID,
                        agent_memory_problem::AGENT_DOC_ID,
                        agent_did,
                        agent_doc_id,
                    )
                    .and(keyed(
                        agent_memory_problem::NORMALIZED_NAME,
                        problem.normalized,
                    )),
                )
                .limit(1)
                .render(),
        )
        .await?;
    let landed: Vec<ProblemRecord> = parse_problems(&landing);
    if let Some(key) = lands_on(
        &landed.iter().map(ProblemRecord::row).collect::<Vec<_>>(),
        problem.name,
    ) {
        if let Some(record) = landed.into_iter().find(|record| record.problem_key == key) {
            return Ok(record);
        }
    }
    let input = Input::new()
        .set(agent_memory_problem::PROBLEM_KEY, problem.problem_key)
        .set(agent_memory_problem::AGENT_DID, agent_did)
        .set(agent_memory_problem::AGENT_DOC_ID, agent_doc_id)
        .set(agent_memory_problem::NAME, problem.name)
        .set(agent_memory_problem::NORMALIZED_NAME, problem.normalized)
        .set(agent_memory_problem::EMBEDDING, problem.vector)
        .set(
            agent_memory_problem::EMBED_MODEL_ID,
            gents_memory_embed::MODEL_ID,
        )
        .set_optional(agent_memory_problem::OPENED_REQUEST_ID, problem.request_id)
        .set_optional(agent_memory_problem::OPENED_SESSION_ID, problem.session_id)
        .set(agent_memory_problem::PROVENANCE, problem.provenance)
        .set(agent_memory_problem::CREATED_AT, problem.created_at);
    let created = txn.run(&Create::new(input).render()).await?;
    gents_store::graphql::created_doc_id(&created, PROBLEM_COLLECTION)?;
    Ok(ProblemRecord {
        problem_key: problem.problem_key.to_owned(),
        name: problem.name.to_owned(),
        carried_from: None,
        created_at: problem.created_at.to_owned(),
    })
}

fn request_provenance_query(request_id: &str) -> Rendered {
    Query::select(Selection::owned(
        "executed_model_name executed_reasoning_effort executed_inference_profile_id executed_runtime_generation workspace_id session_id backend_id",
    ))
    .filter(Filter::eq(agent_request::REQUEST_ID, request_id))
    .limit(1)
    .render()
}

fn caller_context_from_row(
    row: Option<&Value>,
    request_id: Option<&str>,
    session_id: Option<&str>,
) -> CallerContext {
    let mut values: Map<String, Value> = Map::new();
    let mut executed_model_name = None;
    let mut session_id = session_id.map(str::to_owned);
    if let Some(row) = row {
        for field in [
            "executed_model_name",
            "executed_inference_profile_id",
            "executed_reasoning_effort",
        ] {
            if let Some(text) = row.get(field).and_then(Value::as_str) {
                values.insert(field.to_owned(), Value::String(text.to_owned()));
                if field == "executed_model_name" && !text.is_empty() {
                    executed_model_name = Some(text.to_owned());
                }
            }
        }
        if let Some(backend) = row.get("backend_id").and_then(Value::as_str) {
            values.insert("backend_id".to_owned(), Value::String(backend.to_owned()));
        }
        if let Some(generation) = row
            .get("executed_runtime_generation")
            .and_then(Value::as_i64)
        {
            values.insert("executed_runtime_generation".to_owned(), json!(generation));
        }
        if let Some(workspace) = row.get("workspace_id").and_then(Value::as_str) {
            values.insert(
                "workspace_id".to_owned(),
                Value::String(workspace.to_owned()),
            );
        }
        if let Some(session) = row.get("session_id").and_then(Value::as_str) {
            session_id = Some(session.to_owned());
        }
    }
    if let Some(request_id) = request_id {
        values.insert(
            "request_id".to_owned(),
            Value::String(request_id.to_owned()),
        );
    }
    if let Some(session) = session_id.as_deref() {
        values.insert("session_id".to_owned(), Value::String(session.to_owned()));
    }
    CallerContext {
        request_id: request_id.map(str::to_owned),
        session_id,
        executed_model_name,
        provenance: Value::Object(values),
    }
}

/// The provenance a write transaction reads from its AgentRequest, so the
/// attempt and the configuration write see the same transaction.
pub(super) async fn caller_context_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    request_id: Option<&str>,
    session_id: Option<&str>,
) -> anyhow::Result<CallerContext> {
    let row = match request_id {
        Some(request_id) => {
            let value = txn.run(&request_provenance_query(request_id)).await?;
            value.pointer("/data/AgentRequest/0").cloned()
        }
        None => None,
    };
    Ok(caller_context_from_row(
        row.as_ref(),
        request_id,
        session_id,
    ))
}

impl MemoryStore<'_> {
    pub(super) async fn caller_context(
        &self,
        request_id: Option<&str>,
        session_id: Option<&str>,
    ) -> anyhow::Result<CallerContext> {
        let row = match request_id {
            Some(request_id) => {
                let value = self.read(&request_provenance_query(request_id)).await?;
                value.pointer("/data/AgentRequest/0").cloned()
            }
            None => None,
        };
        Ok(caller_context_from_row(
            row.as_ref(),
            request_id,
            session_id,
        ))
    }

    fn reader(&self, context: &CallerContext) -> Current {
        Current {
            agent_did: self.agent_did.to_owned(),
            executed_model_name: context.executed_model_name.clone(),
        }
    }

    async fn next_alias(&self, key: &str) -> anyhow::Result<Option<String>> {
        let value = self
            .read(
                &Query::select(Selection::owned("to_problem_key"))
                    .filter(
                        scoped(
                            agent_memory_alias::AGENT_DID,
                            agent_memory_alias::AGENT_DOC_ID,
                            self.agent_did,
                            &self.agent_doc_id,
                        )
                        .and(keyed(agent_memory_alias::FROM_PROBLEM_KEY, key)),
                    )
                    .limit(1)
                    .render(),
            )
            .await?;
        Ok(value
            .pointer("/data/AgentMemoryAlias/0/to_problem_key")
            .and_then(Value::as_str)
            .map(str::to_owned))
    }

    /// The alias edges that resolve `seeds` and every problem merged into
    /// their canonical keys: one indexed point read per forward link, then one
    /// indexed reverse page per level. Alias rows of problems the caller did
    /// not cite are never read.
    async fn alias_resolution(&self, seeds: &[String]) -> anyhow::Result<AliasResolution> {
        let mut edges: Vec<(String, String)> = Vec::new();
        let mut visited: Vec<String> = Vec::new();
        let mut roots: Vec<String> = Vec::new();
        let mut capped = false;
        for seed in seeds {
            let mut current = seed.clone();
            loop {
                if visited.iter().any(|key| key == &current) {
                    break;
                }
                visited.push(current.clone());
                if edges.len() >= MAX_ALIAS_LINKS {
                    capped = true;
                    break;
                }
                match self.next_alias(&current).await? {
                    Some(target) => {
                        edges.push((current.clone(), target.clone()));
                        current = target;
                    }
                    None => break,
                }
            }
            if capped {
                break;
            }
            let root = resolve(&edges, seed);
            if !roots.contains(&root) {
                roots.push(root);
            }
        }
        let mut reverse_seen = roots.clone();
        let mut frontier = roots;
        while !frontier.is_empty() {
            let remaining = MAX_ALIAS_LINKS.saturating_sub(edges.len());
            if remaining == 0 {
                capped = true;
                break;
            }
            let value = self
                .read(
                    &Query::select(Selection::owned("from_problem_key to_problem_key"))
                        .filter(
                            scoped(
                                agent_memory_alias::AGENT_DID,
                                agent_memory_alias::AGENT_DOC_ID,
                                self.agent_did,
                                &self.agent_doc_id,
                            )
                            .and(Filter::any_of(
                                agent_memory_alias::TO_PROBLEM_KEY,
                                &frontier,
                            )),
                        )
                        .limit((remaining.min(MAX_PAGE) + 1) as u64)
                        .render(),
                )
                .await?;
            let page = parse_aliases(&value)?;
            if page.len() > remaining {
                capped = true;
            }
            let mut next = Vec::new();
            for (from, to) in page.into_iter().take(remaining) {
                if !edges.iter().any(|(edge, _)| edge == &from) {
                    edges.push((from.clone(), to));
                }
                if !reverse_seen.iter().any(|key| key == &from) {
                    reverse_seen.push(from.clone());
                    next.push(from);
                }
            }
            frontier = next;
        }
        Ok(AliasResolution { edges, capped })
    }

    async fn problems_by_key(&self, keys: &[String]) -> anyhow::Result<Vec<ProblemRecord>> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let value = self
            .read(
                &Query::select(Selection::owned(PROBLEM_FIELDS))
                    .filter(
                        scoped(
                            agent_memory_problem::AGENT_DID,
                            agent_memory_problem::AGENT_DOC_ID,
                            self.agent_did,
                            &self.agent_doc_id,
                        )
                        .and(Filter::any_of(agent_memory_problem::PROBLEM_KEY, keys)),
                    )
                    .render(),
            )
            .await?;
        Ok(parse_problems(&value))
    }

    async fn attempts_for_keys(
        &self,
        keys: &[String],
        limit: usize,
        offset: usize,
    ) -> anyhow::Result<Vec<AttemptRow>> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let value = self
            .read_document(&format!(
                "{{AgentMemoryAttempt(filter: {{_and: [{{agent_did: {{_eq: \"{agent}\"}}}}, {{agent_doc_id: {{_eq: \"{doc}\"}}}}, {{problem_key: {{_in: {keys}}}}}]}}, order: [{{created_at: DESC}}], limit: {limit}, offset: {offset}) {{ attempt_key problem_key predicted accepted carried_from created_at provenance }}}}",
                keys = string_list(keys),
                agent = gents_store::graphql::escape_graphql_string(self.agent_did),
                doc = gents_store::graphql::escape_graphql_string(&self.agent_doc_id),
            ))
            .await?;
        Ok(parse_attempts(&value))
    }

    async fn outcomes_for_attempts(
        &self,
        attempt_keys: &[String],
        limit: usize,
    ) -> anyhow::Result<(Vec<OutcomeRow>, bool)> {
        if attempt_keys.is_empty() {
            return Ok((Vec::new(), false));
        }
        let value = self
            .read_document(&format!(
                "{{AgentMemoryOutcome(filter: {{_and: [{{agent_did: {{_eq: \"{agent}\"}}}}, {{agent_doc_id: {{_eq: \"{doc}\"}}}}, {{attempt_key: {{_in: {keys}}}}}]}}, order: [{{created_at: ASC}}], limit: {probe}) {{ outcome_key attempt_key fixed missed passed total carried_from created_at provenance }}}}",
                keys = string_list(attempt_keys),
                agent = gents_store::graphql::escape_graphql_string(self.agent_did),
                doc = gents_store::graphql::escape_graphql_string(&self.agent_doc_id),
                probe = limit + 1,
            ))
            .await?;
        let mut outcomes = parse_outcomes(&value);
        let truncated = outcomes.len() > limit;
        outcomes.truncate(limit);
        Ok((outcomes, truncated))
    }

    async fn nearest_problems(&self, query: &str, exclude: &[String]) -> anyhow::Result<Value> {
        let (ranking, hits) = self
            .hybrid_problems(query, PROBLEM_NEIGHBORS + exclude.len())
            .await?;
        let hits = hits
            .into_iter()
            .filter(|hit| !exclude.iter().any(|key| key == &hit.problem_key))
            .take(PROBLEM_NEIGHBORS)
            .map(|hit| {
                json!({
                    "problem_key": hit.problem_key,
                    "name": hit.name,
                    "score": hit.score,
                })
            })
            .collect::<Vec<_>>();
        Ok(json!({"ranking": ranking, "hits": hits}))
    }

    async fn newest_problem_keys(&self, limit: usize) -> anyhow::Result<(Vec<String>, bool)> {
        let value = self
            .read_document(&format!(
                "{{AgentMemoryProblem(filter: {{_and: [{{agent_did: {{_eq: \"{agent}\"}}}}, {{agent_doc_id: {{_eq: \"{doc}\"}}}}]}}, order: [{{created_at: DESC}}], limit: {probe}) {{ problem_key }}}}",
                agent = gents_store::graphql::escape_graphql_string(self.agent_did),
                doc = gents_store::graphql::escape_graphql_string(&self.agent_doc_id),
                probe = limit + 1,
            ))
            .await?;
        let mut keys: Vec<String> = value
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
        let capped = keys.len() > limit;
        keys.truncate(limit);
        Ok((keys, capped))
    }

    async fn hybrid_problems(
        &self,
        query: &str,
        limit: usize,
    ) -> anyhow::Result<(&'static str, Vec<ProblemHit>)> {
        let filter = format!(
            "{{_and: [{{agent_did: {{_eq: \"{agent}\"}}}}, {{agent_doc_id: {{_eq: \"{doc}\"}}}}]}}",
            agent = gents_store::graphql::escape_graphql_string(self.agent_did),
            doc = gents_store::graphql::escape_graphql_string(&self.agent_doc_id),
        );
        let bm25_query = format!(
            "{{AgentMemoryProblem(filter: {filter}, limit: {limit}, order: [{{_alias: {{_score: DESC}}}}]) {{ _docID problem_key name created_at _score: BM25(query: \"{}\", fields: [\"name\"]) }}}}",
            gents_store::graphql::escape_graphql_string(query),
        );
        let vector = self
            .embedder
            .embed_one(query.to_owned())
            .await
            .map_err(|error| anyhow::anyhow!("embedding failed: {error}"))?;
        let literal = vector_literal(&vector);
        let dense_query = format!(
            "{{AgentMemoryProblem(filter: {filter}, limit: {limit}, order: [{{_alias: {{_score: DESC}}}}]) {{ _docID problem_key name created_at _score: SIMILARITY(embedding: {{vector: [{literal}]}}) }}}}",
        );
        let (bm25, dense) = tokio::join!(
            self.read_document(&bm25_query),
            self.read_document(&dense_query)
        );
        let bm25_rows = match bm25 {
            Ok(value) => problem_hits(&value),
            Err(error) => {
                tracing::warn!(%error, "memory problem BM25 search failed");
                Vec::new()
            }
        };
        let dense_rows = match dense {
            Ok(value) => problem_hits(&value),
            Err(error) => {
                tracing::warn!(%error, "memory problem dense search failed");
                Vec::new()
            }
        };
        let ranking = match (bm25_rows.is_empty(), dense_rows.is_empty()) {
            (false, false) => "hybrid",
            (false, true) => "bm25",
            (true, false) => "dense",
            (true, true) => "none",
        };
        Ok((ranking, fuse_problems(bm25_rows, dense_rows, limit)))
    }

    pub(super) async fn recall_page(
        &self,
        query: &str,
        current: &Current,
    ) -> anyhow::Result<RecallPage> {
        let (ranking, mut hits) = self.hybrid_problems(query, MAX_RECALL_PROBLEMS + 1).await?;
        let retrieval_capped = hits.len() > MAX_RECALL_PROBLEMS;
        hits.truncate(MAX_RECALL_PROBLEMS);
        let newest = self.newest_problem_keys(NEWEST_UNRESOLVED_SCAN).await?;
        let (newest, unresolved_scan_capped) = newest;
        let mut seeds: Vec<String> = hits.iter().map(|hit| hit.problem_key.clone()).collect();
        seeds.extend(newest.iter().cloned());
        seeds.sort();
        seeds.dedup();
        let AliasResolution {
            edges: aliases,
            capped: aliases_capped,
        } = self.alias_resolution(&seeds).await?;
        let mut ranks: Vec<String> = Vec::new();
        let mut keys: Vec<String> = Vec::new();
        for hit in &hits {
            let canonical = resolve(&aliases, &hit.problem_key);
            if !ranks.contains(&canonical) {
                ranks.push(canonical.clone());
            }
            keys.extend(citation_keys(&aliases, &canonical));
        }
        for key in &newest {
            keys.extend(citation_keys(&aliases, &resolve(&aliases, key)));
        }
        if keys.is_empty() {
            return Ok(RecallPage {
                ranking,
                ranks,
                experience: Experience {
                    problems: Vec::new(),
                    unattached: Vec::new(),
                },
                history_truncated: false,
                aliases_capped,
                retrieval_capped,
                unresolved_scan_capped,
            });
        }
        keys.sort();
        keys.dedup();
        let problems = self.problems_by_key(&keys).await?;
        let attempt_limit = (keys.len() * RECALL_ATTEMPTS_PER_PROBLEM).min(MAX_ATTEMPTS_PER_PAGE);
        let mut attempts = self.attempts_for_keys(&keys, attempt_limit + 1, 0).await?;
        let attempts_truncated = attempts.len() > attempt_limit;
        attempts.truncate(attempt_limit);
        let attempt_keys: Vec<String> = attempts
            .iter()
            .map(|attempt| attempt.attempt_key.clone())
            .collect();
        let outcome_limit =
            (attempt_keys.len() * RECALL_OUTCOMES_PER_ATTEMPT).min(MAX_OUTCOMES_PER_PAGE);
        let (outcomes, outcomes_truncated) = self
            .outcomes_for_attempts(&attempt_keys, outcome_limit)
            .await?;
        let mut experience = fold(
            current,
            &Rows {
                problems: problems.iter().map(ProblemRecord::row).collect(),
                attempts,
                outcomes,
                aliases,
            },
        );
        experience.problems.retain(|problem| {
            ranks.contains(&problem.problem_key) || unresolved_count(problem) > 0
        });
        Ok(RecallPage {
            ranking,
            ranks,
            experience,
            history_truncated: attempts_truncated || outcomes_truncated,
            aliases_capped,
            retrieval_capped,
            unresolved_scan_capped,
        })
    }

    pub(super) async fn problem(
        &self,
        args: MemoryParams,
        runtime: Option<&gents_loop::tool_call_lifecycle::runtime::CurrentToolRuntimeContext>,
    ) -> anyhow::Result<Value> {
        let request_id = runtime.and_then(|runtime| runtime.request_id.as_deref());
        let session_id = runtime.and_then(|runtime| runtime.session_id.as_deref());
        if let Some(key) = args.problem_key.clone() {
            return self.show_problem(&key, args, request_id, session_id).await;
        }
        let name = args.name.as_deref().ok_or_else(|| {
            anyhow::anyhow!(
                "problem requires name to open a problem or problem_key to show one; call memory help topic=problem"
            )
        })?;
        let normalized = normalize(name);
        if normalized.is_empty() {
            return Err(refuse("problem name must contain non-whitespace text"));
        }
        if normalized.chars().count() > 4_000 {
            return Err(refuse("problem name exceeds 4000 characters"));
        }
        let problem_key = problem_key(self.agent_did, name);
        let vector = self
            .embedder
            .embed_one(name.to_owned())
            .await
            .map_err(|error| anyhow::anyhow!("embedding failed: {error}"))?;
        let context = self.caller_context(request_id, session_id).await?;
        let record = self
            .open_problem(&problem_key, name, &normalized, &vector, &context)
            .await?;
        let nearest = self
            .nearest_problems(name, std::slice::from_ref(&record.problem_key))
            .await?;
        Ok(json!({
            "problem_key": record.problem_key,
            "name": record.name,
            "normalized_name": normalized,
            "created_at": record.created_at,
            "nearest": nearest,
        }))
    }

    async fn open_problem(
        &self,
        problem_key: &str,
        name: &str,
        normalized: &str,
        vector: &[f32],
        context: &CallerContext,
    ) -> anyhow::Result<ProblemRecord> {
        let problem_key = problem_key.to_owned();
        let name = name.to_owned();
        let normalized = normalized.to_owned();
        let vector = vector.to_vec();
        let request_id = context.request_id.clone();
        let session_id = context.session_id.clone();
        let provenance = context.provenance.clone();
        let created_at = Utc::now().to_rfc3339();
        let node_did = self.node_did.to_owned();
        let agent_did = self.agent_did.to_owned();
        self.access
            .transact_write("tool.memory.problem", move |txn| {
                let problem_key = problem_key.clone();
                let name = name.clone();
                let normalized = normalized.clone();
                let vector = vector.clone();
                let request_id = request_id.clone();
                let session_id = session_id.clone();
                let provenance = provenance.clone();
                let created_at = created_at.clone();
                let node_did = node_did.clone();
                let agent_did = agent_did.clone();
                Box::pin(async move {
                    let agent_doc_id = agent_doc_id_in_txn(txn, &node_did, &agent_did).await?;
                    ensure_problem_in_txn(
                        txn,
                        &agent_doc_id,
                        &agent_did,
                        &NewProblem {
                            problem_key: &problem_key,
                            name: &name,
                            normalized: &normalized,
                            vector: &vector,
                            request_id: request_id.as_deref(),
                            session_id: session_id.as_deref(),
                            provenance: &provenance,
                            created_at: &created_at,
                        },
                    )
                    .await
                })
            })
            .await
    }

    async fn show_problem(
        &self,
        requested_key: &str,
        args: MemoryParams,
        request_id: Option<&str>,
        session_id: Option<&str>,
    ) -> anyhow::Result<Value> {
        let requested_seed = requested_key.to_owned();
        let AliasResolution {
            edges: aliases,
            capped: aliases_capped,
        } = self.alias_resolution(&[requested_seed]).await?;
        let canonical = resolve(&aliases, requested_key);
        let keys = citation_keys(&aliases, &canonical);
        let problem_rows = self.problems_by_key(&keys).await?;
        let Some(record) = problem_rows
            .iter()
            .find(|record| record.problem_key == canonical)
            .cloned()
        else {
            return Err(refuse(format!(
                "no problem {requested_key}; call memory problem with name to open one or memory problems to list the index"
            )));
        };
        let nearest = self.nearest_problems(&record.name, &keys).await?;
        let (limit, offset) = page(&args)?;
        let attempts = self.attempts_for_keys(&keys, limit + 1, offset).await?;
        let attempts_truncated = attempts.len() > limit;
        let attempts: Vec<AttemptRow> = attempts.into_iter().take(limit).collect();
        let attempt_keys: Vec<String> = attempts
            .iter()
            .map(|attempt| attempt.attempt_key.clone())
            .collect();
        let (outcomes, outcomes_truncated) = self
            .outcomes_for_attempts(&attempt_keys, MAX_OUTCOMES_PER_PAGE)
            .await?;
        let context = self.caller_context(request_id, session_id).await?;
        let experience = fold(
            &self.reader(&context),
            &Rows {
                problems: problem_rows.iter().map(ProblemRecord::row).collect(),
                attempts: attempts.clone(),
                outcomes,
                aliases: aliases.clone(),
            },
        );
        let problem = experience
            .problems
            .into_iter()
            .find(|problem| problem.problem_key == canonical)
            .unwrap_or(FoldedProblem {
                problem_key: canonical.clone(),
                name: Some(record.name.clone()),
                carried_from: record.carried_from.clone(),
                merged: Vec::new(),
                attempts: Vec::new(),
                latest: None,
                last_active: 0,
            });
        let next_cursor = attempts_truncated.then(|| (offset + attempts.len()).to_string());
        let unresolved = unresolved_count(&problem);
        Ok(json!({
            "problem_key": problem.problem_key,
            "requested_key": requested_key,
            "name": problem.name,
            "carried_from": problem.carried_from,
            "merged": problem.merged,
            "attempts": problem.attempts,
            "latest": latest_json(problem.latest.clone()),
            "unresolved": unresolved,
            "last_active": problem.last_active,
            "nearest": nearest,
            "attempts_truncated": attempts_truncated,
            "next_cursor": next_cursor,
            "outcomes_truncated": outcomes_truncated,
            "aliases_truncated": aliases_capped,
        }))
    }

    pub(super) async fn problems(
        &self,
        args: MemoryParams,
        runtime: Option<&gents_loop::tool_call_lifecycle::runtime::CurrentToolRuntimeContext>,
    ) -> anyhow::Result<Value> {
        let (limit, offset) = page(&args)?;
        let value = self
            .read_document(&format!(
                "{{AgentMemoryProblem(filter: {{_and: [{{agent_did: {{_eq: \"{agent}\"}}}}, {{agent_doc_id: {{_eq: \"{doc}\"}}}}]}}, order: [{{created_at: DESC}}], limit: {limit}, offset: {offset}) {{ problem_key name carried_from created_at }}}}",
                agent = gents_store::graphql::escape_graphql_string(self.agent_did),
                doc = gents_store::graphql::escape_graphql_string(&self.agent_doc_id),
                limit = limit + 1,
                offset = offset,
            ))
            .await?;
        let mut rows = parse_problems(&value);
        let truncated = rows.len() > limit;
        rows.truncate(limit);
        let next_cursor = truncated.then(|| (offset + rows.len()).to_string());
        let seeds: Vec<String> = rows
            .iter()
            .map(|record| record.problem_key.clone())
            .collect();
        let AliasResolution {
            edges: aliases,
            capped: aliases_capped,
        } = self.alias_resolution(&seeds).await?;
        let canonical_rows: Vec<ProblemRecord> = rows
            .iter()
            .filter(|record| resolve(&aliases, &record.problem_key) == record.problem_key)
            .cloned()
            .collect();
        let mut keys = Vec::new();
        for record in &canonical_rows {
            keys.extend(citation_keys(&aliases, &record.problem_key));
        }
        keys.sort();
        keys.dedup();
        let attempts = self
            .attempts_for_keys(&keys, MAX_ATTEMPTS_PER_PAGE + 1, 0)
            .await?;
        let attempts_truncated = attempts.len() > MAX_ATTEMPTS_PER_PAGE;
        let attempts: Vec<AttemptRow> = attempts.into_iter().take(MAX_ATTEMPTS_PER_PAGE).collect();
        let attempt_keys: Vec<String> = attempts
            .iter()
            .map(|attempt| attempt.attempt_key.clone())
            .collect();
        let (outcomes, outcomes_truncated) = self
            .outcomes_for_attempts(&attempt_keys, MAX_OUTCOMES_PER_PAGE)
            .await?;
        let context = self
            .caller_context(
                runtime.and_then(|runtime| runtime.request_id.as_deref()),
                runtime.and_then(|runtime| runtime.session_id.as_deref()),
            )
            .await?;
        let experience = fold(
            &self.reader(&context),
            &Rows {
                problems: rows.iter().map(ProblemRecord::row).collect(),
                attempts,
                outcomes,
                aliases: aliases.clone(),
            },
        );
        let entries: Vec<Value> = canonical_rows
            .iter()
            .map(|record| {
                let problem = experience
                    .problems
                    .iter()
                    .find(|problem| problem.problem_key == record.problem_key);
                let (count, latest, unresolved, flags, last_active, merged) = match problem {
                    Some(problem) => (
                        problem.attempts.len(),
                        problem.latest.clone(),
                        unresolved_count(problem),
                        flags(problem)
                            .iter()
                            .map(|relation| Value::String(relation.text().to_owned()))
                            .collect::<Vec<_>>(),
                        problem.last_active,
                        problem.merged.clone(),
                    ),
                    None => (
                        0,
                        None,
                        0,
                        Vec::new(),
                        created_at_millis(&record.created_at),
                        Vec::new(),
                    ),
                };
                json!({
                    "problem_key": record.problem_key,
                    "name": record.name,
                    "merged": merged,
                    "attempts": count,
                    "latest": latest_json(latest),
                    "unresolved": unresolved,
                    "provenance_flags": flags,
                    "last_active": last_active,
                })
            })
            .collect();
        Ok(json!({
            "problems": entries,
            "next_cursor": next_cursor,
            "attempts_truncated": attempts_truncated,
            "outcomes_truncated": outcomes_truncated,
            "aliases_truncated": aliases_capped,
        }))
    }
}

struct ProblemHit {
    problem_key: String,
    name: String,
    score: f64,
}

fn problem_hits(value: &Value) -> Vec<(String, String)> {
    value
        .pointer("/data/AgentMemoryProblem")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|row| {
                    Some((
                        row.get("problem_key")?.as_str()?.to_owned(),
                        row.get("name")?.as_str()?.to_owned(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn fuse_problems(
    bm25: Vec<(String, String)>,
    dense: Vec<(String, String)>,
    limit: usize,
) -> Vec<ProblemHit> {
    let mut fused: Vec<ProblemHit> = Vec::new();
    for (rank, (key, name)) in bm25.into_iter().enumerate() {
        let score = 1.0 / (RRF_K + (rank + 1) as f64);
        match fused.iter_mut().find(|hit| hit.problem_key == key) {
            Some(hit) => hit.score += score,
            None => fused.push(ProblemHit {
                problem_key: key,
                name,
                score,
            }),
        }
    }
    for (rank, (key, name)) in dense.into_iter().enumerate() {
        let score = 1.0 / (RRF_K + (rank + 1) as f64);
        match fused.iter_mut().find(|hit| hit.problem_key == key) {
            Some(hit) => hit.score += score,
            None => fused.push(ProblemHit {
                problem_key: key,
                name,
                score,
            }),
        }
    }
    fused.sort_by(|first, second| {
        second
            .score
            .total_cmp(&first.score)
            .then_with(|| first.problem_key.cmp(&second.problem_key))
    });
    fused.truncate(limit);
    fused
}
