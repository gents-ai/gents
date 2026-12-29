use std::collections::BTreeMap;

use serde_json::Value;

use super::lookup::lookup;
use crate::checks::captured_fields_match::{test, Expectation, FieldPath, Test};
use crate::checks::{excerpt, EXCERPT_CHARS};

#[derive(Default)]
pub(super) struct Tally {
    pub(super) categories: BTreeMap<String, (usize, usize)>,
    pub(super) unmet: Vec<String>,
}

impl Tally {
    pub(super) fn record(
        &mut self,
        category: Option<&str>,
        met: bool,
        what: impl FnOnce() -> String,
    ) {
        let entry = self
            .categories
            .entry(category.unwrap_or("completeness").to_owned())
            .or_default();
        entry.1 += 1;
        if met {
            entry.0 += 1;
        } else {
            self.unmet.push(format!(
                "[{}] {}",
                category.unwrap_or("completeness"),
                what()
            ));
        }
    }

    pub(super) fn expectations(
        &mut self,
        category: Option<&str>,
        subject: &str,
        row: Option<&Value>,
        tests: &[(FieldPath, Test)],
    ) {
        self.expectations_impl(category, subject, row, tests, false);
    }

    pub(super) fn tools_expectations(
        &mut self,
        category: Option<&str>,
        subject: &str,
        row: Option<&Value>,
        tests: &[(FieldPath, Test)],
    ) {
        self.expectations_impl(category, subject, row, tests, true);
    }

    fn expectations_impl(
        &mut self,
        category: Option<&str>,
        subject: &str,
        row: Option<&Value>,
        tests: &[(FieldPath, Test)],
        tools: bool,
    ) {
        for (field, test) in tests {
            let actual = row.and_then(|row| resolve_field(row, field, tools));
            let met = actual.as_ref().is_some_and(|actual| match test {
                Test::Equals(expected)
                    if tools
                        && field.is_exact("self_config.self_config_categories")
                        && expected.is_array() =>
                {
                    configured_categories_equal(actual, expected)
                }
                _ => test.holds(actual),
            });
            self.record(category, met, || {
                format!(
                    "{subject}: {field} expected {}, got {}",
                    excerpt(&test.describe(), EXCERPT_CHARS),
                    actual.map_or("no row".to_string(), |actual| excerpt(
                        &actual.to_string(),
                        EXCERPT_CHARS
                    ))
                )
            });
        }
    }
}

pub(super) fn tests(expectations: Vec<Expectation>) -> Result<Vec<(FieldPath, Test)>, String> {
    expectations.into_iter().map(test).collect()
}

fn resolve_field(row: &Value, field: &FieldPath, tools: bool) -> Option<Value> {
    if tools
        && field.matches_fallback(
            "datastore.defra_query_collections",
            "datastore.enable_defra_query",
        )
    {
        let collections = lookup(row, "datastore.defra_query_collections");
        if collections.as_array().is_some_and(Vec::is_empty) {
            let datastore = match lookup(row, "datastore") {
                Value::String(text) => {
                    serde_json::from_str::<gents_documents::DatastoreTools>(&text).ok()
                }
                Value::Null => None,
                value => serde_json::from_value::<gents_documents::DatastoreTools>(value).ok(),
            };
            if datastore.as_ref().is_some_and(|datastore| {
                gents_tools::surface::configured_defra_query_scope(Some(datastore)).is_deny_all()
            }) {
                return Some(lookup(row, "datastore.enable_defra_query"));
            }
        }
    }
    field.resolve(|path| Some(lookup(row, path)))
}

fn configured_categories_equal(actual: &Value, expected: &Value) -> bool {
    let parse = |value: &Value| serde_json::from_value::<Vec<String>>(value.clone()).ok();
    match (parse(actual), parse(expected)) {
        (Some(actual), Some(expected)) => {
            gents_tools::surface::configured_self_config_category_set(&actual)
                == gents_tools::surface::configured_self_config_category_set(&expected)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_tools_self_config_category_equality_uses_runtime_set_semantics() {
        let cases = [
            (json!(["node", "agent"]), json!(["agent", "node"]), true),
            (
                json!(["agent", "node", "automation"]),
                json!(["agent", "node"]),
                false,
            ),
            (json!(["agent"]), json!(["agent", "node"]), false),
            (json!(["agent", 42]), json!(["agent", "node"]), false),
        ];
        for (actual, expected, equal) in cases {
            assert_eq!(configured_categories_equal(&actual, &expected), equal);
        }
        let expectations: Vec<Expectation> = serde_json::from_value(json!([
            {"field":"self_config.self_config_categories", "equals":["agent", "node"]},
            {"field":"other_array", "equals":["agent", "node"]}
        ]))
        .unwrap();
        let tests = tests(expectations).unwrap();
        let row = json!({"self_config":{"self_config_categories":["node", "agent"]},
            "other_array":["node", "agent"]});
        let mut tally = Tally::default();
        tally.tools_expectations(None, "agent tools", Some(&row), &tests);
        assert_eq!(tally.categories["completeness"], (1, 2));
        assert_eq!(tally.unmet.len(), 1);
        assert!(tally.unmet[0].contains("other_array"));
        let mut generic = Tally::default();
        generic.expectations(None, "generic", Some(&row), &tests);
        assert_eq!(generic.categories["completeness"], (0, 2));
    }

    #[test]
    fn only_tools_defra_query_empty_collections_uses_runtime_scope_semantics() {
        let expectations: Vec<Expectation> = serde_json::from_value(json!([
            {
                "field": "datastore.defra_query_collections",
                "fallback_field": "datastore.enable_defra_query",
                "matches": r#"^(null|false|\["Note"\])$"#
            }
        ]))
        .unwrap();
        let tests = tests(expectations).unwrap();
        for (row, expect_tools_met, expect_generic_met) in [
            (
                json!({"datastore": {"enable_defra_query": false, "defra_query_collections": []}}),
                true,
                false,
            ),
            (
                json!({"datastore": {"enable_defra_query": null, "defra_query_collections": []}}),
                true,
                false,
            ),
            (
                json!({"datastore": {"defra_query_collections": []}}),
                true,
                false,
            ),
            (
                json!({"datastore": "{\"enable_defra_query\":false,\"defra_query_collections\":[]}"}),
                true,
                false,
            ),
            (
                json!({"datastore": {"enable_defra_query": true, "defra_query_collections": []}}),
                false,
                false,
            ),
            (
                json!({"datastore": {"enable_defra_query": "invalid", "defra_query_collections": []}}),
                false,
                false,
            ),
        ] {
            let mut tools_tally = Tally::default();
            tools_tally.tools_expectations(None, "agent tools", Some(&row), &tests);
            assert_eq!(
                tools_tally.categories["completeness"].0 == 1,
                expect_tools_met,
                "tools row={row}"
            );
            let mut generic_tally = Tally::default();
            generic_tally.expectations(None, "generic", Some(&row), &tests);
            assert_eq!(
                generic_tally.categories["completeness"].0 == 1,
                expect_generic_met,
                "generic row={row}"
            );
        }
    }
}
