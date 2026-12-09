use anyhow::Result;
use gents_loop::tool::ToolDyn;
use gents_protocol::tool_names::CONFIG_TOOL_NAME;
use gents_toolcalls::test_support::self_config::{config, SelfConfigFixture};
use serde_json::Value;

pub async fn call(tools: &Vec<Box<dyn ToolDyn>>, args: Value) -> Result<Value, String> {
    let tool = tools
        .iter()
        .find(|tool| tool.name() == CONFIG_TOOL_NAME)
        .expect("config registered");
    match tool
        .call(
            args.to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
    {
        Ok(text) => Ok(serde_json::from_str(&text).unwrap_or(Value::String(text))),
        Err(error) => Err(format!("{error:#}")),
    }
}

pub async fn ok(tools: &Vec<Box<dyn ToolDyn>>, args: Value) -> Value {
    call(tools, args.clone())
        .await
        .unwrap_or_else(|error| panic!("{args}: {error}"))
}

pub async fn refused(tools: &Vec<Box<dyn ToolDyn>>, args: Value) -> String {
    match call(tools, args.clone()).await {
        Ok(value) => panic!("{args} was accepted: {value}"),
        Err(error) => error,
    }
}

pub async fn authenticated_setup(
    label: &str,
    categories: &[&str],
) -> (SelfConfigFixture, Vec<Box<dyn ToolDyn>>) {
    let fixture = crate::test_support::self_config_fixture(label).await;
    fixture.grant_selected_configuration().await;
    let tools = fixture.tools(categories);
    (fixture, tools)
}

/// Fixture catalog matching the shipped `gents/pack_builder` skill pointers.
pub fn pack_builder_skills() -> Vec<gents_documents::skills::Skill> {
    const SKILLS: &[(&str, &str, &[&str])] = &[
        (
            "gents::data",
            "Design DefraDB collections and repeatable imports: stable keys, unique indexes, nullable scalar defaults, reader-oriented shapes, and proportional verification.",
            &[
                "config datastore",
                "config mcp-service",
                "db schema batch",
                "db schema collection",
                "db schema collections",
                "db schema fields",
                "db schema relationships",
                "db schema indexes",
                "db schema embeddings",
                "db schema views",
                "db schema view",
                "db schema evolution",
                "db schema migration",
                "db schema version",
            ],
        ),
        (
            "gents::access",
            "Plan and verify data access control: least-privilege query/write collection grants and per-document ACP @policy rules.",
            &["config policy", "db schema collections policy"],
        ),
        (
            "gents::pages",
            "Author desktop UI pages on this node with @gents/ux-sdk: sandbox rules, theme tokens, live queries, and preview.",
            &["config page"],
        ),
        (
            "gents::plugins",
            "Author, test, and build Gents WASM plugins (plugin build, data_calls, writes) for deterministic rules or calculations.",
            &["config plugin", "config plugin-source"],
        ),
        (
            "gents::automation",
            "Design Gents event sources, schedules, triggers, and tasks: scoped agents, routing, loop prevention, sessions, and concurrency.",
            &[
                "config automation",
                "config event-source",
                "config schedule",
                "config task",
                "config trigger",
            ],
        ),
        (
            "gents::delegation",
            "Decide when to delegate, wire AgentTarget + Tools.agents, and brief helper agents.",
            &[
                "config agent create",
                "config agent clone",
                "config agent-target",
            ],
        ),
        (
            "gents::troubleshoot",
            "Diagnose failures using live runtime evidence first (trigger explain, sessions, resolved Tools) before editing configuration.",
            &["config trigger explain"],
        ),
        (
            "gents::node_admin",
            "Operate this node and P2P peers: managed service updates (update-status), CLI --home usage, and P2P enrollment/pairings.",
            &[],
        ),
        (
            "gents::packs",
            "Export, package, verify, install, and update Gents packs (.pack layout, inference slots, plugin wiring).",
            &["config pack"],
        ),
    ];
    SKILLS
        .iter()
        .map(
            |(name, description, covers)| gents_documents::skills::Skill {
                skill_id: (*name).to_owned(),
                node_did: String::new(),
                name: (*name).to_owned(),
                description: (*description).to_owned(),
                instructions: String::new(),
                source_directory: None,
                tool_refs: Vec::new(),
                covers: covers.iter().map(|cover| (*cover).to_owned()).collect(),
                display_name: None,
                enabled: true,
            },
        )
        .collect()
}

/// `authenticated_setup` for a caller whose catalog holds the shipped
/// pack_builder skills.
pub async fn skilled_setup(
    label: &str,
    categories: &[&str],
) -> (SelfConfigFixture, Vec<Box<dyn ToolDyn>>) {
    let fixture = crate::test_support::self_config_fixture(label).await;
    fixture.grant_selected_configuration().await;
    let mut grants = config(categories);
    grants.agent_did = fixture.agent_did().to_owned();
    grants.preview = true;
    let tools = fixture.tools_with_skills(
        &grants,
        std::sync::Arc::new(gents_tools::skill_pointer::SkillPointers::new(
            pack_builder_skills(),
        )),
    );
    (fixture, tools)
}

pub async fn structured_failure(tools: &Vec<Box<dyn ToolDyn>>, args: Value) -> Value {
    let tool = tools
        .iter()
        .find(|tool| tool.name() == CONFIG_TOOL_NAME)
        .unwrap();
    match tool
        .call(
            args.to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
    {
        Err(gents_loop::tool::ToolError::ToolCallError(error)) => {
            serde_json::from_str(&error.to_string()).unwrap()
        }
        other => panic!("expected structured failure for {args}: {other:?}"),
    }
}

pub async fn ux_preview_tools(
    label: &str,
    home: &std::path::Path,
) -> (SelfConfigFixture, Vec<Box<dyn ToolDyn>>) {
    let fixture = crate::test_support::self_config_fixture(label).await;
    let mut grants = config(&["tools"]);
    grants.agent_did = fixture.agent_did().to_owned();
    let tools = fixture.tools_with_plugins(
        &grants,
        std::sync::Arc::new(gents_toolcalls::plugin::executor::PluginExecutor::new(
            Some(home.to_owned()),
        )),
    );
    (fixture, tools)
}

/// One row per model-facing text: its name, its length and its ceiling.
/// Ceilings sit a little above the text as written; a text that outgrows its
/// ceiling moves detail one layer down (a verb page, a field, an explicit
/// read) instead of raising the number.
pub fn assert_sizes(rows: &[(String, usize, usize)]) {
    let table = rows
        .iter()
        .map(|(name, len, ceiling)| format!("{name}: {len} chars (ceiling {ceiling})"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        rows.iter().all(|(_, len, ceiling)| len <= ceiling),
        "model-facing text outgrew its ceiling:\n{table}"
    );
}

pub async fn text(tools: &Vec<Box<dyn ToolDyn>>, args: Value) -> String {
    let tool = tools
        .iter()
        .find(|tool| tool.name() == CONFIG_TOOL_NAME)
        .expect("config registered");
    tool.call(
        args.to_string(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap_or_else(|error| panic!("{args}: {error:#}"))
}
