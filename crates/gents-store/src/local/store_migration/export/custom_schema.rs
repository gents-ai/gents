use std::collections::BTreeMap;

use gents_protocol::schemas::{BuiltInPolicy, HomePolicyIds};
use schema::{
    CType, CollectionVersion, FieldDescription, FieldKind, FullTextIndexDescription,
    IndexDescription, IndexKind, ScalarArrayKind, ScalarKind,
};
use serde_json::Value;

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
        render_field_line(
            &cv.name,
            field,
            fulltext_by_field.get(field.name.as_str()).copied(),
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
    if cv.governance_root.is_some() || cv.collection_set.is_some() {
        return Err(custom_err(
            &cv.name,
            "governed or circular-relation custom collections are not supported by staged migration",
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
        Some(IndexKind::Vector(_)) => {
            return Err(custom_err(
                collection,
                format!(
                    "vector index {} is not supported by staged migration",
                    index.name
                ),
            ));
        }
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
    if index.unique {
        header.push_str(", unique: true");
    }
    header.push(')');
    Ok(())
}

fn render_field_line(
    collection: &str,
    field: &FieldDescription,
    fulltext: Option<&FullTextIndexDescription>,
    out: &mut String,
) -> Result<()> {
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
    if field.policy_relation.is_some() || field.relation_name.is_some() {
        return Err(custom_err(
            collection,
            format!(
                "field {} uses unsupported relation/policy binding",
                field.name
            ),
        ));
    }
    let gql_type = render_field_kind(collection, &field.name, &field.kind)?;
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
    match &field.crdt_type {
        CType::None | CType::LwwRegister | CType::Object | CType::Composite => {}
        CType::PnCounter => out.push_str(" @crdt(type: pncounter)"),
        CType::PCounter => out.push_str(" @crdt(type: pcounter)"),
        CType::Text => out.push_str(" @crdt(type: text)"),
        CType::Json => out.push_str(" @crdt(type: json)"),
        CType::Custom(name) => {
            out.push_str(&format!(
                " @crdt(custom: \"{}\")",
                escape_graphql_string(name.as_str())
            ));
        }
        other => {
            return Err(custom_err(
                collection,
                format!("unsupported CRDT type {other:?} on field {}", field.name),
            ));
        }
    }
    out.push('\n');
    Ok(())
}

fn render_default_literal(collection: &str, field: &str, value: &Value) -> Result<String> {
    match value {
        Value::Bool(b) => Ok(b.to_string()),
        Value::Number(n) => Ok(n.to_string()),
        Value::String(s) => Ok(format!("\"{}\"", escape_graphql_string(s))),
        other => Err(custom_err(
            collection,
            format!("unsupported @default value {other} on field {field}"),
        )),
    }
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

fn render_field_kind(collection: &str, field: &str, kind: &FieldKind) -> Result<String> {
    match kind {
        FieldKind::Scalar(scalar) => render_scalar(*scalar).ok_or_else(|| {
            custom_err(
                collection,
                format!("unsupported scalar field {field} ({scalar:?})"),
            )
        }),
        FieldKind::ScalarArray(arr) => render_scalar_array(collection, field, *arr),
        other => Err(custom_err(
            collection,
            format!("unsupported non-scalar field {field} ({other:?})"),
        )),
    }
}

fn render_scalar(kind: ScalarKind) -> Option<String> {
    let s = match kind {
        ScalarKind::DocID => "ID",
        ScalarKind::NillableBool => "Boolean",
        ScalarKind::NillableInt => "Int",
        ScalarKind::NillableFloat64 => "Float64",
        ScalarKind::NillableFloat32 => "Float32",
        ScalarKind::NillableDateTime => "DateTime",
        ScalarKind::NillableString => "String",
        ScalarKind::NillableBlob => "Blob",
        ScalarKind::NillableJson => "JSON",
        ScalarKind::Bool => "Boolean!",
        ScalarKind::Int => "Int!",
        ScalarKind::Float64 => "Float64!",
        ScalarKind::Float32 => "Float32!",
        ScalarKind::String => "String!",
        ScalarKind::DateTime => "DateTime!",
        ScalarKind::Blob => "Blob!",
        ScalarKind::Json => "JSON!",
        _ => return None,
    };
    Some(s.to_owned())
}

fn render_scalar_array(collection: &str, field: &str, kind: ScalarArrayKind) -> Result<String> {
    let inner = match kind.element_kind() {
        ScalarKind::Bool | ScalarKind::NillableBool => "Boolean",
        ScalarKind::Int | ScalarKind::NillableInt => "Int",
        ScalarKind::Float64 | ScalarKind::NillableFloat64 => "Float64",
        ScalarKind::Float32 | ScalarKind::NillableFloat32 => "Float32",
        ScalarKind::DateTime | ScalarKind::NillableDateTime => "DateTime",
        ScalarKind::String | ScalarKind::NillableString => "String",
        ScalarKind::Blob | ScalarKind::NillableBlob => "Blob",
        other => {
            return Err(custom_err(
                collection,
                format!("unsupported scalar array element kind {other:?} on field {field}"),
            ));
        }
    };
    Ok(if kind.has_nillable_elements() {
        format!("[{inner}]")
    } else {
        format!("[{inner}!]")
    })
}
