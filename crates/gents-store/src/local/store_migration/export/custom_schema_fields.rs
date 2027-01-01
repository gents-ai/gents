use schema::{CType, FieldDescription, FieldKind, ScalarArrayKind, ScalarKind};
use serde_json::Value;

use crate::graphql::escape_graphql_string;
use crate::local::store_migration::{Result, StoreMigrationError};

fn custom_err(collection: &str, reason: impl Into<String>) -> StoreMigrationError {
    StoreMigrationError::CustomCollection {
        collection: collection.to_owned(),
        reason: reason.into(),
    }
}

pub(super) fn render_crdt_directive(
    collection: &str,
    field: &FieldDescription,
    out: &mut String,
) -> Result<()> {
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
    Ok(())
}

pub(super) fn render_default_literal(
    collection: &str,
    field: &str,
    value: &Value,
) -> Result<String> {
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

pub(super) fn render_scalar_field_kind(
    collection: &str,
    field: &str,
    kind: &FieldKind,
) -> Result<String> {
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
