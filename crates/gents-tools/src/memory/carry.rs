use std::collections::{BTreeMap, BTreeSet};

use base64::Engine as _;
use chrono::Utc;
use gents_memory_embed::{DIMENSIONS, MODEL_ID};
use gents_protocol::document_query::{
    fields::{
        agent_memory, agent_memory_alias, agent_memory_attempt, agent_memory_outcome,
        agent_memory_problem,
    },
    Create, Direction, Field, Filter, Input, Query, Rendered, Selection,
};
use gents_store::config_client::TransactionFailure;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::experience::{normalize, problem_key, MergeDecision};
use super::experience_rows::{
    ALIAS_COLLECTION, ATTEMPT_COLLECTION, OUTCOME_COLLECTION, PROBLEM_COLLECTION,
};
use super::experience_write::admit_alias_in_txn;
use super::query::scoped;
use super::{content_hash, digest_key, MemoryParams, MemoryStore, MAX_PAGE, MEMORY_COLLECTION};

const DEFAULT_CARRY_LIMIT: usize = 25;
const EXHAUSTED: &str = "~";

#[derive(Clone, Default, Serialize, Deserialize)]
struct CarryCursor {
    problems: Option<String>,
    attempts: Option<String>,
    outcomes: Option<String>,
    aliases: Option<String>,
    facts: Option<String>,
}

impl CarryCursor {
    fn exhausted(&self) -> bool {
        [
            &self.problems,
            &self.attempts,
            &self.outcomes,
            &self.aliases,
            &self.facts,
        ]
        .into_iter()
        .all(|position| position.as_deref() == Some(EXHAUSTED))
    }

    fn encode(&self) -> anyhow::Result<String> {
        let bytes = serde_json::to_vec(self).map_err(anyhow::Error::from)?;
        Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
    }

    fn decode(cursor: Option<&str>) -> anyhow::Result<Self> {
        match cursor.map(str::trim).filter(|cursor| !cursor.is_empty()) {
            None => Ok(Self::default()),
            Some(text) => {
                let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
                    .decode(text)
                    .map_err(|_| {
                        anyhow::anyhow!(
                            "cursor is not one this tool returned; omit it for the first page"
                        )
                    })?;
                serde_json::from_slice(&bytes).map_err(|_| {
                    anyhow::anyhow!(
                        "cursor is not one this tool returned; omit it for the first page"
                    )
                })
            }
        }
    }
}

#[derive(Clone)]
struct SourceProblem {
    problem_key: String,
    name: String,
    provenance: Value,
    opened_request_id: Option<String>,
    opened_session_id: Option<String>,
    created_at: String,
}

#[derive(Clone)]
struct SourceAttempt {
    attempt_key: String,
    problem_key: String,
    what: String,
    rationale: String,
    targets: Value,
    predicted: Value,
    accepted: bool,
    provenance: Value,
    request_id: Option<String>,
    session_id: Option<String>,
    created_at: String,
}

#[derive(Clone)]
struct SourceOutcome {
    outcome_key: String,
    attempt_key: String,
    fixed: Value,
    missed: Value,
    passed: Option<i64>,
    total: Option<i64>,
    note: String,
    provenance: Value,
    request_id: Option<String>,
    created_at: String,
}

#[derive(Clone)]
struct SourceAlias {
    from_problem_key: String,
    to_problem_key: String,
    request_id: Option<String>,
    created_at: String,
}

#[derive(Clone)]
struct SourceFact {
    memory_key: String,
    text: String,
    kind: String,
    source: String,
    metadata: Value,
    created_at: String,
}

#[derive(Clone)]
struct CarryPage {
    problems: Vec<SourceProblem>,
    attempts: Vec<SourceAttempt>,
    outcomes: Vec<SourceOutcome>,
    aliases: Vec<SourceAlias>,
    facts: Vec<SourceFact>,
    next: CarryCursor,
}

struct CarryWrite {
    problems: usize,
    attempts: usize,
    outcomes: usize,
    facts: usize,
    next: CarryCursor,
    aliases: Vec<SourceAlias>,
    translated: BTreeMap<String, String>,
}

impl SourceProblem {
    fn parse(row: &Value) -> Option<Self> {
        Some(Self {
            problem_key: row.get("problem_key")?.as_str()?.to_owned(),
            name: row.get("name")?.as_str()?.to_owned(),
            provenance: field(row, "provenance"),
            opened_request_id: optional_string(row, "opened_request_id"),
            opened_session_id: optional_string(row, "opened_session_id"),
            created_at: timestamp(row),
        })
    }
}

impl SourceAttempt {
    fn parse(row: &Value) -> Option<Self> {
        Some(Self {
            attempt_key: row.get("attempt_key")?.as_str()?.to_owned(),
            problem_key: row.get("problem_key")?.as_str()?.to_owned(),
            what: string(row, "what"),
            rationale: string(row, "rationale"),
            targets: field(row, "targets"),
            predicted: field(row, "predicted"),
            accepted: row.get("accepted").and_then(Value::as_bool).unwrap_or(true),
            provenance: field(row, "provenance"),
            request_id: optional_string(row, "request_id"),
            session_id: optional_string(row, "session_id"),
            created_at: timestamp(row),
        })
    }
}

impl SourceOutcome {
    fn parse(row: &Value) -> Option<Self> {
        Some(Self {
            outcome_key: row.get("outcome_key")?.as_str()?.to_owned(),
            attempt_key: row.get("attempt_key")?.as_str()?.to_owned(),
            fixed: field(row, "fixed"),
            missed: field(row, "missed"),
            passed: row.get("passed").and_then(Value::as_i64),
            total: row.get("total").and_then(Value::as_i64),
            note: string(row, "note"),
            provenance: field(row, "provenance"),
            request_id: optional_string(row, "request_id"),
            created_at: timestamp(row),
        })
    }
}

impl SourceAlias {
    fn parse(row: &Value) -> Option<Self> {
        Some(Self {
            from_problem_key: row.get("from_problem_key")?.as_str()?.to_owned(),
            to_problem_key: row.get("to_problem_key")?.as_str()?.to_owned(),
            request_id: optional_string(row, "request_id"),
            created_at: timestamp(row),
        })
    }
}

impl SourceFact {
    fn parse(row: &Value) -> Option<Self> {
        Some(Self {
            memory_key: row.get("memory_key")?.as_str()?.to_owned(),
            text: row.get("text")?.as_str()?.to_owned(),
            kind: string(row, "kind"),
            source: string(row, "source"),
            metadata: field(row, "metadata"),
            created_at: timestamp(row),
        })
    }
}

fn string(row: &Value, field: &str) -> String {
    row.get(field)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn optional_string(row: &Value, field: &str) -> Option<String> {
    row.get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn field(row: &Value, name: &str) -> Value {
    row.get(name).cloned().unwrap_or(Value::Null)
}

fn timestamp(row: &Value) -> String {
    row.get("created_at")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| Utc::now().to_rfc3339())
}

fn parse_array<T>(value: &Value, collection: &str, parse: impl Fn(&Value) -> Option<T>) -> Vec<T> {
    value
        .pointer(&format!("/data/{collection}"))
        .and_then(Value::as_array)
        .map(|rows| rows.iter().filter_map(parse).collect())
        .unwrap_or_default()
}

fn limit(args: &MemoryParams) -> usize {
    args.limit.unwrap_or(DEFAULT_CARRY_LIMIT).clamp(1, MAX_PAGE)
}

fn page_filter<C>(
    agent: Field<C, gents_protocol::document_query::kind::Str>,
    doc: Field<C, gents_protocol::document_query::kind::Str>,
    key: Field<C, gents_protocol::document_query::kind::Str>,
    source: &str,
    source_doc: &str,
    after: Option<&str>,
) -> Filter<C> {
    let base = scoped(agent, doc, source, source_doc);
    match after.filter(|after| *after != EXHAUSTED) {
        Some(after) => base.and(Filter::gt(key, after)),
        None => base,
    }
}

fn source_problems_query(
    source: &str,
    source_doc: &str,
    limit: usize,
    after: Option<&str>,
) -> Rendered {
    Query::select(Selection::owned(
        "problem_key name provenance opened_request_id opened_session_id created_at",
    ))
    .filter(page_filter(
        agent_memory_problem::AGENT_DID,
        agent_memory_problem::AGENT_DOC_ID,
        agent_memory_problem::PROBLEM_KEY,
        source,
        source_doc,
        after,
    ))
    .order_by(agent_memory_problem::PROBLEM_KEY, Direction::Asc)
    .limit(limit as u64)
    .render()
}

fn source_attempts_query(
    source: &str,
    source_doc: &str,
    limit: usize,
    after: Option<&str>,
) -> Rendered {
    Query::select(Selection::owned(
        "attempt_key problem_key what rationale targets predicted accepted provenance request_id session_id created_at",
    ))
    .filter(page_filter(
        agent_memory_attempt::AGENT_DID,
        agent_memory_attempt::AGENT_DOC_ID,
        agent_memory_attempt::ATTEMPT_KEY,
        source,
        source_doc,
        after,
    ))
    .order_by(agent_memory_attempt::ATTEMPT_KEY, Direction::Asc)
    .limit(limit as u64)
    .render()
}

fn source_outcomes_query(
    source: &str,
    source_doc: &str,
    limit: usize,
    after: Option<&str>,
) -> Rendered {
    Query::select(Selection::owned(
        "outcome_key attempt_key fixed missed passed total note provenance request_id created_at",
    ))
    .filter(page_filter(
        agent_memory_outcome::AGENT_DID,
        agent_memory_outcome::AGENT_DOC_ID,
        agent_memory_outcome::OUTCOME_KEY,
        source,
        source_doc,
        after,
    ))
    .order_by(agent_memory_outcome::OUTCOME_KEY, Direction::Asc)
    .limit(limit as u64)
    .render()
}

fn source_aliases_query(
    source: &str,
    source_doc: &str,
    limit: usize,
    after: Option<&str>,
) -> Rendered {
    Query::select(Selection::owned(
        "from_problem_key to_problem_key request_id created_at",
    ))
    .filter(page_filter(
        agent_memory_alias::AGENT_DID,
        agent_memory_alias::AGENT_DOC_ID,
        agent_memory_alias::FROM_PROBLEM_KEY,
        source,
        source_doc,
        after,
    ))
    .order_by(agent_memory_alias::FROM_PROBLEM_KEY, Direction::Asc)
    .limit(limit as u64)
    .render()
}

fn source_facts_query(
    source: &str,
    source_doc: &str,
    limit: usize,
    after: Option<&str>,
) -> Rendered {
    Query::select(Selection::owned(
        "memory_key text kind source metadata created_at",
    ))
    .filter(page_filter(
        agent_memory::AGENT_DID,
        agent_memory::AGENT_DOC_ID,
        agent_memory::MEMORY_KEY,
        source,
        source_doc,
        after,
    ))
    .order_by(agent_memory::MEMORY_KEY, Direction::Asc)
    .limit(limit as u64)
    .render()
}

fn source_names_query(source: &str, source_doc: &str, keys: &[String]) -> Rendered {
    Query::select(Selection::owned("problem_key name"))
        .filter(
            scoped(
                agent_memory_problem::AGENT_DID,
                agent_memory_problem::AGENT_DOC_ID,
                source,
                source_doc,
            )
            .and(Filter::any_of(agent_memory_problem::PROBLEM_KEY, keys)),
        )
        .render()
}

async fn execute_unless_exhausted(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    position: Option<&str>,
    query: Rendered,
) -> anyhow::Result<Value> {
    match position {
        Some(EXHAUSTED) => Ok(Value::Null),
        _ => txn.run(&query).await.map_err(anyhow::Error::from),
    }
}

/// One page of each collection, each read with `key > position` and ordered by
/// its unique key. A position of `~` means that collection is finished, so no
/// query runs for it and no row is copied twice.
async fn read_page(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    source: &str,
    source_doc: &str,
    page_limit: usize,
    position: &CarryCursor,
    include_facts: bool,
) -> anyhow::Result<CarryPage> {
    let probe = page_limit + 1;
    let (problems, attempts, outcomes, aliases) = tokio::try_join!(
        execute_unless_exhausted(
            txn,
            position.problems.as_deref(),
            source_problems_query(source, source_doc, probe, position.problems.as_deref()),
        ),
        execute_unless_exhausted(
            txn,
            position.attempts.as_deref(),
            source_attempts_query(source, source_doc, probe, position.attempts.as_deref()),
        ),
        execute_unless_exhausted(
            txn,
            position.outcomes.as_deref(),
            source_outcomes_query(source, source_doc, probe, position.outcomes.as_deref()),
        ),
        execute_unless_exhausted(
            txn,
            position.aliases.as_deref(),
            source_aliases_query(source, source_doc, probe, position.aliases.as_deref()),
        ),
    )?;
    let facts = match include_facts {
        true => {
            execute_unless_exhausted(
                txn,
                position.facts.as_deref(),
                source_facts_query(source, source_doc, probe, position.facts.as_deref()),
            )
            .await?
        }
        false => Value::Null,
    };
    let mut problems = parse_array(&problems, PROBLEM_COLLECTION, SourceProblem::parse);
    let mut attempts = parse_array(&attempts, ATTEMPT_COLLECTION, SourceAttempt::parse);
    let mut outcomes = parse_array(&outcomes, OUTCOME_COLLECTION, SourceOutcome::parse);
    let mut aliases = parse_array(&aliases, ALIAS_COLLECTION, SourceAlias::parse);
    let mut facts = parse_array(&facts, MEMORY_COLLECTION, SourceFact::parse);
    let next = CarryCursor {
        problems: advance(&mut problems, page_limit, |row| row.problem_key.clone()),
        attempts: advance(&mut attempts, page_limit, |row| row.attempt_key.clone()),
        outcomes: advance(&mut outcomes, page_limit, |row| row.outcome_key.clone()),
        aliases: advance(&mut aliases, page_limit, |row| row.from_problem_key.clone()),
        facts: match include_facts {
            true => advance(&mut facts, page_limit, |row| row.memory_key.clone()),
            false => Some(EXHAUSTED.to_owned()),
        },
    };
    Ok(CarryPage {
        problems,
        attempts,
        outcomes,
        aliases,
        facts,
        next,
    })
}

fn advance<T>(rows: &mut Vec<T>, limit: usize, key: impl Fn(&T) -> String) -> Option<String> {
    let more = rows.len() > limit;
    rows.truncate(limit);
    match more {
        true => rows.last().map(key),
        false => Some(EXHAUSTED.to_owned()),
    }
}

async fn translation(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    caller: &str,
    source: &str,
    source_doc: &str,
    page: &CarryPage,
) -> anyhow::Result<BTreeMap<String, String>> {
    let mut translated = BTreeMap::new();
    for problem in &page.problems {
        translated.insert(
            problem.problem_key.clone(),
            problem_key(caller, &problem.name),
        );
    }
    let mut needed = BTreeSet::new();
    for attempt in &page.attempts {
        if !translated.contains_key(&attempt.problem_key) {
            needed.insert(attempt.problem_key.clone());
        }
    }
    for alias in &page.aliases {
        for key in [&alias.from_problem_key, &alias.to_problem_key] {
            if !translated.contains_key(key) {
                needed.insert(key.clone());
            }
        }
    }
    if !needed.is_empty() {
        let keys: Vec<String> = needed.into_iter().collect();
        let value = txn
            .run(&source_names_query(source, source_doc, &keys))
            .await?;
        for problem in parse_array(&value, PROBLEM_COLLECTION, SourceProblem::parse) {
            translated.insert(problem.problem_key, problem_key(caller, &problem.name));
        }
    }
    for attempt in &page.attempts {
        translated
            .entry(attempt.problem_key.clone())
            .or_insert_with(|| carried_problem_key(caller, &attempt.problem_key));
    }
    for alias in &page.aliases {
        for key in [&alias.from_problem_key, &alias.to_problem_key] {
            translated
                .entry(key.clone())
                .or_insert_with(|| carried_problem_key(caller, key));
        }
    }
    Ok(translated)
}

/// A deterministic key for a cited problem whose source row no longer exists:
/// Lean `fold` files the attempt under its cited key, and the carried row needs
/// a key in this agent's namespace that a retry reproduces.
fn carried_problem_key(caller: &str, source_key: &str) -> String {
    content_hash(caller, &format!("carried-problem:{source_key}"))
}

async fn existing_keys<C: gents_protocol::document_query::Collection>(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    agent: Field<C, gents_protocol::document_query::kind::Str>,
    doc: Field<C, gents_protocol::document_query::kind::Str>,
    key: Field<C, gents_protocol::document_query::kind::Str>,
    caller: &str,
    caller_doc: &str,
    keys: &[String],
) -> anyhow::Result<BTreeSet<String>> {
    if keys.is_empty() {
        return Ok(BTreeSet::new());
    }
    let value = txn
        .run(
            &Query::select(Selection::new().field(key))
                .filter(scoped(agent, doc, caller, caller_doc).and(Filter::any_of(key, keys)))
                .render(),
        )
        .await?;
    Ok(value
        .pointer(&format!("/data/{}", C::NAME))
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|row| {
                    row.get(key.name())
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .collect()
        })
        .unwrap_or_default())
}

async fn insert<C: gents_protocol::document_query::Collection>(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    input: Input<C>,
) -> anyhow::Result<()> {
    let created = txn.run(&Create::new(input).render()).await?;
    gents_store::graphql::created_doc_id(&created, C::NAME)?;
    Ok(())
}

async fn copy_problems(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    store: &MemoryStore<'_>,
    caller: &str,
    caller_doc: &str,
    source: &str,
    page: &CarryPage,
    translated: &BTreeMap<String, String>,
) -> anyhow::Result<usize> {
    let mut wanted: BTreeMap<String, &SourceProblem> = BTreeMap::new();
    for problem in &page.problems {
        let key = translated
            .get(&problem.problem_key)
            .cloned()
            .unwrap_or_else(|| problem_key(caller, &problem.name));
        wanted.entry(key).or_insert(problem);
    }
    let keys: Vec<String> = wanted.keys().cloned().collect();
    let existing = existing_keys(
        txn,
        agent_memory_problem::AGENT_DID,
        agent_memory_problem::AGENT_DOC_ID,
        agent_memory_problem::PROBLEM_KEY,
        caller,
        caller_doc,
        &keys,
    )
    .await?;
    let mut missing: Vec<(String, &SourceProblem)> = wanted
        .into_iter()
        .filter(|(key, _)| !existing.contains(key))
        .collect();
    if missing.is_empty() {
        return Ok(0);
    }
    let names: Vec<String> = missing.iter().map(|(_, p)| p.name.clone()).collect();
    let vectors = store
        .embedder
        .embed(names)
        .await
        .map_err(|error| anyhow::anyhow!("embedding failed: {error}"))?;
    anyhow::ensure!(
        vectors.len() == missing.len(),
        "embedding returned {} vectors for {} problem names",
        vectors.len(),
        missing.len()
    );
    let mut stored = 0;
    for ((key, problem), vector) in missing.drain(..).zip(vectors) {
        anyhow::ensure!(
            vector.len() == DIMENSIONS,
            "embedding width {} does not match the collection's {DIMENSIONS}",
            vector.len()
        );
        let input = Input::new()
            .set(agent_memory_problem::PROBLEM_KEY, &key)
            .set(agent_memory_problem::AGENT_DID, caller)
            .set(agent_memory_problem::AGENT_DOC_ID, caller_doc)
            .set(agent_memory_problem::NAME, &problem.name)
            .set(
                agent_memory_problem::NORMALIZED_NAME,
                normalize(&problem.name),
            )
            .set(agent_memory_problem::EMBEDDING, vector)
            .set(agent_memory_problem::EMBED_MODEL_ID, MODEL_ID)
            .set_optional(
                agent_memory_problem::OPENED_REQUEST_ID,
                problem.opened_request_id.as_deref(),
            )
            .set_optional(
                agent_memory_problem::OPENED_SESSION_ID,
                problem.opened_session_id.as_deref(),
            )
            .set(agent_memory_problem::PROVENANCE, &problem.provenance)
            .set(agent_memory_problem::CARRIED_FROM, source)
            .set(
                agent_memory_problem::SOURCE_PROBLEM_KEY,
                &problem.problem_key,
            )
            .set(agent_memory_problem::CREATED_AT, &problem.created_at);
        insert(txn, input).await?;
        stored += 1;
    }
    Ok(stored)
}

async fn copy_attempts(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    caller: &str,
    caller_doc: &str,
    source: &str,
    page: &CarryPage,
    translated: &BTreeMap<String, String>,
) -> anyhow::Result<usize> {
    let mut rows = Vec::new();
    for attempt in &page.attempts {
        let key = digest_key(&[caller, source, &attempt.attempt_key]);
        let problem = translated
            .get(&attempt.problem_key)
            .cloned()
            .ok_or_else(|| {
                anyhow::anyhow!("source problem {} was not translated", attempt.problem_key)
            })?;
        rows.push((key, problem, attempt));
    }
    let keys: Vec<String> = rows.iter().map(|(key, _, _)| key.clone()).collect();
    let existing = existing_keys(
        txn,
        agent_memory_attempt::AGENT_DID,
        agent_memory_attempt::AGENT_DOC_ID,
        agent_memory_attempt::ATTEMPT_KEY,
        caller,
        caller_doc,
        &keys,
    )
    .await?;
    let mut stored = 0;
    for (key, problem, attempt) in rows {
        if existing.contains(&key) {
            continue;
        }
        let input = Input::new()
            .set(agent_memory_attempt::ATTEMPT_KEY, &key)
            .set(agent_memory_attempt::AGENT_DID, caller)
            .set(agent_memory_attempt::AGENT_DOC_ID, caller_doc)
            .set(agent_memory_attempt::PROBLEM_KEY, &problem)
            .set(agent_memory_attempt::WHAT, &attempt.what)
            .set(agent_memory_attempt::RATIONALE, &attempt.rationale)
            .set(agent_memory_attempt::TARGETS, &attempt.targets)
            .set(agent_memory_attempt::PREDICTED, &attempt.predicted)
            .set(agent_memory_attempt::ACCEPTED, attempt.accepted)
            .set(agent_memory_attempt::PROVENANCE, &attempt.provenance)
            .set(agent_memory_attempt::CARRIED_FROM, source)
            .set(
                agent_memory_attempt::SOURCE_ATTEMPT_KEY,
                &attempt.attempt_key,
            )
            .set_optional(
                agent_memory_attempt::REQUEST_ID,
                attempt.request_id.as_deref(),
            )
            .set_optional(
                agent_memory_attempt::SESSION_ID,
                attempt.session_id.as_deref(),
            )
            .set(agent_memory_attempt::CREATED_AT, &attempt.created_at);
        insert(txn, input).await?;
        stored += 1;
    }
    Ok(stored)
}

async fn copy_outcomes(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    caller: &str,
    caller_doc: &str,
    source: &str,
    page: &CarryPage,
) -> anyhow::Result<usize> {
    let mut rows = Vec::new();
    for outcome in &page.outcomes {
        let key = digest_key(&[caller, source, &outcome.outcome_key]);
        let attempt = digest_key(&[caller, source, &outcome.attempt_key]);
        rows.push((key, attempt, outcome));
    }
    let keys: Vec<String> = rows.iter().map(|(key, _, _)| key.clone()).collect();
    let existing = existing_keys(
        txn,
        agent_memory_outcome::AGENT_DID,
        agent_memory_outcome::AGENT_DOC_ID,
        agent_memory_outcome::OUTCOME_KEY,
        caller,
        caller_doc,
        &keys,
    )
    .await?;
    let mut stored = 0;
    for (key, attempt, outcome) in rows {
        if existing.contains(&key) {
            continue;
        }
        let input = Input::new()
            .set(agent_memory_outcome::OUTCOME_KEY, &key)
            .set(agent_memory_outcome::AGENT_DID, caller)
            .set(agent_memory_outcome::AGENT_DOC_ID, caller_doc)
            .set(agent_memory_outcome::ATTEMPT_KEY, &attempt)
            .set(agent_memory_outcome::FIXED, &outcome.fixed)
            .set(agent_memory_outcome::MISSED, &outcome.missed)
            .set_optional(agent_memory_outcome::PASSED, outcome.passed)
            .set_optional(agent_memory_outcome::TOTAL, outcome.total)
            .set(agent_memory_outcome::NOTE, &outcome.note)
            .set(agent_memory_outcome::PROVENANCE, &outcome.provenance)
            .set(agent_memory_outcome::CARRIED_FROM, source)
            .set(
                agent_memory_outcome::SOURCE_OUTCOME_KEY,
                &outcome.outcome_key,
            )
            .set_optional(
                agent_memory_outcome::REQUEST_ID,
                outcome.request_id.as_deref(),
            )
            .set(agent_memory_outcome::CREATED_AT, &outcome.created_at);
        insert(txn, input).await?;
        stored += 1;
    }
    Ok(stored)
}

async fn copy_facts(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    store: &MemoryStore<'_>,
    caller: &str,
    caller_doc: &str,
    source: &str,
    page: &CarryPage,
) -> anyhow::Result<usize> {
    let mut rows = Vec::new();
    for fact in &page.facts {
        if fact.text.trim().is_empty() {
            continue;
        }
        let hash = content_hash(caller, &fact.text);
        rows.push((hash, fact));
    }
    let hashes: Vec<String> = rows.iter().map(|(hash, _)| hash.clone()).collect();
    let existing = existing_keys(
        txn,
        agent_memory::AGENT_DID,
        agent_memory::AGENT_DOC_ID,
        agent_memory::CONTENT_HASH,
        caller,
        caller_doc,
        &hashes,
    )
    .await?;
    let mut missing: Vec<(String, &SourceFact)> = rows
        .into_iter()
        .filter(|(hash, _)| !existing.contains(hash))
        .collect();
    if missing.is_empty() {
        return Ok(0);
    }
    let texts: Vec<String> = missing.iter().map(|(_, f)| f.text.clone()).collect();
    let vectors = store
        .embedder
        .embed(texts)
        .await
        .map_err(|error| anyhow::anyhow!("embedding failed: {error}"))?;
    anyhow::ensure!(
        vectors.len() == missing.len(),
        "embedding returned {} vectors for {} facts",
        vectors.len(),
        missing.len()
    );
    let node_did = store.node_did;
    let mut stored = 0;
    for ((hash, fact), vector) in missing.drain(..).zip(vectors) {
        anyhow::ensure!(
            vector.len() == DIMENSIONS,
            "embedding width {} does not match the collection's {DIMENSIONS}",
            vector.len()
        );
        let memory_key = format!("{caller}:{hash}");
        let input = Input::new()
            .set(agent_memory::MEMORY_KEY, &memory_key)
            .set(agent_memory::NODE_DID, node_did)
            .set(agent_memory::AGENT_DID, caller)
            .set(agent_memory::AGENT_DOC_ID, caller_doc)
            .set(agent_memory::CREATOR_DID, caller)
            .set(agent_memory::SOURCE, &fact.source)
            .set(agent_memory::KIND, &fact.kind)
            .set(agent_memory::TEXT, &fact.text)
            .set(agent_memory::EMBEDDING, vector)
            .set(agent_memory::CONTENT_HASH, &hash)
            .set(agent_memory::EMBED_MODEL_ID, MODEL_ID)
            .set(agent_memory::CARRIED_FROM, source)
            .set(agent_memory::SOURCE_MEMORY_KEY, &fact.memory_key)
            .set(agent_memory::CREATED_AT, &fact.created_at)
            .set(agent_memory::METADATA, &fact.metadata);
        insert(txn, input).await?;
        stored += 1;
    }
    Ok(stored)
}

impl MemoryStore<'_> {
    pub(super) async fn share(&self, args: MemoryParams, revoke: bool) -> anyhow::Result<Value> {
        let verb = if revoke { "unshare" } else { "share" };
        let other = args
            .to_agent
            .as_deref()
            .map(str::trim)
            .filter(|other| !other.is_empty())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "{verb} requires to_agent: the agent DID to {verb}; call config agent list to find it"
                )
            })?
            .to_owned();
        let other_did = identity::Did::new(&other).map_err(|error| {
            anyhow::anyhow!("to_agent must be an agent DID, so {verb} cannot name {other}: {error}")
        })?;
        anyhow::ensure!(
            other != self.agent_did,
            "{verb} changes what another agent may read; this agent already reads its own memory, so pass to_agent naming a different agent"
        );
        let caller = self.agent_did.to_owned();
        let node_did = self.node_did.to_owned();
        let next_call = format!("memory carry from_agent={caller}");
        let caller_doc = {
            let caller = caller.clone();
            let node_did = node_did.clone();
            self.access
                .transact_readonly("tool.memory.share.read", move |txn| {
                    let caller = caller.clone();
                    let node_did = node_did.clone();
                    Box::pin(async move {
                        let (caller_doc, _) = gents_documents::read_desired_state_record_in_txn(
                            txn,
                            gents_store::collection::Collection::Agent,
                            &node_did,
                            &caller,
                        )
                        .await?
                        .ok_or_else(|| {
                            anyhow::anyhow!("the agent has no readable Agent document")
                        })?;
                        Ok::<String, anyhow::Error>(caller_doc)
                    })
                })
                .await?
        };
        let doc_for_write = caller_doc.clone();
        self.access
            .transact_write("tool.memory.share", move |txn| {
                let doc = doc_for_write.clone();
                let other_did = other_did.clone();
                Box::pin(async move {
                    if revoke {
                        txn.delete_actor_relationship("Agent", &doc, "memory_reader", &other_did)
                            .await?;
                    } else {
                        txn.add_actor_relationship("Agent", &doc, "memory_reader", &other_did)
                            .await?;
                    }
                    Ok::<(), anyhow::Error>(())
                })
            })
            .await
            .map_err(|error| {
                if error.permission_denied() {
                    anyhow::anyhow!(
                        "{verb} needs update on this agent's own Agent document, which ACP refused; ask the User to run policy grant --subject {other} --collection Agent --doc {caller_doc} --relation memory_reader"
                    )
                } else {
                    error
                }
            })?;
        Ok(json!({
            "action": verb,
            "agent_did": self.agent_did,
            "to_agent": other,
            "memory_reader": !revoke,
            "next_call": next_call,
        }))
    }

    async fn require_memory_read(&self, source: &str) -> anyhow::Result<String> {
        let node_access = super::ConfigAccess::local_as(
            std::sync::Arc::clone(self.node),
            identity::Did::new(self.node_did)?,
        );
        let source_did = source.to_owned();
        let node_did = self.node_did.to_owned();
        let source_doc = node_access
            .transact_readonly("tool.memory.carry.source", move |txn| {
                let node_did = node_did.clone();
                let source_did = source_did.clone();
                Box::pin(async move {
                    super::agent_doc_id_in_txn(txn, &node_did, &source_did).await
                })
            })
            .await
            .map_err(|error| {
                anyhow::anyhow!(
                    "no Agent {source} is published on this node ({error}); call config agent list to find the agent DID"
                )
            })?;
        let observed = gents_store::identity::observe_document_permissions(
            self.node,
            self.node_did,
            &self.actor,
            Some(("Agent", &source_doc)),
            &["memory_read".to_owned()],
        )
        .await?;
        let held = observed
            .map(|observed| observed.held.first().copied().unwrap_or(false))
            .unwrap_or(false);
        anyhow::ensure!(
            held,
            "agent {source} has not shared memory with this agent; ask it to run memory share to_agent={}, then retry memory carry from_agent={source}",
            self.agent_did
        );
        Ok(source_doc)
    }

    /// Whether ACP lets this agent read the source's facts. Facts hold
    /// sensitive text, so the source lists them readable only through
    /// `memory_fact_reader`; experience reads through `memory_reader`.
    async fn holds_fact_read(&self, source_doc: &str) -> anyhow::Result<bool> {
        let observed = gents_store::identity::observe_document_permissions(
            self.node,
            self.node_did,
            &self.actor,
            Some(("Agent", source_doc)),
            &["memory_fact_read".to_owned()],
        )
        .await?;
        Ok(observed
            .map(|observed| observed.held.first().copied().unwrap_or(false))
            .unwrap_or(false))
    }

    pub(super) async fn carry(&self, args: MemoryParams) -> anyhow::Result<Value> {
        let source = args
            .from_agent
            .as_deref()
            .map(str::trim)
            .filter(|source| !source.is_empty())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "carry requires from_agent: the agent DID whose memory to copy; call config agent list to find it"
                )
            })?
            .to_owned();
        identity::Did::new(&source)?;
        anyhow::ensure!(
            source != self.agent_did,
            "carry copies another agent's memory; this agent already reads its own, so pass from_agent naming a different agent"
        );
        let source_doc = self.require_memory_read(&source).await?;
        let page_limit = limit(&args);
        let position = CarryCursor::decode(args.cursor.as_deref())?;
        let include_facts = args.include_facts.unwrap_or(false);
        let facts_granted = match include_facts {
            true => self.holds_fact_read(&source_doc).await?,
            false => false,
        };
        let caller = self.agent_did.to_owned();
        let node_did = self.node_did.to_owned();
        let source_owned = source.clone();
        let source_doc_owned = source_doc.clone();
        let write = self
            .access
            .transact_write("tool.memory.carry", move |txn| {
                let caller = caller.clone();
                let node_did = node_did.clone();
                let source = source_owned.clone();
                let source_doc = source_doc_owned.clone();
                let position = position.clone();
                Box::pin(async move {
                    let caller_doc = super::agent_doc_id_in_txn(txn, &node_did, &caller).await?;
                    let page = read_page(
                        txn,
                        &source,
                        &source_doc,
                        page_limit,
                        &position,
                        include_facts && facts_granted,
                    )
                    .await?;
                    let translated = translation(txn, &caller, &source, &source_doc, &page).await?;
                    let store = MemoryStore {
                        node: self.node,
                        node_did: &node_did,
                        actor: identity::Did::new(&caller)?,
                        agent_did: &caller,
                        agent_doc_id: caller_doc.clone(),
                        access: self.access,
                        embedder: self.embedder,
                    };
                    let problems = copy_problems(
                        txn,
                        &store,
                        &caller,
                        &caller_doc,
                        &source,
                        &page,
                        &translated,
                    )
                    .await?;
                    let attempts =
                        copy_attempts(txn, &caller, &caller_doc, &source, &page, &translated)
                            .await?;
                    let outcomes = copy_outcomes(txn, &caller, &caller_doc, &source, &page).await?;
                    let facts = match facts_granted {
                        true => {
                            copy_facts(txn, &store, &caller, &caller_doc, &source, &page).await?
                        }
                        false => 0,
                    };
                    Ok::<CarryWrite, anyhow::Error>(CarryWrite {
                        problems,
                        attempts,
                        outcomes,
                        facts,
                        next: page.next,
                        aliases: page.aliases,
                        translated,
                    })
                })
            })
            .await?;
        let CarryWrite {
            problems,
            attempts,
            outcomes,
            facts,
            next,
            aliases,
            translated,
        } = write;
        let mut aliases_stored = 0usize;
        let mut refused = Vec::new();
        for alias in aliases {
            let Some(from) = translated.get(&alias.from_problem_key).cloned() else {
                continue;
            };
            let Some(to) = translated.get(&alias.to_problem_key).cloned() else {
                continue;
            };
            if from == to {
                continue;
            }
            let caller = self.agent_did.to_owned();
            let node_did = self.node_did.to_owned();
            let from_for_txn = from.clone();
            let to_for_txn = to.clone();
            let request = alias.request_id.clone();
            let created_at = alias.created_at.clone();
            let admission = self
                .access
                .transact_write("tool.memory.carry.alias", move |txn| {
                    let caller = caller.clone();
                    let node_did = node_did.clone();
                    let from = from_for_txn.clone();
                    let to = to_for_txn.clone();
                    let request = request.clone();
                    let created_at = created_at.clone();
                    Box::pin(async move {
                        let caller_doc =
                            super::agent_doc_id_in_txn(txn, &node_did, &caller).await?;
                        admit_alias_in_txn(
                            txn,
                            &caller,
                            &caller_doc,
                            &from,
                            &to,
                            request.as_deref(),
                            &created_at,
                        )
                        .await
                    })
                })
                .await?;
            match admission.decision {
                MergeDecision::Admitted => aliases_stored += 1,
                decision => refused.push(json!({
                    "from": from,
                    "to": to,
                    "decision": decision.as_str(),
                })),
            }
        }
        let next_cursor = match next.exhausted() {
            true => None,
            false => Some(next.encode()?),
        };
        let facts_not_copied = (include_facts && !facts_granted).then(|| {
            format!(
                "facts were not copied: an administrator must grant memory_fact_reader on the source Agent document with policy grant --subject {} --collection Agent --doc {} --relation memory_fact_reader",
                self.agent_did, source_doc
            )
        });
        Ok(json!({
            "from_agent": source,
            "stored": {
                "problems": problems,
                "attempts": attempts,
                "outcomes": outcomes,
                "aliases": aliases_stored,
                "facts": facts,
            },
            "aliases_refused": refused,
            "limit": page_limit,
            "max_per_collection": MAX_PAGE,
            "next_cursor": next_cursor,
            "facts_not_copied": facts_not_copied,
        }))
    }
}
