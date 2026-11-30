use std::collections::{BTreeMap, BTreeSet};

use base64::Engine as _;
use chrono::Utc;
use gents_protocol::document_query::{
    fields::agent_memory_problem, Filter, Query, Rendered, Selection,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::experience::problem_key;
use super::experience_rows::{
    ALIAS_COLLECTION, ATTEMPT_COLLECTION, OUTCOME_COLLECTION, PROBLEM_COLLECTION,
};
use super::query::scoped;
use super::{content_hash, refuse, MemoryParams, MAX_PAGE, MEMORY_COLLECTION};

const DEFAULT_CARRY_LIMIT: usize = 25;
const EXHAUSTED: &str = "~";

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct CarryCursor {
    from_agent: String,
    include_facts: bool,
    problems: Option<String>,
    attempts: Option<String>,
    outcomes: Option<String>,
    aliases: Option<String>,
    facts: Option<String>,
}

impl CarryCursor {
    fn start(from_agent: &str, include_facts: bool) -> Self {
        Self {
            from_agent: from_agent.to_owned(),
            include_facts,
            problems: None,
            attempts: None,
            outcomes: None,
            aliases: None,
            facts: None,
        }
    }

    pub(super) fn exhausted(&self) -> bool {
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

    pub(super) fn encode(&self) -> anyhow::Result<String> {
        let bytes = serde_json::to_vec(self).map_err(anyhow::Error::from)?;
        Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
    }

    pub(super) fn decode(
        cursor: Option<&str>,
        from_agent: &str,
        include_facts: bool,
    ) -> anyhow::Result<Self> {
        let Some(text) = cursor.map(str::trim).filter(|cursor| !cursor.is_empty()) else {
            return Ok(Self::start(from_agent, include_facts));
        };
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(text)
            .map_err(|_| {
                anyhow::anyhow!("cursor is not one this tool returned; omit it for the first page")
            })?;
        let position: Self = serde_json::from_slice(&bytes).map_err(|_| {
            anyhow::anyhow!("cursor is not one this tool returned; omit it for the first page")
        })?;
        if position.from_agent != from_agent || position.include_facts != include_facts {
            return Err(refuse(format!(
                "cursor belongs to a carry from {} with include_facts={}; pass the same from_agent and include_facts, or omit the cursor for the first page",
                position.from_agent, position.include_facts
            )));
        }
        Ok(position)
    }
}

#[derive(Clone)]
pub(super) struct SourceProblem {
    pub(super) problem_key: String,
    pub(super) name: String,
    pub(super) provenance: Value,
    pub(super) opened_request_id: Option<String>,
    pub(super) opened_session_id: Option<String>,
    pub(super) created_at: String,
}

#[derive(Clone)]
pub(super) struct SourceAttempt {
    pub(super) attempt_key: String,
    pub(super) problem_key: String,
    pub(super) what: String,
    pub(super) rationale: String,
    pub(super) targets: Value,
    pub(super) predicted: Value,
    pub(super) accepted: bool,
    pub(super) provenance: Value,
    pub(super) request_id: Option<String>,
    pub(super) session_id: Option<String>,
    pub(super) created_at: String,
}

#[derive(Clone)]
pub(super) struct SourceOutcome {
    pub(super) outcome_key: String,
    pub(super) attempt_key: String,
    pub(super) fixed: Value,
    pub(super) missed: Value,
    pub(super) passed: Option<i64>,
    pub(super) total: Option<i64>,
    pub(super) note: String,
    pub(super) provenance: Value,
    pub(super) request_id: Option<String>,
    pub(super) created_at: String,
}

#[derive(Clone)]
pub(super) struct SourceAlias {
    pub(super) from_problem_key: String,
    pub(super) to_problem_key: String,
    pub(super) request_id: Option<String>,
    pub(super) created_at: String,
}

#[derive(Clone)]
pub(super) struct SourceFact {
    pub(super) memory_key: String,
    pub(super) text: String,
    pub(super) kind: String,
    pub(super) source: String,
    pub(super) metadata: Value,
    pub(super) created_at: String,
}

#[derive(Clone)]
pub(super) struct CarryPage {
    pub(super) problems: Vec<SourceProblem>,
    pub(super) attempts: Vec<SourceAttempt>,
    pub(super) outcomes: Vec<SourceOutcome>,
    pub(super) aliases: Vec<SourceAlias>,
    pub(super) facts: Vec<SourceFact>,
    pub(super) next: CarryCursor,
    pub(super) unparsable: Unparsable,
}

/// Fetched source rows this page could not parse, per collection. They are not
/// carried; a non-zero count says the page is incomplete.
#[derive(Clone, Copy, Default)]
pub(super) struct Unparsable {
    pub(super) problems: usize,
    pub(super) attempts: usize,
    pub(super) outcomes: usize,
    pub(super) aliases: usize,
    pub(super) facts: usize,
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

/// One collection's fetched rows: the rows that parsed, how many rows the
/// query returned, each fetched row's key in order, and how many rows could
/// not be parsed. A row that cannot be parsed is not carried, so the page
/// reports it rather than letting the count hide it.
struct FetchedRows<T> {
    rows: Vec<T>,
    fetched: usize,
    keys: Vec<Option<String>>,
    unparsable: usize,
}

fn parse_array<T>(
    value: &Value,
    collection: &str,
    key_field: &str,
    parse: impl Fn(&Value) -> Option<T>,
) -> FetchedRows<T> {
    let mut page = FetchedRows {
        rows: Vec::new(),
        fetched: 0,
        keys: Vec::new(),
        unparsable: 0,
    };
    let Some(rows) = value
        .pointer(&format!("/data/{collection}"))
        .and_then(Value::as_array)
    else {
        return page;
    };
    page.fetched = rows.len();
    page.keys = rows
        .iter()
        .map(|row| {
            row.get(key_field)
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect();
    for row in rows {
        match parse(row) {
            Some(item) => page.rows.push(item),
            None => page.unparsable += 1,
        }
    }
    page
}

pub(super) fn limit(args: &MemoryParams) -> usize {
    args.limit.unwrap_or(DEFAULT_CARRY_LIMIT).clamp(1, MAX_PAGE)
}

fn escape(value: &str) -> String {
    gents_store::graphql::escape_graphql_string(value)
}

fn source_filter(source: &str, source_doc: &str, after: Option<&str>, key_field: &str) -> String {
    match after.filter(|after| *after != EXHAUSTED) {
        Some(after) => format!(
            "{{_and: [{{agent_did: {{_eq: \"{}\"}}}}, {{agent_doc_id: {{_eq: \"{}\"}}}}, {{{key_field}: {{_gt: \"{}\"}}}}]}}",
            escape(source),
            escape(source_doc),
            escape(after),
        ),
        None => format!(
            "{{_and: [{{agent_did: {{_eq: \"{}\"}}}}, {{agent_doc_id: {{_eq: \"{}\"}}}}]}}",
            escape(source),
            escape(source_doc),
        ),
    }
}

fn source_problems_query(
    source: &str,
    source_doc: &str,
    limit: usize,
    after: Option<&str>,
) -> String {
    format!(
        "{{AgentMemoryProblem(filter: {}, order: [{{problem_key: ASC}}], limit: {limit}) {{ problem_key name provenance opened_request_id opened_session_id created_at }}}}",
        source_filter(source, source_doc, after, "problem_key"),
    )
}

fn source_attempts_query(
    source: &str,
    source_doc: &str,
    limit: usize,
    after: Option<&str>,
) -> String {
    format!(
        "{{AgentMemoryAttempt(filter: {}, order: [{{attempt_key: ASC}}], limit: {limit}) {{ attempt_key problem_key what rationale targets predicted accepted provenance request_id session_id created_at }}}}",
        source_filter(source, source_doc, after, "attempt_key"),
    )
}

fn source_outcomes_query(
    source: &str,
    source_doc: &str,
    limit: usize,
    after: Option<&str>,
) -> String {
    format!(
        "{{AgentMemoryOutcome(filter: {}, order: [{{outcome_key: ASC}}], limit: {limit}) {{ outcome_key attempt_key fixed missed passed total note provenance request_id created_at }}}}",
        source_filter(source, source_doc, after, "outcome_key"),
    )
}

fn source_aliases_query(
    source: &str,
    source_doc: &str,
    limit: usize,
    after: Option<&str>,
) -> String {
    format!(
        "{{AgentMemoryAlias(filter: {}, order: [{{from_problem_key: ASC}}], limit: {limit}) {{ from_problem_key to_problem_key request_id created_at }}}}",
        source_filter(source, source_doc, after, "from_problem_key"),
    )
}

fn source_facts_filter(source: &str, source_doc: &str, after: Option<&str>) -> String {
    let scoped = format!(
        "{{agent_did: {{_eq: \"{}\"}}}}, {{agent_doc_id: {{_eq: \"{}\"}}}}",
        escape(source),
        escape(source_doc),
    );
    match after.filter(|after| *after != EXHAUSTED) {
        Some(after) => format!(
            "{{_and: [{scoped}, {{memory_key: {{_gt: \"{}\"}}}}, {{forgotten_at: {{_eq: null}}}}]}}",
            escape(after),
        ),
        None => format!("{{_and: [{scoped}, {{forgotten_at: {{_eq: null}}}}]}}"),
    }
}

fn source_facts_query(source: &str, source_doc: &str, limit: usize, after: Option<&str>) -> String {
    format!(
        "{{{MEMORY_COLLECTION}(filter: {}, order: [{{memory_key: ASC}}], limit: {limit}) {{ memory_key text kind source metadata created_at }}}}",
        source_facts_filter(source, source_doc, after),
    )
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
    query: String,
) -> anyhow::Result<Value> {
    match position {
        Some(EXHAUSTED) => Ok(Value::Null),
        _ => txn.execute(&query).await.map_err(anyhow::Error::from),
    }
}

/// One page of each collection, each read with `key > position` and ordered by
/// its unique key. A position of `~` means that collection is finished, so no
/// query runs for it and no row is copied twice.
pub(super) async fn read_page(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    source: &str,
    source_doc: &str,
    page_limit: usize,
    position: &CarryCursor,
    include_facts: bool,
) -> anyhow::Result<CarryPage> {
    let probe = page_limit + 1;
    let (problems, attempts, outcomes) = tokio::try_join!(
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
    let problems = parse_array(
        &problems,
        PROBLEM_COLLECTION,
        "problem_key",
        SourceProblem::parse,
    );
    let attempts = parse_array(
        &attempts,
        ATTEMPT_COLLECTION,
        "attempt_key",
        SourceAttempt::parse,
    );
    let outcomes = parse_array(
        &outcomes,
        OUTCOME_COLLECTION,
        "outcome_key",
        SourceOutcome::parse,
    );
    let facts = parse_array(&facts, MEMORY_COLLECTION, "memory_key", SourceFact::parse);
    let mut unparsable = Unparsable {
        problems: problems.unparsable,
        attempts: attempts.unparsable,
        outcomes: outcomes.unparsable,
        aliases: 0,
        facts: match include_facts {
            true => facts.unparsable,
            false => 0,
        },
    };
    let (problems, problems_next) = advance(problems, page_limit, PROBLEM_COLLECTION)?;
    let (attempts, attempts_next) = advance(attempts, page_limit, ATTEMPT_COLLECTION)?;
    let (outcomes, outcomes_next) = advance(outcomes, page_limit, OUTCOME_COLLECTION)?;
    let (facts, facts_next) = match include_facts {
        true => advance(facts, page_limit, MEMORY_COLLECTION)?,
        false => (Vec::new(), Some(EXHAUSTED.to_owned())),
    };
    let mut next = CarryCursor {
        from_agent: position.from_agent.clone(),
        include_facts: position.include_facts,
        problems: problems_next,
        attempts: attempts_next,
        outcomes: outcomes_next,
        aliases: position.aliases.clone(),
        facts: facts_next,
    };
    let mut aliases = Vec::new();
    if next.problems.as_deref() == Some(EXHAUSTED) {
        let value = execute_unless_exhausted(
            txn,
            position.aliases.as_deref(),
            source_aliases_query(source, source_doc, probe, position.aliases.as_deref()),
        )
        .await?;
        let page = parse_array(
            &value,
            ALIAS_COLLECTION,
            "from_problem_key",
            SourceAlias::parse,
        );
        unparsable.aliases = page.unparsable;
        let (rows, aliases_next) = advance(page, page_limit, ALIAS_COLLECTION)?;
        aliases = rows;
        next.aliases = aliases_next;
    }
    Ok(CarryPage {
        problems,
        attempts,
        outcomes,
        aliases,
        facts,
        next,
        unparsable,
    })
}

/// Whether another page exists is decided by the rows the query returned, not
/// by the rows that parsed: a probe row that failed to parse still means more
/// rows follow. The next position is the key of the last row this page took,
/// so a row that failed to parse is reported and stepped over, not re-read,
/// and the probe row is delivered by the next page.
fn advance<T>(
    page: FetchedRows<T>,
    limit: usize,
    collection: &str,
) -> anyhow::Result<(Vec<T>, Option<String>)> {
    let mut rows = page.rows;
    rows.truncate(limit);
    if page.fetched <= limit {
        return Ok((rows, Some(EXHAUSTED.to_owned())));
    }
    let position = page
        .keys
        .get(limit.saturating_sub(1))
        .cloned()
        .flatten()
        .ok_or_else(|| {
            refuse(format!(
                "a fetched {collection} row has no key to page past; omit the cursor and lower the limit or carry fewer collections"
            ))
        })?;
    Ok((rows, Some(position)))
}

pub(super) async fn translation(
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
        for problem in parse_array(
            &value,
            PROBLEM_COLLECTION,
            "problem_key",
            SourceProblem::parse,
        )
        .rows
        {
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_page_counts_fetched_rows_and_steps_over_unparsable_ones() {
        let value = json!({"data": {"AgentMemoryProblem": [
            {"problem_key": "a", "name": "first"},
            {"problem_key": "b"},
            {"problem_key": "c", "name": "third"}
        ]}});
        let page = parse_array(
            &value,
            PROBLEM_COLLECTION,
            "problem_key",
            SourceProblem::parse,
        );
        assert_eq!(page.fetched, 3);
        assert_eq!(page.unparsable, 1);
        assert_eq!(page.rows.len(), 2);
        let (rows, next) = advance(page, 1, PROBLEM_COLLECTION).expect("the page advances");
        assert_eq!(rows.len(), 1);
        assert_eq!(
            next.as_deref(),
            Some("a"),
            "the cursor is the last row this page took, so the next page reads b and c"
        );
    }

    #[test]
    fn an_unparsable_probe_row_does_not_finish_the_collection() {
        let value = json!({"data": {"AgentMemoryProblem": [
            {"problem_key": "a", "name": "first"},
            {"problem_key": "b"}
        ]}});
        let page = parse_array(
            &value,
            PROBLEM_COLLECTION,
            "problem_key",
            SourceProblem::parse,
        );
        let (rows, next) = advance(page, 1, PROBLEM_COLLECTION).expect("the page advances");
        assert_eq!(rows.len(), 1);
        assert_eq!(
            next.as_deref(),
            Some("a"),
            "the unparsable probe row still means more rows follow"
        );
    }

    #[test]
    fn a_page_with_no_further_rows_is_exhausted() {
        let value = json!({"data": {"AgentMemoryProblem": [
            {"problem_key": "a", "name": "first"}
        ]}});
        let page = parse_array(
            &value,
            PROBLEM_COLLECTION,
            "problem_key",
            SourceProblem::parse,
        );
        let (_, next) = advance(page, 1, PROBLEM_COLLECTION).expect("the page advances");
        assert_eq!(next.as_deref(), Some(EXHAUSTED));
    }
}
