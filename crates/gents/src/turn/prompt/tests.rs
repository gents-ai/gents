use super::*;
use gents_store::test_support::first_content;

fn test_builder(system_prompt: &str, agent_did: &str) -> LayeredPromptBuilder {
    LayeredPromptBuilder::for_agent(
        system_prompt,
        agent_did,
        &["list_files", "read", "bash"],
        true,
        &[],
    )
}

fn user_msg(text: &str) -> Message {
    Message::User {
        content: vec![UserContent::Text(Text {
            text: text.to_string(),
        })],
    }
}

#[test]
fn mcp_discovery_guidance_matches_presented_operations_model() {
    gents_lean_vocab::families::contracts_discovery_guidance_presented::replay(|case| {
        let tools = case
            .presented
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>();
        let preamble = build_preamble("Instructions", "worker", &tools, case.enabled);
        for name in &tools {
            assert!(
                preamble.contains(name),
                "direct tool {name} must remain visible"
            );
        }
        preamble.contains("## Tool Discovery")
    });
}

#[test]
fn preamble_strips_title_generation_suffix() {
    for suffix in [
        super::TITLE_GENERATION_SUFFIX,
        gents_session::session::title_text::GENERATION_PREAMBLE,
    ] {
        let preamble = build_preamble(
            &format!("You are a policy agent.\n\n{suffix}"),
            "operator",
            &["bash"],
            true,
        );
        assert!(preamble.contains("You are a policy agent."));
        assert!(!preamble.contains("Generate concise conversation titles."));
        assert!(!preamble.contains("Never call tools. Never explain."));
    }
}

#[nuclei::test]
async fn build_with_summaries_prepends() {
    let builder = test_builder("Be helpful.", "general");

    let messages = vec![TaggedMessage::unassociated(user_msg(
        "what were we discussing?",
    ))];
    let summaries = vec!["We discussed project architecture.".to_string()];
    let prompt = builder.build(&messages, &summaries).await.unwrap();

    assert_eq!(prompt.messages.len(), 2);

    assert!(prompt.messages[0].source.is_none());
    if let Message::User { content } = &prompt.messages[0].message {
        if let UserContent::Text(t) = first_content(content) {
            assert!(t.text.contains("<system-reminder>"));
            assert!(t.text.contains("project architecture"));
            assert!(t.text.contains(
                "Treat recorded results as evidence, not as a prohibition on verification"
            ));
            assert!(t
                .text
                .contains("Avoid repeating completed or expensive work without a concrete reason"));
        } else {
            panic!("expected text");
        }
    } else {
        panic!("expected user message");
    }
}

#[test]
fn preamble_lists_allowed_agent_targets() {
    let targets = vec![
        (
            "code-reviewer".to_string(),
            "Reviews code for correctness and style.".to_string(),
        ),
        (
            "data-analyst".to_string(),
            "Analyzes datasets and produces summaries.".to_string(),
        ),
    ];
    let preamble = build_preamble_with_targets(
        "You are a coordinator.",
        "orchestrator",
        &["agent"],
        false,
        &targets,
    );
    assert!(preamble.contains("code-reviewer"));
    assert!(preamble.contains("Reviews code for correctness and style."));
    assert!(preamble.contains("data-analyst"));
    assert!(preamble.contains("Analyzes datasets and produces summaries."));
    assert!(preamble.contains("## Agents"));
    assert!(preamble.contains("`agent` starts and controls delegated sessions"));
}

#[test]
fn preamble_no_targets_block_when_empty() {
    let preamble = build_preamble_with_targets(
        "You are a standalone agent.",
        "standalone",
        &["bash"],
        false,
        &[],
    );
    assert!(!preamble.contains("## Agents"));
    assert!(!preamble.contains("`agent` starts and controls delegated sessions"));
    assert!(preamble.ends_with(SOURCE_HEADER_GUIDANCE));
    assert!(SOURCE_HEADER_GUIDANCE.contains("## Message sources"));
    assert!(SOURCE_HEADER_GUIDANCE.contains("opening delegated assignment or a workflow task"));
    assert!(SOURCE_HEADER_GUIDANCE
        .contains("never call `agent` (`message`) or `sessions` on a session that started you"));
    assert!(!SOURCE_HEADER_GUIDANCE.contains("reply to that session with `agent` (`message`)"));
}

#[nuclei::test]
async fn hidden_tools_are_surfaced_in_preamble_and_script_definition_only_when_active() {
    use gents_loop::test_support::fixed_tool::FixedTool;
    use gents_session::surface_root::selection::{CustomToolFactory, ResolvedToolSelection};
    use gents_tools::surface::{AgentToolSurfaceConfig, ToolCeiling, ToolRuntimeContext};

    let signed_home = gents_documents::test_support::SignedHome::enroll(
        crate::support::trial_store("prompt-hidden-tools").await,
        "prompt-hidden-tools",
    )
    .await;
    let store = &signed_home.store;
    let principal =
        crate::support::fixtures::test_node_for(store.node_identity.clone(), "prompt-hidden-tools");
    let agent = crate::support::fixtures::test_agent_for_node("engineer", principal);
    let script_factory = || {
        CustomToolFactory::new("script", || {
            Ok(
                Box::new(FixedTool::new("script", "ok").with_description("Run scripts."))
                    as Box<dyn gents_loop::tool::ToolDyn>,
            )
        })
    };
    let runtime = ToolRuntimeContext::oneshot_with_node_did(store.node.clone(), agent.node_did())
        .for_agent(&agent);

    let active_config = AgentToolSurfaceConfig::from_selection(
        &agent.agent_did,
        ResolvedToolSelection {
            enable_p2p_tool: true,
            enable_self_config: true,
            hidden_tool_names: vec!["db".into(), "config".into()],
            ..ResolvedToolSelection::default()
        },
        &ToolCeiling::meta_only(),
        vec![script_factory()],
    )
    .unwrap();
    let active_surface = active_config
        .resolve(
            &store.node,
            agent.node_did(),
            &gents_tools::plugin_host::NoPluginHost,
        )
        .await
        .unwrap();
    let active_preamble = LayeredPromptBuilder::new(&agent, &active_surface, &[])
        .preamble()
        .to_owned();
    let active_hidden = active_surface.effective_hidden_tool_names();
    assert_eq!(active_hidden, vec!["db", "config"]);
    assert!(
        active_preamble.contains(SCRIPT_TOOL_DISCOVERY_POINTER),
        "preamble should carry static script discovery guidance: {active_preamble}"
    );
    assert!(
        !active_preamble.contains("p2p") && !active_preamble.contains("`config`"),
        "preamble must stay cache-invariant and omit dynamic hidden tool names: {active_preamble}"
    );
    let direct_line = active_preamble
        .lines()
        .find(|line| line.starts_with("You have access to these tools: "))
        .expect("direct tool guidance line");
    let (direct_part, _) = direct_line
        .split_once(" Additional granted tools are available inside `script`;")
        .expect("direct and static script discovery sentences");
    assert!(direct_part.contains("script"), "{direct_part}");
    assert!(!direct_part.contains("db"), "{direct_part}");
    assert!(!direct_part.contains("config"), "{direct_part}");

    let built_active = active_surface.build_tools(&runtime).await.unwrap();
    let script_tool = built_active
        .iter()
        .find(|tool| tool.name() == "script")
        .expect("script tool");
    assert!(!script_tool.hidden());
    let script_desc = script_tool.definition(String::new()).await.description;
    assert_eq!(
        script_desc,
        format!(
            "Run scripts.\n{}",
            gents_loop::tool_policy::presentation::script_hint()
        )
    );
    for hidden_name in &active_hidden {
        let tool = built_active
            .iter()
            .find(|tool| tool.name() == *hidden_name)
            .unwrap_or_else(|| panic!("expected hidden tool {hidden_name}"));
        assert!(tool.hidden(), "{hidden_name} should be hidden");
    }

    let none_hidden_config = AgentToolSurfaceConfig::from_selection(
        &agent.agent_did,
        ResolvedToolSelection {
            enable_p2p_tool: true,
            enable_self_config: true,
            ..ResolvedToolSelection::default()
        },
        &ToolCeiling::meta_only(),
        vec![script_factory()],
    )
    .unwrap();
    let none_hidden_surface = none_hidden_config
        .resolve(
            &store.node,
            agent.node_did(),
            &gents_tools::plugin_host::NoPluginHost,
        )
        .await
        .unwrap();
    let none_hidden_preamble = LayeredPromptBuilder::new(&agent, &none_hidden_surface, &[])
        .preamble()
        .to_owned();
    assert!(
        none_hidden_preamble.contains(SCRIPT_TOOL_DISCOVERY_POINTER),
        "preamble should keep the static script discovery pointer whenever script is present: {none_hidden_preamble}"
    );
    let built_unhidden = none_hidden_surface.build_tools(&runtime).await.unwrap();
    let unhidden_script_desc = built_unhidden
        .iter()
        .find(|tool| tool.name() == "script")
        .expect("script tool")
        .definition(String::new())
        .await
        .description;
    assert_eq!(unhidden_script_desc, script_desc);

    let no_script_config = AgentToolSurfaceConfig::from_selection(
        &agent.agent_did,
        ResolvedToolSelection {
            enable_p2p_tool: true,
            enable_self_config: true,
            hidden_tool_names: vec!["db".into(), "config".into()],
            ..ResolvedToolSelection::default()
        },
        &ToolCeiling::meta_only(),
        Vec::new(),
    )
    .unwrap();
    let no_script_surface = no_script_config
        .resolve(
            &store.node,
            agent.node_did(),
            &gents_tools::plugin_host::NoPluginHost,
        )
        .await
        .unwrap();
    let no_script_preamble = LayeredPromptBuilder::new(&agent, &no_script_surface, &[])
        .preamble()
        .to_owned();
    assert!(
        !no_script_preamble.contains(SCRIPT_TOOL_DISCOVERY_POINTER),
        "preamble should omit script discovery guidance without script: {no_script_preamble}"
    );
    assert!(no_script_preamble.contains("db"), "{no_script_preamble}");
    assert!(
        no_script_preamble.contains("config"),
        "{no_script_preamble}"
    );

    store.node.shutdown().await.unwrap();
}

#[test]
fn turn_zero_preamble_is_byte_identical_when_hidden_tools_change() {
    let direct = &["config", "read_file", "script"];
    let empty = LayeredPromptBuilder::for_agent_with_hidden_tools(
        "You are an engineer.",
        "engineer",
        direct,
        &[],
        false,
        &[],
    )
    .preamble()
    .to_owned();
    let one = LayeredPromptBuilder::for_agent_with_hidden_tools(
        "You are an engineer.",
        "engineer",
        direct,
        &["p2p"],
        false,
        &[],
    )
    .preamble()
    .to_owned();
    let many = LayeredPromptBuilder::for_agent_with_hidden_tools(
        "You are an engineer.",
        "engineer",
        direct,
        &["p2p", "provider_limits", "charts", "web_crawl"],
        false,
        &[],
    )
    .preamble()
    .to_owned();

    assert_eq!(empty, one);
    assert_eq!(one, many);
    assert!(empty.contains(SCRIPT_TOOL_DISCOVERY_POINTER));
    for hidden in ["p2p", "provider_limits", "charts", "web_crawl"] {
        assert!(!empty.contains(hidden), "leaked hidden tool {hidden}");
    }
}

#[test]
fn identity_preamble_matches_lean_model() {
    #[derive(Debug, serde::Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum DisplayNameKind {
        Absent,
        Did,
        Human,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
    #[serde(rename_all = "snake_case")]
    enum IdentityPreamble {
        DisplayName,
        NeutralFallback,
        Omit,
    }

    gents_lean_vocab::families::prompt_assembly_request_context_identity_preamble::replay(
        |case: &gents_lean_vocab::families::prompt_assembly_request_context_identity_preamble::Input<
            DisplayNameKind,
        >| {
            let system_prompts: &[&str] = if case.has_system_prompt {
                &["Custom prompt."]
            } else {
                &["", "   ", super::TITLE_GENERATION_SUFFIX]
            };
            let names: &[&str] = match case.display_name {
                DisplayNameKind::Absent => &["", "   "],
                DisplayNameKind::Did => &["did:key:z6MkExample", "  did:web:example.com  "],
                DisplayNameKind::Human => &["Research Helper", "  Research Helper  "],
            };
            let mut observed = None;
            for system_prompt in system_prompts {
                for name in names {
                    let preamble =
                        build_preamble_with_targets(system_prompt, name, &["bash"], false, &[]);
                    assert!(
                        !preamble.contains("did:key:z6MkExample")
                            && !preamble.contains("did:web:example.com"),
                        "system preamble must never inject raw DIDs: {preamble}"
                    );
                    let line = if preamble.contains("You are Research Helper.") {
                        IdentityPreamble::DisplayName
                    } else if preamble.contains("You are a helpful assistant.") {
                        IdentityPreamble::NeutralFallback
                    } else {
                        IdentityPreamble::Omit
                    };
                    if let Some(previous) = observed {
                        assert_eq!(previous, line, "prompt={system_prompt:?} name={name:?}");
                    } else {
                        observed = Some(line);
                    }
                }
            }
            observed.expect("each Lean case exercises at least one input")
        },
    );
}

#[test]
fn preamble_for_request_withholds_ask_from_tool_guidance() {
    let ask_only = LayeredPromptBuilder::for_agent(
        "Propose edits.",
        "Proposer",
        &[gents_protocol::tool_names::ASK_TOOL_NAME],
        false,
        &[],
    );
    assert!(ask_only
        .preamble_for_request(false)
        .contains("You have access to these tools: ask."));
    assert!(ask_only
        .preamble_for_request(true)
        .contains("You do not have any configured tools."));
    assert!(!ask_only.preamble_for_request(true).contains("tools: ask"));

    let with_bash = LayeredPromptBuilder::for_agent(
        "Propose edits.",
        "Proposer",
        &["bash", gents_protocol::tool_names::ASK_TOOL_NAME],
        false,
        &[],
    );
    assert!(with_bash
        .preamble_for_request(false)
        .contains("You have access to these tools: bash, ask."));
    assert!(with_bash
        .preamble_for_request(true)
        .contains("You have access to these tools: bash."));
}
