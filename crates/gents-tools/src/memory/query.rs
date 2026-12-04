//! Typed filters for the agent memory collections, so every value travels as a
//! GraphQL variable and a field can only be compared with its declared kind.

use gents_protocol::document_query::{kind, Field, Filter};

pub(super) const PROBLEM_FIELDS: &str = "problem_key name carried_from created_at";

pub(super) fn scoped<C>(
    agent: Field<C, kind::Str>,
    doc: Field<C, kind::DocId>,
    agent_did: &str,
    agent_doc_id: &str,
) -> Filter<C> {
    Filter::all([Filter::eq(agent, agent_did), Filter::eq(doc, agent_doc_id)])
}

pub(super) fn keyed<C>(key: Field<C, kind::Str>, value: &str) -> Filter<C> {
    Filter::eq(key, value)
}
