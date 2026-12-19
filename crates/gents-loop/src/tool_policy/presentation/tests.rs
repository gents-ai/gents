use super::*;
use crate::test_support::fixed_tool::FixedTool;

fn surface(names: &[&'static str]) -> Vec<Box<dyn ToolDyn>> {
    names
        .iter()
        .map(|name| {
            Box::new(FixedTool::new(name, "called").with_description("contract"))
                as Box<dyn ToolDyn>
        })
        .collect()
}

#[test]
fn admission_conforms_to_lean() {
    #[derive(serde::Serialize)]
    #[serde(rename_all = "snake_case")]
    enum AdmissionDecision {
        Allowed,
        Hidden,
        Unavailable,
    }
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum LeanOrigin {
        Provider,
        Composition,
    }
    gents_lean_vocab::families::tool_presentation_admission_decision::replay::<
        AdmissionDecision,
        LeanOrigin,
    >(|case| {
        let names: &[&'static str] = if case.granted {
            &["script", "target"]
        } else {
            &["script"]
        };
        let listed: Vec<String> = if case.hidden {
            vec!["target".into()]
        } else {
            Vec::new()
        };
        let tools = present_tools(surface(names), &listed);
        let origin = match case.origin {
            LeanOrigin::Provider => Origin::Provider,
            LeanOrigin::Composition => Origin::Composition,
        };
        match admit(&tools, "target", origin) {
            Ok(()) => AdmissionDecision::Allowed,
            Err(AdmissionRefusal::Hidden { .. }) => AdmissionDecision::Hidden,
            Err(AdmissionRefusal::Unavailable { .. }) => AdmissionDecision::Unavailable,
        }
    });
}

#[test]
fn effective_hiding_conforms_to_lean() {
    gents_lean_vocab::families::tool_presentation_effective_hidden::replay(|case| {
        let target = if case.gateway { "process" } else { "query" };
        let mut names = vec![target];
        if case.script_present {
            names.push("script");
        }
        let listed: Vec<String> = if case.listed {
            vec![target.into()]
        } else {
            Vec::new()
        };
        present_tools(surface(&names), &listed)
            .iter()
            .find(|tool| tool.name() == target)
            .is_some_and(|tool| tool.hidden())
    });
}

#[test]
fn gateways_conform_to_lean() {
    for case in gents_lean_vocab::families::tool_presentation_gateways::cases() {
        case.check(is_gateway(&case.input));
    }
}

#[test]
fn default_hidden_tools_conform_to_lean() {
    for case in gents_lean_vocab::families::tool_presentation_defaults::cases() {
        case.check(default_hidden(&case.input));
    }
}

#[test]
fn default_hidden_plugins_conform_to_lean() {
    for case in gents_lean_vocab::families::tool_presentation_plugin_defaults::cases() {
        case.check(default_hidden_plugin(&case.input));
    }
}

#[nuclei::test]
async fn hiding_keeps_the_tool_callable_and_script_description_is_cache_invariant() {
    let expected_script_desc = format!("contract\n{}", script_hint());
    let shown = present_tools(surface(&["script", "db", "config"]), &[]);
    let desc_empty = shown[0].definition(String::new()).await.description;
    assert_eq!(desc_empty, expected_script_desc);

    let tools = present_tools(surface(&["script", "db", "read"]), &["db".into()]);
    assert!(!tools[0].hidden());
    assert!(tools[1].hidden());
    assert!(!tools[2].hidden());
    let desc_one = tools[0].definition(String::new()).await.description;
    assert_eq!(desc_one, desc_empty);
    assert_eq!(
        tools[1].definition(String::new()).await.description,
        "contract"
    );
    assert_eq!(
        tools[1]
            .call("{}".into(), &ToolCallEnvelope::default())
            .await
            .unwrap(),
        "called"
    );

    let many_hidden = present_tools(
        surface(&["script", "db", "config", "sessions", "read"]),
        &["db".into(), "config".into(), "sessions".into()],
    );
    let desc_many = many_hidden[0].definition(String::new()).await.description;
    assert_eq!(desc_many, desc_empty);
    assert!(!desc_many.contains("schema"));
    assert!(!desc_many.contains("config"));
    assert!(!desc_many.contains("p2p"));

    let nothing_listed_is_present =
        present_tools(surface(&["script", "query"]), &["absent".into()]);
    let desc_absent = nothing_listed_is_present[0]
        .definition(String::new())
        .await
        .description;
    assert_eq!(desc_absent, desc_empty);
}

#[test]
fn a_hidden_tool_is_refused_to_the_model_with_the_way_to_call_it() {
    let tools = present_tools(surface(&["script", "query"]), &["query".into()]);
    let refusal = admit(&tools, "query", Origin::Provider).unwrap_err();
    assert_eq!(
        refusal.to_string(),
        "tool 'query' is not offered to direct calls; inspect `tools.query.parameters` in `script`, then call `await tools.query({...})` there"
    );
    assert!(admit(&tools, "query", Origin::Composition).is_ok());
    assert!(admit(&tools, "unknown", Origin::Provider).is_ok());
}
