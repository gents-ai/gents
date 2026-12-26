use std::collections::BTreeMap;

use anyhow::{bail, ensure, Context, Result};
use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::{json, Value};

use super::CollectionScope;
use gents_store::config_client::ConfigRead;

#[derive(Clone, Deserialize)]
struct TypeRef {
    kind: String,
    name: Option<String>,
    #[serde(rename = "ofType")]
    of_type: Option<Box<TypeRef>>,
}

#[derive(Clone, Deserialize)]
struct InputField {
    name: String,
    #[serde(rename = "type")]
    type_ref: TypeRef,
}

/// A condition on a relationship reads the related collection, which the
/// call's grant must admit (Lean `ToolPolicy.QuerySelection.crossable`).
pub async fn validate_filter(
    access: &dyn ConfigRead,
    collection: &str,
    filter: &Value,
    scope: &CollectionScope,
) -> Result<()> {
    if filter.is_null() {
        return Ok(());
    }
    let conditions = filter
        .as_object()
        .context("filter must be a JSON object")?
        .clone();
    ::query::mapper::Filter::from_conditions(conditions).validate_depth()?;
    let root = TypeRef {
        kind: "INPUT_OBJECT".into(),
        name: Some(format!("{collection}FilterArg")),
        of_type: None,
    };
    validate_value(access, &root, filter, scope, "", &mut BTreeMap::new())
        .await
        .with_context(|| {
            format!(
                "invalid filter for {collection}; call db with {{\"argv\":[\"help\",\"query\",\"find\"]}} for filter syntax"
            )
        })
}

fn json_value_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(n) if n.is_i64() || n.is_u64() => "integer",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn validate_value<'a>(
    access: &'a dyn ConfigRead,
    ty: &'a TypeRef,
    value: &'a Value,
    scope: &'a CollectionScope,
    field_path: &'a str,
    cache: &'a mut BTreeMap<String, Vec<InputField>>,
) -> BoxFuture<'a, Result<()>> {
    Box::pin(async move {
        if ty.kind == "NON_NULL" {
            ensure!(
                !value.is_null(),
                "filter contains null for a non-null native input"
            );
            return validate_value(
                access,
                ty.of_type
                    .as_deref()
                    .context("native non-null type lacks its inner type")?,
                value,
                scope,
                field_path,
                cache,
            )
            .await;
        }
        if value.is_null() {
            return Ok(());
        }
        if ty.kind == "LIST" {
            let inner = ty
                .of_type
                .as_deref()
                .context("native list type lacks its element type")?;
            if let Some(values) = value.as_array() {
                for item in values {
                    validate_value(access, inner, item, scope, field_path, cache).await?;
                }
            } else {
                validate_value(access, inner, value, scope, field_path, cache).await?;
            }
            return Ok(());
        }
        let name = ty
            .name
            .as_deref()
            .context("native input type lacks its name")?;
        if ty.kind == "SCALAR" {
            let kind: ::schema::FieldKind = serde_json::from_value(json!(name))?;
            if !kind.accepts_filter_value(value) {
                let got = json_value_type(value);
                if field_path.is_empty() {
                    bail!("filter operand for native {name} has the wrong value type (got {got})");
                }
                bail!(
                    "filter operand for field {field_path:?} (native {name}) has the wrong value type (got {got})"
                );
            }
            return Ok(());
        }
        ensure!(
            ty.kind == "INPUT_OBJECT",
            "unsupported native filter input kind {}",
            ty.kind
        );
        if !cache.contains_key(name) {
            let query = format!("{{ __type(name: \"{}\") {{ inputFields {{ name type {{ kind name ofType {{ kind name ofType {{ kind name ofType {{ kind name }} }} }} }} }} }} }}", gents_store::graphql::escape_graphql_string(name));
            let response = access.execute_read(&query).await?;
            let fields: Vec<InputField> =
                serde_json::from_value(response["data"]["__type"]["inputFields"].clone())
                    .with_context(|| format!("native filter definition {name} is unavailable"))?;
            cache.insert(name.to_owned(), fields);
        }
        let fields = cache[name].clone();
        if let Some(equality) = fields.iter().find(|field| field.name == "_eq") {
            let literal = !value.is_object()
                || (equality.type_ref.name.as_deref() == Some("JSON")
                    && value
                        .as_object()
                        .is_some_and(|object| object.keys().all(|key| !key.starts_with('_'))));
            if literal {
                return validate_value(access, &equality.type_ref, value, scope, field_path, cache)
                    .await;
            }
        }
        let object = value
            .as_object()
            .context("filter condition must be an object")?;
        if !fields.iter().any(|field| field.name == "_eq") {
            if let Some(collection) = name.strip_suffix("FilterArg") {
                scope.ensure_allowed(collection)?;
            }
        }
        for (key, operand) in object {
            let canonical = ::query::mapper::FilterOp::parse(key)
                .map(|op| op.as_str())
                .unwrap_or(key);
            let Some(field) = fields.iter().find(|field| field.name == canonical) else {
                let available = fields
                    .iter()
                    .filter(|field| {
                        name.strip_suffix("FilterArg").is_none_or(|collection| {
                            !super::query::is_restricted_field(collection, &field.name)
                        })
                    })
                    .map(|field| field.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                bail!("unknown filter field/operator {key:?} in {name}; available: [{available}]");
            };
            if let Some(collection) = name.strip_suffix("FilterArg") {
                ensure!(
                    !super::query::is_restricted_field(collection, key),
                    "filtering on restricted credential field {collection}.{key} is not allowed"
                );
            }
            let next_path = if ::query::mapper::FilterOp::parse(key).is_some() {
                field_path.to_owned()
            } else if field_path.is_empty() {
                key.clone()
            } else {
                format!("{field_path}.{key}")
            };
            validate_value(access, &field.type_ref, operand, scope, &next_path, cache).await?;
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use gents_store::config_client::ConfigAccess;

    #[nuclei::test]
    async fn native_input_shapes_preserve_compounds_relationships_literals_and_aliases() {
        let node = Arc::new(defra_node::Node::builder().build().await.unwrap());
        node.add_collection("type FilterAuthor { name: String } type FilterBook { title: String score: Int tags: [String] payload: JSON author: FilterAuthor }").await.unwrap();
        let access = ConfigAccess::local(node.clone());
        for filter in [
            json!({"_and":[{"score":{"_geq":0}},{"author":{"name":{"_eq":"Ada"}}}]}),
            json!({"_or":[{"title":{"_like":"A%"}},{"title":{"_neq":"B"}}]}),
            json!({"score":{"_ge":0,"_le":10}}),
            json!({"title":"A"}),
            json!({"payload":{"_eq":{"nested":[]}}}),
            json!({"tags":{"_any":{"_like":"A%"}}}),
        ] {
            validate_filter(&access, "FilterBook", &filter, &CollectionScope::all())
                .await
                .unwrap_or_else(|error| panic!("valid native filter {filter}: {error:#}"));
        }
        for filter in [
            json!({"and":[{"eq":{"title":"A"}}]}),
            json!({"title":{"_typo":"A"}}),
            json!({"score":{"_eq":"A"}}),
            json!({"author":{"wrong_field":{"_eq":"Ada"}}}),
        ] {
            assert!(
                validate_filter(&access, "FilterBook", &filter, &CollectionScope::all())
                    .await
                    .is_err(),
                "invalid filter was accepted: {filter}"
            );
        }
        let wrong_type = format!(
            "{:#}",
            validate_filter(
                &access,
                "FilterBook",
                &json!({"score":{"_eq":"A"}}),
                &CollectionScope::all(),
            )
            .await
            .unwrap_err()
        );
        assert!(
            wrong_type.contains(r#"field "score""#)
                && wrong_type.contains("got string")
                && wrong_type.contains(r#"{"argv":["help","query","find"]}"#),
            "{wrong_type}"
        );
        let nested_wrong_type = format!(
            "{:#}",
            validate_filter(
                &access,
                "FilterBook",
                &json!({"author":{"name":{"_eq":42}}}),
                &CollectionScope::all(),
            )
            .await
            .unwrap_err()
        );
        assert!(
            nested_wrong_type.contains(r#"field "author.name""#)
                && nested_wrong_type.contains("got integer"),
            "{nested_wrong_type}"
        );
        let doc_id_wrong_type = format!(
            "{:#}",
            validate_filter(
                &access,
                "FilterBook",
                &json!({"_docID":{"_eq":123}}),
                &CollectionScope::all(),
            )
            .await
            .unwrap_err()
        );
        assert!(
            doc_id_wrong_type.contains(r#"field "_docID""#)
                && doc_id_wrong_type.contains("got integer"),
            "{doc_id_wrong_type}"
        );
        let nested_doc_id_wrong_type = format!(
            "{:#}",
            validate_filter(
                &access,
                "FilterBook",
                &json!({"author":{"_docID":{"_eq":123}}}),
                &CollectionScope::all(),
            )
            .await
            .unwrap_err()
        );
        assert!(
            nested_doc_id_wrong_type.contains(r#"field "author._docID""#)
                && nested_doc_id_wrong_type.contains("got integer"),
            "{nested_doc_id_wrong_type}"
        );
        node.add_collection("type OAuthCredential { credential_id: String access_token: String refresh_token: String id_token: String }").await.unwrap();
        let error = validate_filter(
            &access,
            "OAuthCredential",
            &json!({"unknown_field":"x"}),
            &CollectionScope::all(),
        )
        .await
        .unwrap_err();
        let diagnostic = format!("{error:#}");
        assert!(diagnostic.contains("credential_id"));
        for field in ["access_token", "refresh_token", "id_token"] {
            assert!(!diagnostic.contains(field), "{diagnostic}");
        }
        node.shutdown().await.expect("shut down test node");
    }

    #[nuclei::test]
    async fn malformed_count_filter_is_refused_before_a_plausible_native_zero() {
        // Scoped to this test's thread: a global default would race the test
        // binary's own scoped event capture.
        let _subscriber = tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .with_env_filter("gents::tools::builtin::defra_query::native_filter=info")
                .with_test_writer()
                .finish(),
        );
        let node = Arc::new(defra_node::Node::builder().build().await.unwrap());
        node.add_collection("type CountFilterProbe { name: String score: Int }")
            .await
            .unwrap();
        ConfigAccess::write_local(&node,"seed_count_filter_probe","mutation { add_CountFilterProbe(input:[{name:\"ready\",score:0},{name:\"ready\",score:1}]){_docID} }").await.unwrap();
        let access = ConfigAccess::local(node.clone());
        let native = access
            .execute("{ COUNT(CountFilterProbe:{filter:{and:[{eq:{name:\"ready\"}}]}}) }")
            .await;
        tracing::info!(native_response=?native, "native COUNT malformed-filter reproduction");
        let args: super::super::QueryParams = serde_json::from_value(json!({"argv":["count"],"collection":"CountFilterProbe","options":{"filter":{"and":[{"eq":{"name":"ready"}}]}}})).unwrap();
        let scope = super::super::CollectionScope::restricted(vec!["CountFilterProbe".into()]);
        let error = super::super::execute_command(&access, &args, &scope)
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("unknown filter field/operator"));
        let mut corrected = args;
        corrected.options.insert(
            "filter".into(),
            json!({"_and":[{"name":{"_eq":"ready"}},{"score":{"_geq":0}}]}),
        );
        let result = super::super::execute_command(&access, &corrected, &scope)
            .await
            .unwrap();
        assert_eq!(result["total_count"], 2);
        node.shutdown().await.expect("shut down test node");
    }
}
