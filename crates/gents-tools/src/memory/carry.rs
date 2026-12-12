use std::collections::{BTreeMap, BTreeSet};

use gents_memory_embed::{DIMENSIONS, MODEL_ID};
use gents_protocol::document_query::{
    fields::{agent_memory, agent_memory_attempt, agent_memory_outcome, agent_memory_problem},
    Create, Field, Filter, Input, Query, Selection,
};
use gents_store::config_client::TransactionFailure;
use serde_json::{json, Value};

use super::carry_read::{
    limit, read_page, translation, CarryCursor, CarryPage, SourceAlias, SourceFact, SourceProblem,
    Unparsable,
};
use super::experience::{normalize, problem_key, MergeDecision};
use super::experience_rows::{ATTEMPT_COLLECTION, OUTCOME_COLLECTION, PROBLEM_COLLECTION};
use super::experience_write::admit_alias_in_txn;
use super::query::scoped;
use super::{
    content_hash, digest_key, refuse, MemoryParams, MemoryStore, MAX_PAGE, MEMORY_COLLECTION,
};

struct CarryWrite {
    problems: usize,
    attempts: usize,
    outcomes: usize,
    facts: usize,
    next: CarryCursor,
    aliases: Vec<SourceAlias>,
    translated: BTreeMap<String, String>,
    unparsable: Unparsable,
}

async fn existing_keys<C>(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    agent: Field<C, gents_protocol::document_query::kind::Str>,
    doc: Field<C, gents_protocol::document_query::kind::DocId>,
    key: Field<C, gents_protocol::document_query::kind::Str>,
    caller: &str,
    caller_doc: &str,
    keys: &[String],
) -> anyhow::Result<BTreeSet<String>>
where
    C: gents_protocol::document_query::Collection,
{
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
        agent_memory_problem::AGENT_ID,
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
    if vectors.len() != missing.len() {
        return Err(refuse(format!(
            "embedding returned {} vectors for {} problem names",
            vectors.len(),
            missing.len()
        )));
    }
    let mut stored = 0;
    for ((key, problem), vector) in missing.drain(..).zip(vectors) {
        if vector.len() != DIMENSIONS {
            return Err(refuse(format!(
                "embedding width {} does not match the collection's {DIMENSIONS}",
                vector.len()
            )));
        }
        let input = Input::new()
            .set(agent_memory_problem::PROBLEM_KEY, &key)
            .set(agent_memory_problem::AGENT_DID, caller)
            .set(agent_memory_problem::AGENT_ID, caller_doc)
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
        let created = txn.run(&Create::new(input).render()).await?;
        gents_store::graphql::created_doc_id(&created, PROBLEM_COLLECTION)?;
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
        agent_memory_attempt::AGENT_ID,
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
            .set(agent_memory_attempt::AGENT_ID, caller_doc)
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
        let created = txn.run(&Create::new(input).render()).await?;
        gents_store::graphql::created_doc_id(&created, ATTEMPT_COLLECTION)?;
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
        agent_memory_outcome::AGENT_ID,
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
            .set(agent_memory_outcome::AGENT_ID, caller_doc)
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
        let created = txn.run(&Create::new(input).render()).await?;
        gents_store::graphql::created_doc_id(&created, OUTCOME_COLLECTION)?;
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
        agent_memory::AGENT_ID,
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
    if vectors.len() != missing.len() {
        return Err(refuse(format!(
            "embedding returned {} vectors for {} facts",
            vectors.len(),
            missing.len()
        )));
    }
    let node_did = store.node_did;
    let mut stored = 0;
    for ((hash, fact), vector) in missing.drain(..).zip(vectors) {
        if vector.len() != DIMENSIONS {
            return Err(refuse(format!(
                "embedding width {} does not match the collection's {DIMENSIONS}",
                vector.len()
            )));
        }
        let memory_key = format!("{caller}:{hash}");
        let input = Input::new()
            .set(agent_memory::MEMORY_KEY, &memory_key)
            .set(agent_memory::NODE_DID, node_did)
            .set(agent_memory::AGENT_DID, caller)
            .set(agent_memory::AGENT_ID, caller_doc)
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
        let created = txn.run(&Create::new(input).render()).await?;
        gents_store::graphql::created_doc_id(&created, MEMORY_COLLECTION)?;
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
        if other == self.agent_did {
            return Err(refuse(format!(
                "{verb} changes what another agent may read; this agent already reads its own memory, so pass to_agent naming a different agent"
            )));
        }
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
        let opaque_refusal = || {
            refuse(format!(
                "cannot carry memory from {source}: agent {source} is not readable or has not shared memory with this agent; ask it to run memory share to_agent={}, then retry memory carry from_agent={source}",
                self.agent_did
            ))
        };
        let source_did = source.to_owned();
        let node_did = self.node_did.to_owned();
        // Resolve the source Agent document strictly under caller access (never
        // Node DID). If the caller holds `memory_reader` without `Agent#read`,
        // fall back to extracting `_agentID` from caller-readable experience rows
        // (which ACP already gates on `parent->memory_read`).
        let source_doc = self
            .access
            .transact_readonly("tool.memory.carry.source", move |txn| {
                let node_did = node_did.clone();
                let source_did = source_did.clone();
                Box::pin(async move {
                    if let Ok(doc) = super::agent_doc_id_in_txn(txn, &node_did, &source_did).await {
                        return Ok::<Option<String>, anyhow::Error>(Some(doc));
                    }
                    let escaped = gents_store::graphql::escape_graphql_string(&source_did);
                    for collection in [
                        "AgentMemoryProblem",
                        "AgentMemoryAttempt",
                        "AgentMemoryOutcome",
                        "AgentMemoryAlias",
                        "AgentMemory",
                    ] {
                        let query = format!(
                            "{{{collection}(filter: {{agent_did: {{_eq: \"{escaped}\"}}}}, limit: 1) {{ _agentID }}}}"
                        );
                        if let Ok(response) = txn.execute(&query).await {
                            if let Some(doc_id) = response
                                .pointer(&format!("/data/{collection}/0/_agentID"))
                                .and_then(Value::as_str)
                                .filter(|id| !id.trim().is_empty())
                            {
                                return Ok(Some(doc_id.to_owned()));
                            }
                        }
                    }
                    Ok(None)
                })
            })
            .await
            .ok()
            .flatten()
            .ok_or_else(opaque_refusal)?;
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
        if !held {
            return Err(opaque_refusal());
        }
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
        if source == self.agent_did {
            return Err(refuse(
                "carry copies another agent's memory; this agent already reads its own, so pass from_agent naming a different agent",
            ));
        }
        let source_doc = self.require_memory_read(&source).await?;
        let page_limit = limit(&args);
        let include_facts = args.include_facts.unwrap_or(false);
        let position = CarryCursor::decode(args.cursor.as_deref(), &source, include_facts)?;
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
                        unparsable: page.unparsable,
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
            unparsable,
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
                .await;
            match admission {
                Ok(admission) => match admission.decision {
                    MergeDecision::Admitted => aliases_stored += 1,
                    MergeDecision::AlreadyMerged
                        if admission.merged_to.as_deref() == Some(to.as_str()) =>
                    {
                        aliases_stored += 1
                    }
                    decision => refused.push(json!({
                        "from": from,
                        "to": to,
                        "decision": decision.as_str(),
                    })),
                },
                Err(error) => refused.push(json!({
                    "from": from,
                    "to": to,
                    "error": format!("{error:#}"),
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
            "unparsable": {
                "problems": unparsable.problems,
                "attempts": unparsable.attempts,
                "outcomes": unparsable.outcomes,
                "aliases": unparsable.aliases,
                "facts": unparsable.facts,
            },
            "limit": page_limit,
            "max_per_collection": MAX_PAGE,
            "next_cursor": next_cursor,
            "facts_not_copied": facts_not_copied,
        }))
    }
}
