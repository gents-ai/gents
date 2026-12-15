use serde::Deserialize;
use serde_json::{json, Value};

use super::{graded, graded_reason_codes, grader, Check, CheckDescription, CheckVerdict};
use crate::runner::{CaptureResult, StageEvidence};

pub struct SchemaMatches;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Params {
    name: String,
    sdl: String,
    #[serde(default)]
    exact_nullability: bool,
    #[serde(default)]
    policy: std::collections::BTreeMap<String, PolicyExpectation>,
    #[serde(default)]
    view: std::collections::BTreeMap<String, ViewExpectation>,
    #[serde(default)]
    migration: std::collections::BTreeMap<String, MigrationExpectation>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PolicyExpectation {
    #[serde(default)]
    resource: Option<String>,
    #[serde(default)]
    id: Option<String>,
}

impl PolicyExpectation {
    fn holds(&self, live: &Value) -> bool {
        let Ok(bound) = serde_json::from_value::<schema::PolicyDescription>(live["Policy"].clone())
        else {
            return false;
        };
        !bound.id.is_empty()
            && self.id.as_ref().is_none_or(|id| *id == bound.id)
            && self
                .resource
                .as_ref()
                .is_none_or(|resource| *resource == bound.resource_name)
    }
}

impl std::fmt::Display for PolicyExpectation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "a document access policy")?;
        if let Some(id) = &self.id {
            write!(f, " {id}")?;
        }
        if let Some(resource) = &self.resource {
            write!(f, " with resource {resource}")?;
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ViewExpectation {
    #[serde(default)]
    materialized: Option<bool>,
    #[serde(default)]
    source_collection: Option<String>,
    #[serde(default)]
    has_lens: Option<bool>,
    #[serde(default)]
    forbid_policy: Option<bool>,
}

fn view_source_name(query: &Value) -> Option<&str> {
    query
        .get("Query")
        .and_then(|select| select.get("Name"))
        .and_then(Value::as_str)
        .or_else(|| {
            query
                .get("QuerySource")
                .and_then(|source| source.get("Name").or(Some(source)))
                .and_then(Value::as_str)
        })
}

impl ViewExpectation {
    fn holds(&self, live: &Value) -> bool {
        let Some(query) = live
            .get("Query")
            .filter(|v| !v.is_null())
            .or_else(|| live.get("DownsampleSource").filter(|v| !v.is_null()))
        else {
            return false;
        };
        let materialized = live
            .get("IsMaterialized")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let source_collection = view_source_name(query);
        let has_lens = query
            .get("Transform")
            .and_then(Value::as_str)
            .is_some_and(|cid| !cid.is_empty());
        let has_policy = !live.get("Policy").is_none_or(Value::is_null)
            || live
                .get("PolicyCID")
                .and_then(Value::as_str)
                .is_some_and(|cid| !cid.is_empty());
        self.materialized
            .is_none_or(|expected| materialized == expected)
            && self
                .source_collection
                .as_deref()
                .is_none_or(|expected| source_collection == Some(expected))
            && self.has_lens.is_none_or(|expected| has_lens == expected)
            && (self.forbid_policy != Some(true) || !has_policy)
    }
}

impl std::fmt::Display for ViewExpectation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "a view")?;
        if let Some(materialized) = self.materialized {
            write!(
                f,
                " ({})",
                if materialized {
                    "materialized"
                } else {
                    "virtual"
                }
            )?;
        }
        if let Some(source) = &self.source_collection {
            write!(f, " over {source}")?;
        }
        if let Some(has_lens) = self.has_lens {
            write!(
                f,
                " {}",
                if has_lens {
                    "with a lens"
                } else {
                    "without a lens"
                }
            )?;
        }
        if self.forbid_policy == Some(true) {
            write!(f, " without a policy")?;
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MigrationExpectation {
    #[serde(default)]
    has_transform: Option<bool>,
}

impl MigrationExpectation {
    fn holds(&self, live: &Value) -> bool {
        let Some(previous) = live.get("PreviousVersion").filter(|v| !v.is_null()) else {
            return false;
        };
        let has_transform = previous
            .get("Transform")
            .and_then(Value::as_str)
            .is_some_and(|cid| !cid.is_empty());
        self.has_transform
            .is_none_or(|expected| has_transform == expected)
    }
}

impl std::fmt::Display for MigrationExpectation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.has_transform {
            Some(true) => write!(f, "a migration transform on PreviousVersion"),
            Some(false) => write!(f, "no migration transform on PreviousVersion"),
            None => write!(f, "a PreviousVersion link"),
        }
    }
}

fn array<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn kind(field: &Value, owner: &Value, versions: &[Value], exact_nullability: bool) -> Value {
    let kind = &field["Kind"];
    if !kind.is_object() {
        return serde_json::from_value::<schema::FieldKind>(kind.clone())
            .map(|k| {
                let name = k.graphql_type_name();
                json!(if exact_nullability {
                    name.to_owned()
                } else {
                    name.replace('!', "")
                })
            })
            .unwrap_or_else(|_| kind.clone());
    }
    let target = kind
        .get("Name")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .or_else(|| {
            let id = kind.get("CollectionID")?.as_str()?;
            versions
                .iter()
                .find(|v| v["CollectionID"].as_str() == Some(id))?
                .get("Name")?
                .as_str()
                .map(ToOwned::to_owned)
        })
        .or_else(|| {
            let relative = kind.get("RelativeID")?.as_str()?;
            let set = owner.get("CollectionSet")?.get("CollectionSetID")?;
            versions
                .iter()
                .find(|v| {
                    &v["CollectionSet"]["CollectionSetID"] == set
                        && v["CollectionSet"]["RelativeID"]
                            .as_i64()
                            .map(|x| x.to_string())
                            .as_deref()
                            == Some(relative)
                })?
                .get("Name")?
                .as_str()
                .map(ToOwned::to_owned)
        });
    target
        .map(|name| json!({"Name":name,"Array":kind["Array"]}))
        .unwrap_or_else(|| kind.clone())
}

fn field_contract(
    field: &Value,
    owner: &Value,
    versions: &[Value],
    exact_nullability: bool,
) -> Value {
    let mut contract = json!({"Kind":kind(field, owner, versions, exact_nullability),
        "IsPrimary": field["IsPrimary"].as_bool().unwrap_or(false)});
    if !field["DefaultValue"].is_null() {
        contract["DefaultValue"] = field["DefaultValue"].clone();
    }
    if field["Immutable"].as_bool() == Some(true) {
        contract["Immutable"] = json!(true);
    }
    if field["Size"].as_u64().unwrap_or(0) > 0 {
        contract["Size"] = field["Size"].clone();
    }
    contract
}

fn index_contract(index: &Value, category: &str) -> Value {
    if category == "FullTextIndexes" {
        return json!({"FieldName":index["FieldName"],"Language":index["Language"]});
    }
    json!({"Fields":index["Fields"],"Unique":index["Unique"],
        "Kind":index["Kind"],"KindDescription":index["KindDescription"]})
}

impl Check for SchemaMatches {
    fn name(&self) -> &'static str {
        "schema_matches"
    }
    fn version(&self) -> &'static str {
        "2"
    }

    fn evaluate(&self, params: &Value, stage: &StageEvidence) -> CheckVerdict {
        let params: Params = match serde_json::from_value(params.clone()) {
            Ok(params) => params,
            Err(error) => return grader("bad_params", error.to_string()),
        };
        let expected: Vec<Value> = match query::parse_sdl(&params.sdl)
            .map_err(anyhow::Error::from)
            .and_then(|versions| {
                Ok(versions
                    .iter()
                    .map(serde_json::to_value)
                    .collect::<Result<Vec<Value>, _>>()?)
            }) {
            Ok(versions) if !versions.is_empty() => versions,
            Ok(_) => return grader("bad_params", "SDL must declare a collection"),
            Err(error) => return grader("bad_params", error.to_string()),
        };
        let actual = match stage.captures.get(&params.name) {
            Some(CaptureResult::Schema { collections }) => collections,
            _ => {
                return grader(
                    "missing_capture",
                    format!("no schema capture named {}", params.name),
                )
            }
        };
        let mut satisfied = 0;
        let mut total = 0;
        let mut unmet = Vec::new();
        let mut categories = std::collections::BTreeMap::<&str, (usize, usize)>::new();
        let mut requirement = |category: &'static str, holds: bool, text: String| {
            let count = categories.entry(category).or_default();
            count.0 += usize::from(holds);
            count.1 += 1;
            total += 1;
            if holds {
                satisfied += 1;
            } else {
                unmet.push(text);
            }
        };
        for collection in &expected {
            let name = collection["Name"].as_str().unwrap_or_default();
            let live = actual.iter().find(|v| v["Name"] == collection["Name"]);
            requirement(
                "collections",
                live.is_some(),
                format!("collection {name} is missing"),
            );
            for field in array(collection, "Fields")
                .iter()
                .filter(|f| f["Name"] != "_docID")
            {
                let observed = live.and_then(|v| {
                    array(v, "Fields")
                        .iter()
                        .find(|f| f["Name"] == field["Name"])
                        .map(|f| (v, f))
                });
                let wanted = field_contract(field, collection, &expected, params.exact_nullability);
                requirement(
                    "fields",
                    observed.is_some_and(|(v, f)| {
                        wanted.as_object().unwrap().iter().all(|(k, value)| {
                            field_contract(f, v, actual, params.exact_nullability).get(k)
                                == Some(value)
                        })
                    }),
                    format!(
                        "{name}.{} has a missing or different field contract",
                        field["Name"].as_str().unwrap_or_default()
                    ),
                );
            }
            for category in ["Indexes", "FullTextIndexes"] {
                for index in array(collection, category) {
                    let wanted = index_contract(index, category);
                    requirement(
                        "indexes",
                        live.is_some_and(|v| {
                            array(v, category)
                                .iter()
                                .any(|i| index_contract(i, category) == wanted)
                        }),
                        format!("{name} is missing {category} {wanted}"),
                    );
                }
            }
        }
        for (name, wanted) in &params.policy {
            requirement(
                "policies",
                actual
                    .iter()
                    .find(|v| v["Name"] == name.as_str())
                    .is_some_and(|live| wanted.holds(live)),
                format!("collection {name} is not bound to {wanted}"),
            );
        }
        for (name, wanted) in &params.view {
            requirement(
                "views",
                actual
                    .iter()
                    .find(|v| v["Name"] == name.as_str())
                    .is_some_and(|live| wanted.holds(live)),
                format!("view {name} does not match {wanted}"),
            );
        }
        for (name, wanted) in &params.migration {
            requirement(
                "migrations",
                actual
                    .iter()
                    .find(|v| v["Name"] == name.as_str())
                    .is_some_and(|live| wanted.holds(live)),
                format!("collection {name} does not match {wanted}"),
            );
        }
        let feedback = (!unmet.is_empty()).then(|| unmet.join("; "));
        let mut verdict = graded(satisfied, total, feedback);
        verdict.raw["unmet"] = json!(unmet);
        verdict.raw["capture"] = json!(params.name);
        verdict.raw["categories"] = categories
            .into_iter()
            .map(|(name, (satisfied, total))| {
                (
                    name.to_owned(),
                    json!({"satisfied":satisfied,"total":total}),
                )
            })
            .collect::<serde_json::Map<_, _>>()
            .into();
        verdict
    }

    fn describe(&self) -> CheckDescription {
        CheckDescription {
            name: self.name().into(), version: self.version().into(),
            summary: "Checks active saved fields, relationships and indexes against native-parsed SDL. Allows extra fields/indexes, defaults not explicitly required, and arbitrary generated IDs or index names. Nullability is ignored unless exact_nullability is true. policy names captured collections bound to a document access policy; view checks view materialization, source collection, lens transform, and policy absence; migration checks PreviousVersion migration transform links. Does not prove data access or search execution.".into(),
            params_schema: json!({"type":"object","additionalProperties":false,"required":["name","sdl"],"properties":{"name":{"type":"string","minLength":1},"sdl":{"type":"string","minLength":1},"exact_nullability":{"type":"boolean","default":false},"policy":{"type":"object","description":"captured collection name to the document access policy it must be bound to; {} accepts any policy","additionalProperties":{"type":"object","additionalProperties":false,"properties":{"resource":{"type":"string","minLength":1},"id":{"type":"string","minLength":1}}}},"view":{"type":"object","description":"captured view name to its materialization, source collection, lens, and policy expectations","additionalProperties":{"type":"object","additionalProperties":false,"properties":{"materialized":{"type":"boolean"},"source_collection":{"type":"string","minLength":1},"has_lens":{"type":"boolean"},"forbid_policy":{"type":"boolean"}}}},"migration":{"type":"object","description":"captured collection name to its PreviousVersion transform expectations","additionalProperties":{"type":"object","additionalProperties":false,"properties":{"has_transform":{"type":"boolean"}}}}}}),
            reads: vec!["capture:schema".into()],
            reason_codes: graded_reason_codes(&[("missing_capture","schema observation unavailable")]),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::ScriptedExecutor;
    use crate::OutcomeKind;
    use gents_store::config_client::ConfigAccess;

    #[test]
    fn unspecified_nullability_defaults_and_extra_fields_are_not_requirements() {
        let expected = "type Customer { name: String }";
        let actual = "type Customer { name: String! notes: String subscribed: Boolean @default(value: false) }";
        let mut stage = ScriptedExecutor::passed_evidence("did:test", "schema", "unused", vec![])
            .stages
            .remove(0);
        stage.captures.insert(
            "schema".into(),
            CaptureResult::Schema {
                collections: query::parse_sdl(actual)
                    .unwrap()
                    .iter()
                    .map(|v| serde_json::to_value(v).unwrap())
                    .collect(),
            },
        );
        let params = json!({"name":"schema", "sdl":expected});
        assert_eq!(
            SchemaMatches.evaluate(&params, &stage).kind,
            OutcomeKind::Passed
        );
        let strict = json!({"name":"schema", "sdl":expected, "exact_nullability":true});
        assert_eq!(
            SchemaMatches.evaluate(&strict, &stage).kind,
            OutcomeKind::ModelAcceptance
        );
    }

    #[test]
    fn a_policy_requirement_holds_only_for_a_collection_bound_to_that_policy() {
        let mut stage = ScriptedExecutor::passed_evidence("did:test", "schema", "unused", vec![])
            .stages
            .remove(0);
        let mut collections: Vec<Value> =
            query::parse_sdl("type Ticket { title: String } type Note { body: String }")
                .unwrap()
                .iter()
                .map(|v| serde_json::to_value(v).unwrap())
                .collect();
        let bound = collections
            .iter_mut()
            .find(|v| v["Name"] == "Ticket")
            .unwrap();
        bound["Policy"] =
            serde_json::to_value(schema::PolicyDescription::new("policy-1", "ticket")).unwrap();
        stage
            .captures
            .insert("schema".into(), CaptureResult::Schema { collections });
        let check = |policy: Value| {
            SchemaMatches.evaluate(
                &json!({"name":"schema","sdl":"type Ticket { title: String }","policy":policy}),
                &stage,
            )
        };
        for (policy, met) in [
            (json!({}), true),
            (json!({"Ticket":{}}), true),
            (json!({"Ticket":{"resource":"ticket"}}), true),
            (
                json!({"Ticket":{"resource":"ticket","id":"policy-1"}}),
                true,
            ),
            (json!({"Ticket":{"resource":"tickets"}}), false),
            (json!({"Ticket":{"id":"policy-2"}}), false),
            (json!({"Note":{}}), false),
            (json!({"Absent":{}}), false),
        ] {
            let verdict = check(policy.clone());
            assert_eq!(
                verdict.kind == OutcomeKind::Passed,
                met,
                "{policy}: {}",
                verdict.raw
            );
            assert_ne!(verdict.kind, OutcomeKind::Grader, "{policy}");
        }
        let unmet = check(json!({"Ticket":{"resource":"ticket"},"Note":{"resource":"note"}}));
        assert_eq!(
            unmet.raw["categories"]["policies"],
            json!({"satisfied":1,"total":2})
        );
        assert_eq!(
            unmet.raw["unmet"],
            json!(["collection Note is not bound to a document access policy with resource note"])
        );
        assert_eq!(
            check(json!({"Ticket":{"name":"ticket"}})).kind,
            OutcomeKind::Grader
        );
    }

    #[nuclei::test]
    async fn native_schema_evidence_grades_indexes_relations_and_wrong_contracts() {
        let node_db = gents_store::test_support::TestStore::start(
            "native-schema-evidence-grades-indexes-re",
            gents_automation::lifecycle_hooks::composition(),
        )
        .await;
        let node = node_db.node.clone();
        let access = ConfigAccess::local(node.clone());
        let sdl = r#"
          type Author { name: String books: [Book] }
          type Book {
            title: String @fulltext(language: "english")
            isbn: String @index(ordered: {unique:true})
            author: Author
            coordinates: [Float32!] @index(vector: {dimensions:3})
          }
        "#;
        access.add_collection(sdl).await.unwrap();
        let mut stage = ScriptedExecutor::passed_evidence("did:test", "schema", "unused", vec![])
            .stages
            .remove(0);
        let mut versions = Vec::new();
        for name in ["Author", "Book"] {
            versions.push(access.collection_version(name).await.unwrap().unwrap());
        }
        stage.captures.insert(
            "schema".into(),
            CaptureResult::Schema {
                collections: versions.clone(),
            },
        );
        let check = |sdl: &str, evidence: &StageEvidence| {
            SchemaMatches.evaluate(&json!({"name":"schema","sdl":sdl}), evidence)
        };
        let verdict = check(sdl, &stage);
        assert_eq!(verdict.kind, OutcomeKind::Passed, "{}", verdict.raw);
        for wrong in [
            sdl.replace("dimensions:3", "dimensions:4"),
            sdl.replace("language: \"english\"", "language: \"spanish\""),
            sdl.replace("name: String", "name: Int"),
            sdl.replace("books: [Book]", "books: Book @primary"),
        ] {
            let verdict = check(&wrong, &stage);
            assert_eq!(
                verdict.kind,
                OutcomeKind::ModelAcceptance,
                "{}",
                verdict.raw
            );
        }
        let mut renamed = versions.clone();
        for version in &mut renamed {
            if let Some(indexes) = version.get_mut("Indexes").and_then(Value::as_array_mut) {
                for index in indexes {
                    index["Name"] = json!("different_name");
                    index["ID"] = json!(999);
                }
            }
        }
        stage.captures.insert(
            "schema".into(),
            CaptureResult::Schema {
                collections: renamed,
            },
        );
        assert_eq!(check(sdl, &stage).kind, OutcomeKind::Passed);
        stage.captures.insert(
            "schema".into(),
            CaptureResult::Schema {
                collections: vec![],
            },
        );
        assert_eq!(check(sdl, &stage).score_bp, Some(0));
        stage.captures.clear();
        assert_eq!(check(sdl, &stage).kind, OutcomeKind::Grader);
        assert_eq!(check("this is not SDL", &stage).kind, OutcomeKind::Grader);
    }

    #[nuclei::test]
    async fn view_and_migration_expectations_grade_live_schema_captures() {
        let node_db = gents_store::test_support::TestStore::start(
            "schema-matches-view-migration",
            gents_automation::lifecycle_hooks::composition(),
        )
        .await;
        let access = ConfigAccess::local_as(
            node_db.node.clone(),
            node_db.node.node_identity_did().unwrap().parse().unwrap(),
        );
        access
            .add_collection("type Entry { title: String }")
            .await
            .unwrap();
        access
            .add_schema_view(
                "Entry { title }",
                "type EntryVirtual @materialized(if: false) { title: String }",
            )
            .await
            .unwrap();

        let mut virtual_view = access
            .collection_version("EntryVirtual")
            .await
            .unwrap()
            .unwrap();
        virtual_view["Query"]["Transform"] = json!("bafy-lens-cid");

        let mut plain_patched = access.collection_version("Entry").await.unwrap().unwrap();
        plain_patched["PreviousVersion"] = json!({"SourceCollectionID": "v0", "Transform": null});

        let mut migrated = access.collection_version("Entry").await.unwrap().unwrap();
        migrated["Name"] = json!("MigratedEntry");
        migrated["PreviousVersion"] =
            json!({"SourceCollectionID": "v0", "Transform": "bafy-mig-cid"});

        let mut unpatched = access.collection_version("Entry").await.unwrap().unwrap();
        unpatched["Name"] = json!("UnpatchedEntry");
        unpatched["PreviousVersion"] = Value::Null;

        let mut guarded_view = virtual_view.clone();
        guarded_view["Name"] = json!("GuardedView");
        guarded_view["Policy"] =
            serde_json::to_value(schema::PolicyDescription::new("p1", "entry")).unwrap();

        let mut stage = ScriptedExecutor::passed_evidence("did:test", "schema", "unused", vec![])
            .stages
            .remove(0);
        stage.captures.insert(
            "schema".into(),
            CaptureResult::Schema {
                collections: vec![
                    plain_patched,
                    migrated,
                    unpatched,
                    virtual_view,
                    guarded_view,
                ],
            },
        );

        let passing = SchemaMatches.evaluate(
            &json!({
                "name": "schema",
                "sdl": "type Entry { title: String } type EntryVirtual { title: String }",
                "view": {
                    "EntryVirtual": {
                        "materialized": false,
                        "source_collection": "Entry",
                        "has_lens": true,
                        "forbid_policy": true
                    }
                },
                "migration": {
                    "MigratedEntry": { "has_transform": true },
                    "Entry": { "has_transform": false }
                }
            }),
            &stage,
        );
        assert_eq!(passing.kind, OutcomeKind::Passed, "{}", passing.raw);
        assert_eq!(
            passing.raw["categories"]["views"],
            json!({"satisfied": 1, "total": 1})
        );
        assert_eq!(
            passing.raw["categories"]["migrations"],
            json!({"satisfied": 2, "total": 2})
        );

        for (case, view_or_migration) in [
            (
                "wrong materialized",
                json!({"view": {"EntryVirtual": {"materialized": true}}}),
            ),
            (
                "wrong source_collection",
                json!({"view": {"EntryVirtual": {"source_collection": "Other"}}}),
            ),
            (
                "wrong has_lens",
                json!({"view": {"EntryVirtual": {"has_lens": false}}}),
            ),
            (
                "policy present",
                json!({"view": {"GuardedView": {"forbid_policy": true}}}),
            ),
            (
                "non-view checked as view",
                json!({"view": {"Entry": {"materialized": false}}}),
            ),
            (
                "missing view",
                json!({"view": {"MissingView": {"materialized": false}}}),
            ),
            (
                "missing transform",
                json!({"migration": {"Entry": {"has_transform": true}}}),
            ),
            (
                "unexpected transform",
                json!({"migration": {"MigratedEntry": {"has_transform": false}}}),
            ),
            (
                "missing migration collection",
                json!({"migration": {"Absent": {"has_transform": true}}}),
            ),
            (
                "unpatched collection checked for no transform",
                json!({"migration": {"UnpatchedEntry": {"has_transform": false}}}),
            ),
            (
                "unpatched collection checked for PreviousVersion",
                json!({"migration": {"UnpatchedEntry": {}}}),
            ),
            (
                "unpatched collection checked for transform",
                json!({"migration": {"UnpatchedEntry": {"has_transform": true}}}),
            ),
        ] {
            let mut params = serde_json::Map::from_iter([
                ("name".into(), json!("schema")),
                ("sdl".into(), json!("type Entry { title: String }")),
            ]);
            params.extend(view_or_migration.as_object().unwrap().clone());
            let verdict = SchemaMatches.evaluate(&Value::Object(params), &stage);
            assert_eq!(
                verdict.kind,
                OutcomeKind::ModelAcceptance,
                "{case}: {}",
                verdict.raw
            );
        }

        let bad_params = SchemaMatches.evaluate(
            &json!({"name": "schema", "sdl": "type Entry { title: String }", "view": {"EntryVirtual": {"unknown": true}}}),
            &stage,
        );
        assert_eq!(bad_params.kind, OutcomeKind::Grader);
    }
}
