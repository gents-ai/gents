use std::collections::{BTreeMap, BTreeSet};

use gents_protocol::operations::schema::{classify_constraint_mismatch, SchemaConstraintMismatch};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

#[derive(Debug, thiserror::Error)]
pub enum SchemaContractError {
    #[error("collection schema field is missing Name")]
    FieldNameMissing,
    #[error("collection index field is missing Name")]
    IndexFieldNameMissing,
    #[error(transparent)]
    Serialize(#[from] serde_json::Error),
    #[error("collection @policy does not match requested schema")]
    PolicyMismatch,
    #[error("collection indexes do not match requested schema")]
    IndexesMismatch,
    #[error("collection @branchable setting does not match requested schema")]
    BranchableMismatch,
    #[error("collection embedded-only setting does not match requested schema")]
    EmbeddedOnlyMismatch,
    #[error("field {name:?} does not match requested schema")]
    FieldMismatch { name: String },
}

impl SchemaContractError {
    pub fn constraint_mismatch(&self) -> Option<SchemaConstraintMismatch> {
        match self {
            Self::PolicyMismatch => Some(SchemaConstraintMismatch::Policy),
            Self::IndexesMismatch => Some(SchemaConstraintMismatch::Indexes),
            Self::BranchableMismatch => Some(SchemaConstraintMismatch::Branchable),
            Self::EmbeddedOnlyMismatch => Some(SchemaConstraintMismatch::EmbeddedOnly),
            _ => None,
        }
    }
}

type Result<T, E = SchemaContractError> = std::result::Result<T, E>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct SchemaFieldContract {
    kind: Value,
    crdt_type: Value,
    relation_name: Value,
    is_primary: bool,
    default_value: Value,
    size: u64,
    immutable: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
struct SchemaIndexContract {
    fields: Vec<(String, bool)>,
    unique: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SchemaPolicyContract {
    pub id: String,
    pub resource_name: String,
}

/// Lean `Pack.CollectionPolicy.policyContractMatches`.
pub fn policy_contract_matches(
    declared: Option<&SchemaPolicyContract>,
    live: Option<&SchemaPolicyContract>,
) -> bool {
    declared == live
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct CollectionSchemaContract {
    fields: BTreeMap<String, SchemaFieldContract>,
    indexes: Vec<SchemaIndexContract>,
    branchable: bool,
    embedded_only: bool,
    policy: Option<SchemaPolicyContract>,
}

fn collection_schema_contract(version: &Value) -> Result<CollectionSchemaContract> {
    let mut fields = BTreeMap::new();
    for field in version
        .get("Fields")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let name = field
            .get("Name")
            .and_then(Value::as_str)
            .ok_or(SchemaContractError::FieldNameMissing)?;
        if name == "_docID" {
            continue;
        }
        fields.insert(
            name.to_owned(),
            SchemaFieldContract {
                kind: field.get("Kind").cloned().unwrap_or(Value::Null),
                crdt_type: field.get("Typ").cloned().unwrap_or(Value::Null),
                relation_name: field.get("RelationName").cloned().unwrap_or(Value::Null),
                is_primary: field
                    .get("IsPrimary")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                default_value: field.get("DefaultValue").cloned().unwrap_or(Value::Null),
                size: field.get("Size").and_then(Value::as_u64).unwrap_or(0),
                immutable: field
                    .get("Immutable")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            },
        );
    }
    let mut indexes = version
        .get("Indexes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|index| -> Result<SchemaIndexContract> {
            let fields = index
                .get("Fields")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|field| -> Result<(String, bool)> {
                    Ok((
                        field
                            .get("Name")
                            .and_then(Value::as_str)
                            .ok_or(SchemaContractError::IndexFieldNameMissing)?
                            .to_owned(),
                        field
                            .get("Descending")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                    ))
                })
                .collect::<Result<Vec<_>>>()?;
            Ok(SchemaIndexContract {
                fields,
                unique: index
                    .get("Unique")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    indexes.sort();
    let policy = version
        .get("Policy")
        .filter(|value| !value.is_null())
        .map(|value| SchemaPolicyContract {
            id: value
                .get("ID")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            resource_name: value
                .get("ResourceName")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        });
    Ok(CollectionSchemaContract {
        fields,
        indexes,
        branchable: version
            .get("IsBranchable")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        embedded_only: version
            .get("IsEmbeddedOnly")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        policy,
    })
}

pub fn collection_schema_contract_digest(version: &Value) -> Result<String> {
    let contract = collection_schema_contract(version)?;
    Ok(format!(
        "sha256:{}",
        hex::encode(Sha256::digest(serde_json::to_vec(&contract)?))
    ))
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct SchemaFieldDelta {
    pub pending: BTreeSet<String>,
    pub extra: BTreeSet<String>,
}

pub(crate) fn collection_schema_field_delta(
    expected: &Value,
    live: &Value,
) -> Result<SchemaFieldDelta> {
    let expected = collection_schema_contract(expected)?;
    let live = collection_schema_contract(live)?;
    if let Some(mismatch) = classify_constraint_mismatch(
        policy_contract_matches(expected.policy.as_ref(), live.policy.as_ref()),
        expected.indexes == live.indexes,
        expected.branchable == live.branchable,
        expected.embedded_only == live.embedded_only,
    ) {
        return Err(match mismatch {
            SchemaConstraintMismatch::Policy => SchemaContractError::PolicyMismatch,
            SchemaConstraintMismatch::Indexes => SchemaContractError::IndexesMismatch,
            SchemaConstraintMismatch::Branchable => SchemaContractError::BranchableMismatch,
            SchemaConstraintMismatch::EmbeddedOnly => SchemaContractError::EmbeddedOnlyMismatch,
        });
    }
    for (name, field) in &expected.fields {
        if let Some(existing) = live.fields.get(name) {
            if existing != field {
                return Err(SchemaContractError::FieldMismatch { name: name.clone() });
            }
        }
    }
    Ok(SchemaFieldDelta {
        pending: expected
            .fields
            .keys()
            .filter(|name| !live.fields.contains_key(*name))
            .cloned()
            .collect(),
        extra: live
            .fields
            .keys()
            .filter(|name| !expected.fields.contains_key(*name))
            .cloned()
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn additive_delta_rejects_shared_field_and_collection_constraint_drift() {
        let parsed = query::parse_sdl("type Widget { message: String }").unwrap();
        let expected = serde_json::to_value(&parsed[0]).unwrap();
        for (key, changed) in [
            ("Kind", json!("Int")),
            ("Typ", json!("changed-crdt")),
            ("RelationName", json!("changed-relation")),
            ("IsPrimary", json!(true)),
            ("DefaultValue", json!("changed-default")),
            ("Size", json!(27)),
            ("Immutable", json!(true)),
        ] {
            let mut live = expected.clone();
            let field = live["Fields"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|field| field["Name"] == "message")
                .unwrap();
            field[key] = changed;
            assert!(
                collection_schema_field_delta(&expected, &live).is_err(),
                "{key}"
            );
        }
        for (key, changed, expected_kind) in [
            (
                "IsBranchable",
                json!(true),
                SchemaConstraintMismatch::Branchable,
            ),
            (
                "IsEmbeddedOnly",
                json!(true),
                SchemaConstraintMismatch::EmbeddedOnly,
            ),
            (
                "Indexes",
                json!([{"Fields":[{"Name":"message"}], "Unique":true}]),
                SchemaConstraintMismatch::Indexes,
            ),
            (
                "Policy",
                json!({"ID": "policy-a", "ResourceName": "notes"}),
                SchemaConstraintMismatch::Policy,
            ),
        ] {
            let mut live = expected.clone();
            live[key] = changed;
            let err = collection_schema_field_delta(&expected, &live).unwrap_err();
            assert_eq!(err.constraint_mismatch(), Some(expected_kind), "{key}");
        }
    }

    #[test]
    fn constraint_mismatch_classification_follows_lean_model() {
        gents_lean_vocab::families::schema_install_classify_constraint_mismatch::replay::<
            SchemaConstraintMismatch,
        >(|i| {
            let expected_json = serde_json::to_value(
                &query::parse_sdl("type Widget { message: String }").unwrap()[0],
            )
            .unwrap();
            let mut live_json = expected_json.clone();
            if !i.policy_matches {
                live_json["Policy"] = json!({"ID": "policy-a", "ResourceName": "notes"});
            }
            if !i.indexes_match {
                live_json["Indexes"] = json!([{"Fields":[{"Name":"message"}], "Unique":true}]);
            }
            if !i.branchable_matches {
                live_json["IsBranchable"] = json!(true);
            }
            if !i.embedded_only_matches {
                live_json["IsEmbeddedOnly"] = json!(true);
            }
            let classified = classify_constraint_mismatch(
                i.policy_matches,
                i.indexes_match,
                i.branchable_matches,
                i.embedded_only_matches,
            );
            let delta = collection_schema_field_delta(&expected_json, &live_json);
            assert_eq!(
                delta.err().and_then(|e| e.constraint_mismatch()),
                classified
            );
            classified
        });
    }

    #[test]
    fn policy_contract_matching_follows_lean_model() {
        gents_lean_vocab::families::pack_collection_policy_policy_contract_matches::replay(|i| {
            let declared = i.declared_present.then(|| SchemaPolicyContract {
                id: "policy-a".to_owned(),
                resource_name: "notes".to_owned(),
            });
            let live = i.live_present.then(|| SchemaPolicyContract {
                id: if i.same_id { "policy-a" } else { "policy-b" }.to_owned(),
                resource_name: if i.same_resource { "notes" } else { "other" }.to_owned(),
            });
            let matched = policy_contract_matches(declared.as_ref(), live.as_ref());
            let mut expected_json = serde_json::to_value(
                &query::parse_sdl("type Widget { message: String }").unwrap()[0],
            )
            .unwrap();
            let mut live_json = expected_json.clone();
            if let Some(policy) = &declared {
                expected_json["Policy"] =
                    json!({"ID": policy.id, "ResourceName": policy.resource_name});
            }
            if let Some(policy) = &live {
                live_json["Policy"] =
                    json!({"ID": policy.id, "ResourceName": policy.resource_name});
            }
            assert_eq!(
                collection_schema_field_delta(&expected_json, &live_json).is_ok(),
                matched
            );
            assert_eq!(
                collection_schema_contract_digest(&expected_json).unwrap()
                    == collection_schema_contract_digest(&live_json).unwrap(),
                matched
            );
            matched
        });
    }
}
