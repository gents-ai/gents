//! Typed filters for the agent memory collections, so every value travels as a
//! GraphQL variable and a field can only be compared with its declared kind.

use gents_protocol::document_query::{kind, Field, Filter};

pub(super) const PROBLEM_FIELDS: &str = "problem_key name carried_from created_at";
pub(super) const ATTEMPT_FIELDS: &str =
    "attempt_key problem_key predicted accepted provenance carried_from created_at";
pub(super) const OUTCOME_FIELDS: &str =
    "outcome_key attempt_key fixed missed passed total provenance carried_from created_at";
pub(super) const ALIAS_FIELDS: &str = "from_problem_key to_problem_key";

pub(super) fn scoped<C>(
    agent: Field<C, kind::Str>,
    doc: Field<C, kind::Str>,
    agent_did: &str,
    agent_doc_id: &str,
) -> Filter<C> {
    Filter::all([Filter::eq(agent, agent_did), Filter::eq(doc, agent_doc_id)])
}

pub(super) fn keyed<C>(key: Field<C, kind::Str>, value: &str) -> Filter<C> {
    Filter::eq(key, value)
}
