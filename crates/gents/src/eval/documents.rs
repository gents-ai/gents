use anyhow::{Context, Result};
use gents_protocol::request_lifecycle::RequestLifecycleState;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::outcome::{classify, EvidenceClass, OutcomeKind, ProviderReason};
use super::subject::SubjectUsage;
use gents_documents::{EvalSplit, EvalTier};
use gents_store::config_client::ConfigAccess;
use gents_store::graphql::escape_graphql_string;

pub const DENOMINATOR_POLICY_V1: &str = "exclude_not_evidence_v1";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DefinitionRef {
    pub definition_id: String,
    pub comparability_version: i64,
    pub digest: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubjectRef {
    pub pack_digest: String,
    pub agent_slot: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CellSpec {
    pub cell_id: String,
    /// Operator-authored display name, never model output.
    pub label: String,
    pub subject: SubjectRef,
    pub inference_profile_id: String,
}

/// Replication safety: `EvalRun` carries no message bodies, only ids, enum wire
/// strings, counts, digests and timestamps; model output, transcripts, prompts
/// and check detail belong to the local-audit `EvalVerdict` collection. The
/// only free-text fields are operator-authored: [`CellSpec::label`] and
/// [`Invalidation::reason`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunOrigin {
    pub definition: DefinitionRef,
    pub split: EvalSplit,
    pub case_ids: Vec<String>,
    pub cells: Vec<CellSpec>,
    pub trials_per_case: u32,
    /// A trial's seed is `seed_base + trial_index`.
    pub seed_base: i64,
    pub deadline_secs: Option<u64>,
    pub concurrency: u32,
    pub denominator_policy: String,
    pub taxonomy_version: String,
    pub max_infra_retries: u32,
    pub check_registry_version: String,
    pub source_commit: String,
    pub source_dirty: bool,
    /// Machine-authored (`"eval"`, `"pilot"` or `"optimization:<job_id>"`),
    /// never operator prose or model output.
    pub purpose: String,
    /// Consecutive infrastructure failures that stop the run.
    #[serde(default = "default_breaker_threshold")]
    pub breaker_threshold: u32,
}

pub fn default_breaker_threshold() -> u32 {
    5
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Invalidation {
    pub at: String,
    pub by: String,
    /// One free-text value an eval run may replicate.
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunRecord {
    pub run_id: String,
    pub owner: String,
    pub evaluator_did: String,
    pub origin: RunOrigin,
    pub created_at: String,
    pub invalidated: Option<Invalidation>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrialIdentity {
    pub trial_id: String,
    pub run_id: String,
    pub cell_id: String,
    pub case_id: String,
    pub trial_index: u32,
    pub attempt: u32,
    pub trial_node_did: String,
    /// With `trial_node_did`, the durable evidence reference.
    pub session_id: String,
    pub seed: i64,
    pub home_hint: Option<String>,
}

/// Every field but the ids is a closed vocabulary, so no provider, tool or model
/// text can reach a replicating row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageCompletion {
    pub stage_id: String,
    pub request_id: Option<String>,
    pub terminal_state: Option<RequestLifecycleState>,
    pub failure_kind: Option<OutcomeKind>,
    /// Required alongside a `Provider` [`Self::failure_kind`]; a candidate
    /// prompt can cause a rejection but not an outage.
    pub provider_reason: Option<ProviderReason>,
}

/// Lets a reader tell a deleted trial home from a mismatched one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Anchor {
    pub terminal_states: Vec<RequestLifecycleState>,
    pub requests: u32,
    pub inference_calls: u32,
}

/// The trial home’s usage. Token totals cover the calls in Lean `Runtime.EvalUsage.homeUsage`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrialUsage {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrialCompletion {
    pub ended_at: String,
    pub stages: Vec<StageCompletion>,
    pub usage: TrialUsage,
    pub anchor: Anchor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_usage: Option<SubjectUsage>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrialRecord {
    pub identity: TrialIdentity,
    pub created_at: String,
    pub completion: Option<TrialCompletion>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct VerdictDraft {
    pub verdict_id: String,
    pub run_id: String,
    pub trial_id: String,
    pub stage_id: String,
    pub check: String,
    pub check_version: String,
    pub tier: EvalTier,
    pub kind: OutcomeKind,
    pub provider_reason: Option<ProviderReason>,
    pub score_bp: Option<u32>,
    pub weight: u32,
    pub raw: Value,
    pub feedback: Option<String>,
    pub regrade_of: Option<String>,
}

pub type VerdictRecord = VerdictDraft;

#[derive(Debug)]
pub struct AlreadyCompleted;
impl std::fmt::Display for AlreadyCompleted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("eval trial completion is write-once and is already set")
    }
}
impl std::error::Error for AlreadyCompleted {}

pub fn already_completed(error: &anyhow::Error) -> bool {
    error.downcast_ref::<AlreadyCompleted>().is_some()
}

#[derive(Debug)]
pub struct AlreadyInvalidated;
impl std::fmt::Display for AlreadyInvalidated {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("eval run invalidation is write-once and is already set")
    }
}
impl std::error::Error for AlreadyInvalidated {}

pub fn already_invalidated(error: &anyhow::Error) -> Option<&AlreadyInvalidated> {
    error.downcast_ref::<AlreadyInvalidated>()
}

#[derive(Debug)]
pub struct FeedbackOffTrain;
impl std::fmt::Display for FeedbackOffTrain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("eval verdict feedback is only permitted on the train split")
    }
}
impl std::error::Error for FeedbackOffTrain {}

pub fn feedback_off_train(error: &anyhow::Error) -> bool {
    error.downcast_ref::<FeedbackOffTrain>().is_some()
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

async fn create(
    access: &ConfigAccess,
    operation: &'static str,
    name: &'static str,
    input: Value,
) -> Result<()> {
    let schema = match name {
        "EvalRun" => gents_protocol::schemas::EVAL_RUN,
        "EvalTrial" => gents_protocol::schemas::EVAL_TRIAL,
        "EvalVerdict" => gents_protocol::schemas::EVAL_VERDICT,
        _ => anyhow::bail!("unsupported evaluation document {name}"),
    };
    let owner = input["owner_node_did"]
        .as_str()
        .context("evaluation record has no Node")?
        .to_owned();
    let variables = json!({ "input": input });
    let mutation = format!(
        "mutation($input: {name}MutationInputArg!) {{ create_{name}(input: $input) {{ _docID }} }}"
    );
    access
        .transact_write(operation, |txn| {
            let (variables, mutation, owner) = (&variables, &mutation, &owner);
            Box::pin(async move {
                let response = txn
                    .execute_client_signed_create(mutation, variables, schema)
                    .await?;
                let doc_id = gents_protocol::graphql::extract_mutation_doc_id(&response, name)?;
                gents_documents::publish_node_child_in_txn(txn, name, &doc_id, owner).await?;
                Ok::<(), anyhow::Error>(())
            })
        })
        .await
        .with_context(|| format!("create_{name}"))
}

async fn rows(
    access: &ConfigAccess,
    operation: &'static str,
    query: String,
    name: &'static str,
) -> Result<Vec<Value>> {
    let response = access
        .transact_readonly(operation, |txn| {
            let query = &query;
            Box::pin(async move { txn.execute(query).await })
        })
        .await?;
    Ok(response["data"][name]
        .as_array()
        .cloned()
        .unwrap_or_default())
}

pub async fn create_run(
    access: &ConfigAccess,
    run_id: &str,
    owner: &str,
    evaluator_did: &str,
    origin: &RunOrigin,
) -> Result<RunRecord> {
    let created_at = now();
    create(
        access,
        "eval.create_run",
        "EvalRun",
        json!({
            "run_id": run_id,
            "owner_node_did": owner,
            "evaluator_did": evaluator_did,
            "origin": serde_json::to_value(origin)?,
            "created_at": created_at,
        }),
    )
    .await?;
    tracing::info!(run_id, owner, purpose = %origin.purpose, "eval run frozen");
    Ok(RunRecord {
        run_id: run_id.into(),
        owner: owner.into(),
        evaluator_did: evaluator_did.into(),
        origin: origin.clone(),
        created_at,
        invalidated: None,
    })
}

pub async fn load_run(
    access: &ConfigAccess,
    owner: &str,
    run_id: &str,
) -> Result<Option<RunRecord>> {
    use gents_protocol::document_query::{fields::eval_run as fields, Filter, Query};
    let query = Query::select(eval_run_selection())
        .filter(Filter::eq(fields::OWNER_NODE_DID, owner))
        .filter(Filter::eq(fields::RUN_ID, run_id))
        .render();
    Ok(run_records(access, "eval.load_run", query)
        .await?
        .into_iter()
        .next())
}

/// Every run `owner` has, in one read and in no particular order.
pub async fn list_runs(access: &ConfigAccess, owner: &str) -> Result<Vec<RunRecord>> {
    use gents_protocol::document_query::{fields::eval_run as fields, Filter, Query};
    let query = Query::select(eval_run_selection())
        .filter(Filter::eq(fields::OWNER_NODE_DID, owner))
        .render();
    run_records(access, "eval.list_runs", query).await
}

fn eval_run_selection(
) -> gents_protocol::document_query::Selection<gents_protocol::document_query::fields::eval_run::Doc>
{
    use gents_protocol::document_query::{fields::eval_run as fields, Selection};
    Selection::new()
        .field(fields::RUN_ID)
        .field(fields::OWNER_NODE_DID)
        .field(fields::EVALUATOR_DID)
        .field(fields::ORIGIN)
        .field(fields::CREATED_AT)
        .field(fields::INVALIDATED)
}

async fn run_records(
    access: &ConfigAccess,
    operation: &'static str,
    query: gents_protocol::document_query::Rendered,
) -> Result<Vec<RunRecord>> {
    let response = access
        .transact_readonly(operation, |txn| {
            let query = &query;
            Box::pin(async move { txn.run(query).await })
        })
        .await?;
    response["data"]["EvalRun"]
        .as_array()
        .into_iter()
        .flatten()
        .map(run_record)
        .collect()
}

fn run_record(row: &Value) -> Result<RunRecord> {
    Ok(RunRecord {
        run_id: row["run_id"].as_str().context("run_id")?.into(),
        owner: row["owner_node_did"]
            .as_str()
            .context("owner_node_did")?
            .into(),
        evaluator_did: row["evaluator_did"]
            .as_str()
            .context("evaluator_did")?
            .into(),
        origin: serde_json::from_value(row["origin"].clone()).context("decoding run origin")?,
        created_at: row["created_at"].as_str().context("created_at")?.into(),
        invalidated: match &row["invalidated"] {
            Value::Null => None,
            value => Some(serde_json::from_value(value.clone()).context("decoding invalidation")?),
        },
    })
}

async fn update_authored_record(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    collection: &str,
    schema: &str,
    doc_id: &str,
    filter: &str,
    variables: &Value,
) -> Result<()> {
    let ids = [doc_id.to_owned()];
    let owners = txn.document_owners(collection, &ids).await?;
    anyhow::ensure!(
        matches!(owners.as_slice(), [row] if row.visible && row.owner.as_ref().is_some_and(|owner| Some(owner.as_str()) == txn.actor_did())),
        "evaluation record unavailable for update"
    );
    let mutation = format!(
        r#"mutation($input: {collection}MutationInputArg!) {{ update_{collection}(filter: {{ _docID: {{ _eq: "{}" }}, {filter} }}, input: $input) {{ _docID }} }}"#,
        escape_graphql_string(doc_id),
    );
    let response = txn
        .execute_client_signed_update(&mutation, variables, schema)
        .await?;
    let rows =
        gents_store::graphql::mutation_documents(&response, &format!("update_{collection}"))?;
    anyhow::ensure!(
        matches!(rows, Some([row]) if row["_docID"].as_str() == Some(doc_id)),
        "evaluation record update was not confirmed"
    );
    Ok(())
}

/// Write-once: read and write share one transaction, so a second invalidation
/// loses to [`AlreadyInvalidated`] and the first `{at, by, reason}` stands.
pub async fn invalidate_run(
    access: &ConfigAccess,
    owner: &str,
    run_id: &str,
    by: &str,
    reason: &str,
) -> Result<()> {
    let filter = format!(
        r#"owner_node_did: {{ _eq: "{owner}" }}, run_id: {{ _eq: "{run_id}" }}"#,
        owner = escape_graphql_string(owner),
        run_id = escape_graphql_string(run_id),
    );
    let variables = json!({
        "input": { "invalidated": { "at": now(), "by": by, "reason": reason } },
    });
    let current_query = {
        use gents_protocol::document_query::{
            fields::eval_run as fields, Filter, Query, Selection,
        };
        Query::select(Selection::doc_id().field(fields::INVALIDATED))
            .filter(Filter::eq(fields::OWNER_NODE_DID, owner))
            .filter(Filter::eq(fields::RUN_ID, run_id))
            .render()
    };
    let run_id_owned = run_id.to_owned();
    access
        .transact_write("eval.invalidate_run", |txn| {
            let (filter, variables, run_id, current_query) =
                (&filter, &variables, &run_id_owned, &current_query);
            Box::pin(async move {
                let current = txn.run(current_query).await?;
                let row = current["data"]["EvalRun"]
                    .as_array()
                    .and_then(|rows| rows.first())
                    .with_context(|| format!("no eval run {run_id:?}"))?;
                if !row["invalidated"].is_null() {
                    return Err(anyhow::Error::new(AlreadyInvalidated));
                }
                let doc_id = row["_docID"]
                    .as_str()
                    .context("eval run has no physical ID")?;
                update_authored_record(
                    txn,
                    "EvalRun",
                    gents_protocol::schemas::EVAL_RUN,
                    doc_id,
                    filter,
                    variables,
                )
                .await
            })
        })
        .await?;
    tracing::warn!(run_id, by, reason, "eval run invalidated");
    Ok(())
}

pub async fn create_trial(
    access: &ConfigAccess,
    owner: &str,
    identity: &TrialIdentity,
) -> Result<()> {
    create(
        access,
        "eval.create_trial",
        "EvalTrial",
        json!({
            "trial_id": identity.trial_id,
            "owner_node_did": owner,
            "run_id": identity.run_id,
            "cell_id": identity.cell_id,
            "case_id": identity.case_id,
            "trial_index": identity.trial_index,
            "attempt": identity.attempt,
            "trial_node_did": identity.trial_node_did,
            "session_id": identity.session_id,
            "seed": identity.seed,
            "home_hint": identity.home_hint,
            "created_at": now(),
        }),
    )
    .await
}

/// Write-once: read and write share one transaction, so a second completion
/// loses to [`AlreadyCompleted`] rather than overwriting a fact.
pub async fn complete_trial(
    access: &ConfigAccess,
    owner: &str,
    trial_id: &str,
    completion: &TrialCompletion,
) -> Result<()> {
    let filter = format!(
        r#"owner_node_did: {{ _eq: "{owner}" }}, trial_id: {{ _eq: "{trial_id}" }}"#,
        owner = escape_graphql_string(owner),
        trial_id = escape_graphql_string(trial_id),
    );
    let variables = json!({ "input": { "completion": serde_json::to_value(completion)? } });
    let current_query = {
        use gents_protocol::document_query::{
            fields::eval_trial as fields, Filter, Query, Selection,
        };
        Query::select(Selection::doc_id().field(fields::COMPLETION))
            .filter(Filter::eq(fields::OWNER_NODE_DID, owner))
            .filter(Filter::eq(fields::TRIAL_ID, trial_id))
            .render()
    };
    let trial_id = trial_id.to_owned();
    access
        .transact_write("eval.complete_trial", |txn| {
            let (filter, variables, trial_id, current_query) =
                (&filter, &variables, &trial_id, &current_query);
            Box::pin(async move {
                let current = txn.run(current_query).await?;
                let row = current["data"]["EvalTrial"]
                    .as_array()
                    .and_then(|rows| rows.first())
                    .with_context(|| format!("no eval trial {trial_id:?}"))?;
                if !row["completion"].is_null() {
                    return Err(anyhow::Error::new(AlreadyCompleted));
                }
                let doc_id = row["_docID"]
                    .as_str()
                    .context("eval trial has no physical ID")?;
                update_authored_record(
                    txn,
                    "EvalTrial",
                    gents_protocol::schemas::EVAL_TRIAL,
                    doc_id,
                    filter,
                    variables,
                )
                .await
            })
        })
        .await
}

pub async fn load_trials(
    access: &ConfigAccess,
    owner: &str,
    run_id: &str,
) -> Result<Vec<TrialRecord>> {
    let found = rows(
        access,
        "eval.load_trials",
        format!(
            r#"{{ EvalTrial(filter: {{ owner_node_did: {{ _eq: "{owner}" }}, run_id: {{ _eq: "{run_id}" }} }}) {{ trial_id run_id cell_id case_id trial_index attempt trial_node_did session_id seed home_hint created_at completion }} }}"#,
            owner = escape_graphql_string(owner),
            run_id = escape_graphql_string(run_id),
        ),
        "EvalTrial",
    )
    .await?;
    found
        .iter()
        .map(|row| {
            let text = |field: &str| row[field].as_str().unwrap_or_default().to_owned();
            Ok(TrialRecord {
                identity: TrialIdentity {
                    trial_id: text("trial_id"),
                    run_id: text("run_id"),
                    cell_id: text("cell_id"),
                    case_id: text("case_id"),
                    trial_index: row["trial_index"].as_u64().unwrap_or_default() as u32,
                    attempt: row["attempt"].as_u64().unwrap_or_default() as u32,
                    trial_node_did: text("trial_node_did"),
                    session_id: text("session_id"),
                    seed: row["seed"].as_i64().unwrap_or_default(),
                    home_hint: row["home_hint"].as_str().map(str::to_owned),
                },
                created_at: text("created_at"),
                completion: match &row["completion"] {
                    Value::Null => None,
                    value => Some(
                        serde_json::from_value(value.clone())
                            .context("decoding trial completion")?,
                    ),
                },
            })
        })
        .collect()
}

/// Append-only. The runner, not the check, enforces that feedback exists only
/// on train.
pub async fn append_verdict(
    access: &ConfigAccess,
    owner: &str,
    split: EvalSplit,
    draft: &VerdictDraft,
) -> Result<()> {
    if draft.feedback.is_some() && split != EvalSplit::Train {
        return Err(anyhow::Error::new(FeedbackOffTrain));
    }
    if let Some(bp) = draft.score_bp {
        anyhow::ensure!(
            bp <= super::scoring::SCORE_BP_MAX,
            "eval verdict {verdict_id:?} scored {bp} basis points, above the maximum {max}",
            verdict_id = draft.verdict_id,
            max = super::scoring::SCORE_BP_MAX,
        );
    }
    let score_bp = match classify(draft.kind, draft.provider_reason) {
        EvidenceClass::NotEvidence | EvidenceClass::Unknown => None,
        _ => draft.score_bp,
    };
    create(
        access,
        "eval.append_verdict",
        "EvalVerdict",
        json!({
            "verdict_id": draft.verdict_id,
            "owner_node_did": owner,
            "run_id": draft.run_id,
            "trial_id": draft.trial_id,
            "stage_id": draft.stage_id,
            "check": draft.check,
            "check_version": draft.check_version,
            "tier": serde_json::to_value(draft.tier)?,
            "outcome_kind": draft.kind.as_str(),
            "provider_reason": draft.provider_reason.map(ProviderReason::as_str),
            "score_bp": score_bp,
            "weight": draft.weight,
            "raw": draft.raw,
            "feedback": draft.feedback,
            "regrade_of": draft.regrade_of,
            "created_at": now(),
        }),
    )
    .await
}

pub async fn load_verdicts(
    access: &ConfigAccess,
    owner: &str,
    run_id: &str,
) -> Result<Vec<VerdictRecord>> {
    let found = rows(
        access,
        "eval.load_verdicts",
        format!(
            r#"{{ EvalVerdict(filter: {{ owner_node_did: {{ _eq: "{owner}" }}, run_id: {{ _eq: "{run_id}" }} }}) {{ verdict_id run_id trial_id stage_id check check_version tier outcome_kind provider_reason score_bp weight raw feedback regrade_of }} }}"#,
            owner = escape_graphql_string(owner),
            run_id = escape_graphql_string(run_id),
        ),
        "EvalVerdict",
    )
    .await?;
    found
        .iter()
        .map(|row| {
            let text = |field: &str| row[field].as_str().unwrap_or_default().to_owned();
            Ok(VerdictRecord {
                verdict_id: text("verdict_id"),
                run_id: text("run_id"),
                trial_id: text("trial_id"),
                stage_id: text("stage_id"),
                check: text("check"),
                check_version: text("check_version"),
                tier: serde_json::from_value(row["tier"].clone())
                    .context("decoding verdict tier")?,
                kind: OutcomeKind::parse(&text("outcome_kind")).context("unknown outcome_kind")?,
                provider_reason: row["provider_reason"]
                    .as_str()
                    .map(|value| {
                        ProviderReason::parse(value)
                            .with_context(|| format!("unknown provider_reason {value:?}"))
                    })
                    .transpose()?,
                score_bp: row["score_bp"].as_u64().map(|bp| bp as u32),
                weight: row["weight"].as_u64().unwrap_or(1) as u32,
                raw: row["raw"].clone(),
                feedback: row["feedback"].as_str().map(str::to_owned),
                regrade_of: row["regrade_of"].as_str().map(str::to_owned),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eval::test_support::{completion, draft, identity, origin, rival_completion};

    #[nuclei::test]
    async fn a_run_round_trips_and_can_only_be_invalidated() {
        let fixture = crate::eval::test_support::HeldEvalFixture::new()
            .await
            .unwrap();
        let access = &fixture.access;
        let owner = fixture.node_did.as_str();
        let run = create_run(
            access,
            "run-1",
            owner,
            fixture.user_did.as_str(),
            &origin(EvalSplit::Validation),
        )
        .await
        .unwrap();
        assert!(run.invalidated.is_none());
        invalidate_run(
            access,
            owner,
            "run-1",
            fixture.user_did.as_str(),
            "grader bug",
        )
        .await
        .unwrap();
        let loaded = load_run(access, owner, "run-1").await.unwrap().unwrap();
        assert_eq!(loaded.origin, run.origin);
        let first = loaded.invalidated.expect("the run is invalidated");
        assert_eq!(first.reason, "grader bug");

        let error = invalidate_run(
            access,
            owner,
            "run-1",
            fixture.other_did.as_str(),
            "second thoughts",
        )
        .await
        .unwrap_err();
        assert!(already_invalidated(&error).is_some(), "{error:#}");
        let again = load_run(access, owner, "run-1").await.unwrap().unwrap();
        assert_eq!(
            again.invalidated.expect("still invalidated"),
            first,
            "the first invalidation is the fact: who, when and why never change"
        );
    }

    #[nuclei::test]
    async fn a_trial_completion_is_written_once() {
        let fixture = crate::eval::test_support::HeldEvalFixture::new()
            .await
            .unwrap();
        let access = &fixture.access;
        let owner = fixture.node_did.as_str();
        create_run(
            access,
            "run-2",
            owner,
            fixture.user_did.as_str(),
            &origin(EvalSplit::Validation),
        )
        .await
        .unwrap();
        create_trial(access, owner, &identity("run-2", "trial-1"))
            .await
            .unwrap();
        let before = load_trials(access, owner, "run-2").await.unwrap();
        assert!(
            before[0].completion.is_none(),
            "a null completion is a fact"
        );
        complete_trial(access, owner, "trial-1", &completion())
            .await
            .unwrap();
        let error = complete_trial(access, owner, "trial-1", &rival_completion())
            .await
            .unwrap_err();
        assert!(already_completed(&error), "{error:#}");
        let after = load_trials(access, owner, "run-2").await.unwrap();
        let stored = after[0].completion.as_ref().expect("the trial completed");
        assert_eq!(stored.usage.output_tokens, None, "missing usage stays null");
        assert_eq!(
            stored,
            &completion(),
            "the losing completion overwrote nothing"
        );
    }

    #[nuclei::test]
    async fn empty_lists_and_absent_values_round_trip() {
        let fixture = crate::eval::test_support::HeldEvalFixture::new()
            .await
            .unwrap();
        let access = &fixture.access;
        let owner = fixture.node_did.as_str();
        let mut sparse = origin(EvalSplit::HeldOut);
        sparse.case_ids = Vec::new();
        sparse.deadline_secs = None;
        create_run(access, "run-3", owner, fixture.user_did.as_str(), &sparse)
            .await
            .unwrap();
        let loaded = load_run(access, owner, "run-3").await.unwrap().unwrap();
        assert_eq!(loaded.origin, sparse);
        assert!(loaded.origin.case_ids.is_empty());
        assert_eq!(loaded.origin.deadline_secs, None);

        let mut bare = identity("run-3", "trial-3");
        bare.home_hint = None;
        create_trial(access, owner, &bare).await.unwrap();
        let nothing_ran = TrialCompletion {
            ended_at: "2026-09-21T00:00:00Z".into(),
            stages: Vec::new(),
            usage: TrialUsage::default(),
            anchor: Anchor {
                terminal_states: Vec::new(),
                requests: 0,
                inference_calls: 0,
            },
            evidence_digest: None,
            subject_usage: None,
        };
        complete_trial(access, owner, "trial-3", &nothing_ran)
            .await
            .unwrap();
        let trials = load_trials(access, owner, "run-3").await.unwrap();
        assert_eq!(trials[0].identity, bare);
        assert_eq!(trials[0].identity.home_hint, None);
        assert_eq!(trials[0].completion.as_ref(), Some(&nothing_ran));
        let stored = trials[0].completion.as_ref().expect("the trial completed");
        assert!(stored.stages.is_empty());
        assert!(stored.anchor.terminal_states.is_empty());
        assert_eq!(stored.usage.input_tokens, None, "no total is not zero");
        assert_eq!(stored.usage.output_tokens, None, "no total is not zero");
    }

    #[test]
    fn breaker_threshold_defaults_to_five_when_absent() {
        let mut value = serde_json::to_value(origin(EvalSplit::Validation)).unwrap();
        assert_eq!(value["breaker_threshold"], 5);
        value.as_object_mut().unwrap().remove("breaker_threshold");
        let parsed: RunOrigin = serde_json::from_value(value).unwrap();
        assert_eq!(parsed.breaker_threshold, 5);
        assert_eq!(default_breaker_threshold(), 5);
    }

    #[nuclei::test]
    async fn an_evidence_digest_round_trips_and_is_omitted_when_absent() {
        let bare = serde_json::to_value(completion()).unwrap();
        assert!(bare.get("evidence_digest").is_none(), "None is omitted");
        let parsed: TrialCompletion = serde_json::from_value(bare).unwrap();
        assert_eq!(parsed.evidence_digest, None);

        let fixture = crate::eval::test_support::HeldEvalFixture::new()
            .await
            .unwrap();
        let access = &fixture.access;
        let owner = fixture.node_did.as_str();
        create_run(
            access,
            "run-9",
            owner,
            fixture.user_did.as_str(),
            &origin(EvalSplit::Validation),
        )
        .await
        .unwrap();
        create_trial(access, owner, &identity("run-9", "trial-9"))
            .await
            .unwrap();
        let mut digested = completion();
        digested.evidence_digest = Some("sha256:evidence".into());
        complete_trial(access, owner, "trial-9", &digested)
            .await
            .unwrap();
        let trials = load_trials(access, owner, "run-9").await.unwrap();
        assert_eq!(trials[0].completion.as_ref(), Some(&digested));
    }

    #[nuclei::test]
    async fn feedback_is_refused_off_the_train_split() {
        let fixture = crate::eval::test_support::HeldEvalFixture::new()
            .await
            .unwrap();
        let access = &fixture.access;
        let owner = fixture.node_did.as_str();
        let error = append_verdict(
            access,
            owner,
            EvalSplit::Validation,
            &draft("r", "t", "v1", Some("hint")),
        )
        .await
        .unwrap_err();
        assert!(feedback_off_train(&error), "{error:#}");
        append_verdict(
            access,
            owner,
            EvalSplit::Train,
            &draft("r", "t", "v2", Some("hint")),
        )
        .await
        .unwrap();
        append_verdict(
            access,
            owner,
            EvalSplit::Validation,
            &draft("r", "t", "v3", None),
        )
        .await
        .unwrap();
        let verdicts = load_verdicts(access, owner, "r").await.unwrap();
        assert_eq!(verdicts.len(), 2);
    }

    #[nuclei::test]
    async fn stored_verdicts_match_the_lean_model() {
        let fixture = crate::eval::test_support::HeldEvalFixture::new()
            .await
            .unwrap();
        let access = &fixture.access;
        let owner = fixture.node_did.as_str();
        let cases = gents_lean_vocab::families::eval_stored_verdict::cases::<
            OutcomeKind,
            ProviderReason,
            String,
        >();
        for (index, case) in cases.iter().enumerate() {
            let run_id = format!("stored-{index}");
            let mut verdict = draft(&run_id, "t", &format!("v-{index}"), None);
            verdict.kind = case.input.kind;
            verdict.provider_reason = case.input.provider_reason;
            verdict.score_bp = case.input.score.map(|score| u32::try_from(score).unwrap());
            append_verdict(access, owner, EvalSplit::Validation, &verdict)
                .await
                .unwrap();
            let verdicts = load_verdicts(access, owner, &run_id).await.unwrap();
            let [stored] = verdicts.as_slice() else {
                panic!(
                    "{run_id}: expected one stored verdict, found {}",
                    verdicts.len()
                );
            };
            let reason = match (case.input.provider_reason, stored.provider_reason) {
                (None, None) => "absent".to_owned(),
                (Some(given), Some(recorded)) if given == recorded => "recorded".to_owned(),
                _ => "altered".to_owned(),
            };
            case.check(
                gents_lean_vocab::families::eval_stored_verdict::StoredVerdictOutput {
                    score: stored.score_bp.map(u64::from),
                    reason,
                },
            );
        }
    }

    #[nuclei::test]
    async fn a_score_above_the_maximum_is_refused_and_writes_nothing() {
        let fixture = crate::eval::test_support::HeldEvalFixture::new()
            .await
            .unwrap();
        let access = &fixture.access;
        let owner = fixture.node_did.as_str();
        let mut impossible = draft("r3", "t", "v1", None);
        impossible.score_bp = Some(10_001);
        let error = append_verdict(access, owner, EvalSplit::Validation, &impossible)
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("10001"),
            "the error names the offending score: {error:#}"
        );
        assert!(
            load_verdicts(access, owner, "r3").await.unwrap().is_empty(),
            "a refused verdict writes nothing"
        );
        impossible.score_bp = Some(crate::eval::SCORE_BP_MAX);
        append_verdict(access, owner, EvalSplit::Validation, &impossible)
            .await
            .expect("a perfect score is still allowed");
    }

    #[nuclei::test]
    async fn an_unknown_persisted_provider_reason_fails_the_read() {
        let fixture = crate::eval::test_support::HeldEvalFixture::new()
            .await
            .unwrap();
        let access = &fixture.access;
        let owner = fixture.node_did.as_str();
        create(
            access,
            "eval.test_unknown_reason",
            "EvalVerdict",
            serde_json::json!({
                "verdict_id": "v-bogus",
                "owner_node_did": owner,
                "run_id": "r4",
                "trial_id": "t",
                "stage_id": "check",
                "check": "tool_called",
                "check_version": "1",
                "tier": "acceptance",
                "outcome_kind": "provider",
                "provider_reason": "bogus",
                "score_bp": null,
                "weight": 1,
                "raw": {},
                "created_at": "2026-09-21T00:00:00Z",
            }),
        )
        .await
        .unwrap();
        let error = load_verdicts(access, owner, "r4").await.unwrap_err();
        let rendered = format!("{error:#}");
        assert!(
            rendered.contains("unknown provider_reason") && rendered.contains("bogus"),
            "{rendered}"
        );
    }
}
