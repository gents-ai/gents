use std::collections::BTreeMap;

use gents_protocol::schemas::{BuiltInPolicy, HomePolicyIds};
use schema::{
    CollectionVersion, FieldDescription, FullTextIndexDescription, IndexDescription, IndexKind,
    VectorIndexDescription,
};

use super::custom_schema_fields::{
    render_crdt_directive, render_default_literal, render_scalar_field_kind,
};
use super::custom_schema_lookup::{
    default_relation_name, partner_fk_field, partner_relation_field, SchemaLookup,
};
use super::custom_schema_vector::render_vector_index_directive;
use crate::graphql::escape_graphql_string;
use crate::local::store_migration::{Result, StoreMigrationError};

fn custom_err(collection: &str, reason: impl Into<String>) -> StoreMigrationError {
    StoreMigrationError::CustomCollection {
        collection: collection.to_owned(),
        reason: reason.into(),
    }
}

pub(crate) fn collection_version_to_sdl(
    cv: &CollectionVersion,
    source_policy_ids: &BTreeMap<String, String>,
    target_ids: &HomePolicyIds,
    custom_policy_ids: &BTreeMap<String, String>,
    lookup: &SchemaLookup,
) -> Result<String> {
    reject_unsupported_collection_features(cv)?;

    let mut fulltext_by_field: BTreeMap<&str, &FullTextIndexDescription> = BTreeMap::new();
    for ft in &cv.fulltext_indexes {
        if !cv.fields.iter().any(|f| f.name == ft.field_name) {
            return Err(custom_err(
                &cv.name,
                format!("fulltext index references unknown field {}", ft.field_name),
            ));
        }
        fulltext_by_field.insert(ft.field_name.as_str(), ft);
    }

    let mut vector_by_field: BTreeMap<&str, Vec<(&IndexDescription, &VectorIndexDescription)>> =
        BTreeMap::new();
    for index in &cv.indexes {
        if let Some(IndexKind::Vector(vec_desc)) = &index.kind {
            if index.fields.len() != 1 {
                return Err(custom_err(
                    &cv.name,
                    format!(
                        "vector index {} must reference exactly one field (found {})",
                        index.name,
                        index.fields.len()
                    ),
                ));
            }
            let field_name = index.fields[0].name.as_str();
            if !cv.fields.iter().any(|f| f.name == field_name) {
                return Err(custom_err(
                    &cv.name,
                    format!(
                        "vector index {} references unknown field {field_name}",
                        index.name
                    ),
                ));
            }
            vector_by_field
                .entry(field_name)
                .or_default()
                .push((index, vec_desc));
        }
    }

    let mut header = format!("type {}", cv.name);
    if let Some(policy) = cv.policy.as_ref() {
        let mapped_id = remap_policy_id(
            &cv.name,
            &policy.id,
            source_policy_ids,
            target_ids,
            custom_policy_ids,
        )?;
        header.push_str(&format!(
            " @policy(id: \"{}\", resource: \"{}\")",
            escape_graphql_string(&mapped_id),
            escape_graphql_string(&policy.resource_name)
        ));
    }
    if cv.is_branchable {
        header.push_str(" @branchable");
    }
    if let Some(max_depth) = cv.retention_max_depth {
        header.push_str(&format!(" @retention(maxDepth: {max_depth})"));
    }
    for index in &cv.indexes {
        render_index_directive(&cv.name, index, &fulltext_by_field, &mut header)?;
    }
    header.push_str(" {\n");
    for field in &cv.fields {
        if field.name == "_docID" || field.name == "_version" {
            continue;
        }
        if partner_relation_field(cv, field).is_some() {
            continue;
        }
        render_field_line(
            cv,
            field,
            lookup,
            fulltext_by_field.get(field.name.as_str()).copied(),
            vector_by_field
                .get(field.name.as_str())
                .map(Vec::as_slice)
                .unwrap_or(&[]),
            &mut header,
        )?;
    }
    header.push('}');
    Ok(header)
}

fn reject_unsupported_collection_features(cv: &CollectionVersion) -> Result<()> {
    if cv.query.is_some() {
        return Err(custom_err(
            &cv.name,
            "custom schema views are not supported by staged migration",
        ));
    }
    if cv.is_embedded_only {
        return Err(custom_err(
            &cv.name,
            "embedded-only custom collections are not supported by staged migration",
        ));
    }
    if cv.downsample_interval.is_some()
        || cv.downsample_time_field.is_some()
        || cv.downsample_retention.is_some()
        || cv.downsample_source.is_some()
    {
        return Err(custom_err(
            &cv.name,
            "downsampled custom collections are not supported by staged migration",
        ));
    }
    if !cv.encrypted_indexes.is_empty() {
        return Err(custom_err(
            &cv.name,
            "encrypted indexes on custom collections are not supported by staged migration",
        ));
    }
    if !cv.vector_embeddings.is_empty() {
        return Err(custom_err(
            &cv.name,
            "vector embeddings on custom collections are not supported by staged migration",
        ));
    }
    if !cv.chunked_fields.is_empty() || cv.chunk_of.is_some() {
        return Err(custom_err(
            &cv.name,
            "chunked fields on custom collections are not supported by staged migration",
        ));
    }
    if cv.governance_root.is_some() {
        return Err(custom_err(
            &cv.name,
            "governed custom collections are not supported by staged migration",
        ));
    }
    Ok(())
}

fn render_index_directive(
    collection: &str,
    index: &IndexDescription,
    fulltext_by_field: &BTreeMap<&str, &FullTextIndexDescription>,
    header: &mut String,
) -> Result<()> {
    if index.auto_generated || index.fields.is_empty() {
        return Ok(());
    }
    match &index.kind {
        None | Some(IndexKind::Ordered(_)) => {}
        Some(IndexKind::FullText(ft)) => {
            if fulltext_by_field.contains_key(ft.field_name.as_str()) {
                return Ok(());
            }
            return Err(custom_err(
                collection,
                format!(
                    "unmatched fulltext index {} on {}",
                    index.name, ft.field_name
                ),
            ));
        }
        Some(IndexKind::Vector(_)) => return Ok(()),
    }
    let fields = index
        .fields
        .iter()
        .map(|f| {
            let dir = if f.descending { "DESC" } else { "ASC" };
            format!(
                "{{field: \"{}\", direction: {dir}}}",
                escape_graphql_string(&f.name)
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    header.push_str(" @index(");
    if !index.name.is_empty() {
        header.push_str(&format!(
            "name: \"{}\", ",
            escape_graphql_string(&index.name)
        ));
    }
    header.push_str(&format!("fields: [{fields}]"));
    if index.resolved_unique() {
        header.push_str(", unique: true");
    }
    header.push(')');
    Ok(())
}

fn render_field_line(
    cv: &CollectionVersion,
    field: &FieldDescription,
    lookup: &SchemaLookup,
    fulltext: Option<&FullTextIndexDescription>,
    vector_indexes: &[(&IndexDescription, &VectorIndexDescription)],
    out: &mut String,
) -> Result<()> {
    let collection = &cv.name;
    if field.pieces.is_some() {
        return Err(custom_err(
            collection,
            format!("field {} uses unsupported @pieces settings", field.name),
        ));
    }
    if field.size > 0 {
        return Err(custom_err(
            collection,
            format!(
                "field {} uses unsupported array size constraint {}",
                field.name, field.size
            ),
        ));
    }
    if field.kind.is_relation() {
        return render_relation_field_line(cv, field, lookup, out);
    }
    if field.policy_relation.is_some() || field.relation_name.is_some() {
        return Err(custom_err(
            collection,
            format!(
                "field {} uses unsupported orphan relation/policy binding",
                field.name
            ),
        ));
    }
    let gql_type = render_scalar_field_kind(collection, &field.name, &field.kind)?;
    out.push_str(&format!("    {}: {gql_type}", field.name));
    if let Some(default_val) = field.default_value.as_ref() {
        let lit = render_default_literal(collection, &field.name, default_val)?;
        out.push_str(&format!(" @default(value: {lit})"));
    }
    if field.immutable {
        out.push_str(" @immutable");
    }
    if let Some(ft) = fulltext {
        out.push_str(&format!(
            " @fulltext(language: \"{}\", k1: {}, b: {})",
            escape_graphql_string(&ft.language),
            ft.k1,
            ft.b
        ));
    }
    for (idx, vec_desc) in vector_indexes {
        out.push_str(&render_vector_index_directive(collection, idx, vec_desc)?);
    }
    render_crdt_directive(collection, field, out)?;
    out.push('\n');
    Ok(())
}

fn render_relation_field_line(
    cv: &CollectionVersion,
    field: &FieldDescription,
    lookup: &SchemaLookup,
    out: &mut String,
) -> Result<()> {
    let target = lookup
        .resolve_relation_target(cv, &field.kind)
        .ok_or_else(|| {
            custom_err(
                &cv.name,
                format!(
                    "relation field {} references unknown collection ({:?})",
                    field.name, field.kind
                ),
            )
        })?;
    let gql_type = if field.kind.is_array() {
        format!("[{target}]")
    } else {
        target.to_owned()
    };
    out.push_str(&format!("    {}: {gql_type}", field.name));
    if let Some(rel_name) = field.relation_name.as_deref() {
        if rel_name != default_relation_name(&cv.name, target) {
            out.push_str(&format!(
                " @relation(name: \"{}\")",
                escape_graphql_string(rel_name)
            ));
        }
    }
    if field.is_primary && !field.kind.is_array() {
        out.push_str(" @primary");
    }
    let partner_fk = partner_fk_field(cv, field);
    if field.immutable || partner_fk.is_some_and(|fk| fk.immutable) {
        out.push_str(" @immutable");
    }
    let policy_rel = field
        .policy_relation
        .as_deref()
        .or_else(|| partner_fk.and_then(|fk| fk.policy_relation.as_deref()));
    if let Some(policy_rel) = policy_rel {
        out.push_str(&format!(
            " @policy(relation: \"{}\")",
            escape_graphql_string(policy_rel)
        ));
    }
    out.push('\n');
    Ok(())
}

fn remap_policy_id(
    collection: &str,
    source_id: &str,
    source_policy_ids: &BTreeMap<String, String>,
    target_ids: &HomePolicyIds,
    custom_policy_ids: &BTreeMap<String, String>,
) -> Result<String> {
    for (key, builtin) in [
        ("household", BuiltInPolicy::Household),
        ("client_journal", BuiltInPolicy::ClientJournal),
        ("tool_file_change", BuiltInPolicy::ToolFileChange),
    ] {
        let target_id = target_ids.id(builtin);
        if source_id == target_id
            || source_policy_ids
                .get(key)
                .is_some_and(|known| known == source_id)
        {
            return Ok(target_id.to_owned());
        }
    }
    if let Some(mapped) = custom_policy_ids.get(source_id) {
        return Ok(mapped.clone());
    }
    Err(custom_err(
        collection,
        format!("policy id {source_id} does not map to a target built-in or custom policy"),
    ))
}
