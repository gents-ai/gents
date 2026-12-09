use crate::provider::completion::CompletionRequest;
use crate::tool::ToolDefinition;
use gents_claude::attribution;
use gents_claude::betas;
use gents_claude::origin::{Cause, Kind, Origin};
use gents_claude::profile;
use gents_protocol::message::{
    AssistantContent, Message, ToolCall, ToolFunction, ToolResultContent, UserContent,
};
use serde::de::{Deserializer, IgnoredAny, MapAccess, Visitor};
use serde::Deserialize;
use serde_json::{json, Value};

use super::*;

struct Keys(Vec<String>);

impl<'de> Deserialize<'de> for Keys {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct KeyVisitor;
        impl<'de> Visitor<'de> for KeyVisitor {
            type Value = Keys;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("an object")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Keys, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut keys = Vec::new();
                while let Some(key) = map.next_key::<String>()? {
                    map.next_value::<IgnoredAny>()?;
                    keys.push(key);
                }
                Ok(Keys(keys))
            }
        }
        deserializer.deserialize_map(KeyVisitor)
    }
}

fn top_keys(bytes: &[u8]) -> Vec<String> {
    serde_json::from_slice::<Keys>(bytes).unwrap().0
}

fn request_of(history: Vec<Message>) -> CompletionRequest {
    CompletionRequest {
        chat_history: history.to_vec(),
        tools: Vec::new(),
        temperature: None,
        max_tokens: Some(512),
        tool_choice: None,
        additional_params: None,
        output_schema: None,
    }
}

fn with_context(
    mut request: CompletionRequest,
    context: &ClaudeRequestContext,
) -> CompletionRequest {
    request.additional_params = Some(json!({ CLAUDE_REQUEST_PARAM: context.to_param().unwrap() }));
    request
}

fn account() -> ClaudeAccountContext {
    ClaudeAccountContext {
        device_id: "ab".repeat(32),
        account_uuid: "acct-1".to_owned(),
        subscriber: true,
        using_overage: false,
        api_key: false,
    }
}

fn origin(cause: Cause, root_client: bool, scheduled: bool, kind: Kind) -> Origin {
    Origin {
        cause,
        root_client,
        scheduled,
        kind,
        appends_system_prompt: true,
    }
}

fn context(origin: Origin) -> ClaudeRequestContext {
    ClaudeRequestContext {
        origin,
        session_key: "session-1".to_owned(),
        prompt_key: "request-doc-1".to_owned(),
        parent_session_id: None,
        agent: None,
    }
}

fn header(plan: &ClaudeRequestPlan) -> String {
    plan.body.system[0].text.clone()
}

fn tool_exchange(id: &str) -> [Message; 2] {
    [
        Message::Assistant {
            request_id: None,
            id: None,
            content: vec![AssistantContent::ToolCall(ToolCall::new(
                id.into(),
                ToolFunction::new("echo".into(), json!({})),
            ))],
        },
        Message::User {
            content: vec![UserContent::tool_result(
                id,
                vec![ToolResultContent::text("ok")],
            )],
        },
    ]
}

#[test]
fn a_turn_body_follows_claude_codes_key_order() {
    let plan = plan_claude_request(
        "claude-sonnet-5",
        &request_of(vec![Message::user("hi")]),
        &account(),
    )
    .unwrap();
    let bytes = gents_claude::wire::to_bytes(&plan.body).unwrap();
    assert_eq!(
        top_keys(&bytes),
        [
            "model",
            "messages",
            "system",
            "tools",
            "metadata",
            "max_tokens",
            "thinking",
            "context_management",
            "output_config",
            "diagnostics",
            "stream"
        ]
    );
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["model"], "claude-sonnet-5");
    assert_eq!(body["max_tokens"], 64_000);
    assert_eq!(body["tools"], json!([]));
    assert_eq!(
        body["thinking"],
        json!({"type": "adaptive", "display": "updates"})
    );
    assert_eq!(body["output_config"], json!({"effort": "high"}));
    assert_eq!(body["diagnostics"], json!({"previous_message_id": null}));
    assert_eq!(
        body["context_management"],
        json!({"edits": [{"type": "clear_thinking_20251015", "keep": "all"}]})
    );
    let fingerprint = attribution::fingerprint("hi", profile::VERSION);
    let ids = ClaudeRequestContext::client_turn("").ids();
    assert_eq!(
        body["system"][0]["text"],
        format!(
            "x-anthropic-billing-header: cc_version=2.1.311.{fingerprint}; cc_entrypoint=cli; cch=00000; cc_prompt_id={}; cc_turn_origin=human; cc_prompt_index=1; cc_turn_index=1;",
            ids.prompt
        )
    );
    assert!(body["system"][0].get("cache_control").is_none());
    assert_eq!(
        body["system"][1]["cache_control"],
        json!({"type": "ephemeral", "ttl": "1h"})
    );
    assert_eq!(
        body["messages"][0]["content"][0]["cache_control"],
        json!({"type": "ephemeral", "ttl": "1h"})
    );
    assert_eq!(
        plan.betas,
        [
            betas::CLAUDE_CODE,
            betas::OAUTH,
            betas::INTERLEAVED_THINKING,
            betas::CONTEXT_MANAGEMENT,
            betas::PROMPT_CACHING_SCOPE,
            betas::THINKING_TOKEN_COUNT,
            betas::EFFORT,
            betas::THINKING_BINDING_CONTROLS,
            betas::THINKING_DISPLAY_UPDATES,
            betas::EXTENDED_CACHE_TTL,
            betas::CACHE_DIAGNOSIS,
        ]
    );
}

#[test]
fn a_title_is_the_main_builder_without_caching_effort_or_diagnostics() {
    let mut request = request_of(vec![Message::user("name this chat")]);
    request.output_schema = Some(schemars::schema_for!(Vec<String>).to_value());
    let plan = plan_claude_request(
        "claude-haiku-4-5",
        &with_context(
            request,
            &context(origin(Cause::Client, true, false, Kind::Title)),
        ),
        &account(),
    )
    .unwrap();
    let bytes = gents_claude::wire::to_bytes(&plan.body).unwrap();
    assert_eq!(
        top_keys(&bytes),
        [
            "model",
            "messages",
            "system",
            "tools",
            "metadata",
            "max_tokens",
            "thinking",
            "temperature",
            "output_config",
            "stream"
        ]
    );
    let text = String::from_utf8(bytes).unwrap();
    assert!(!text.contains("cache_control"), "{text}");
    let body: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(body["thinking"], json!({"type": "disabled"}));
    assert_eq!(body["temperature"], 1);
    assert_eq!(body["max_tokens"], 32_000);
    assert!(body["output_config"].get("effort").is_none());
    assert_eq!(body["output_config"]["format"]["type"], "json_schema");
    assert!(plan.betas.contains(&betas::STRUCTURED_OUTPUTS));
    assert!(!plan.betas.contains(&betas::EXTENDED_CACHE_TTL));
    assert!(!header(&plan).contains("cc_turn_origin"));
    assert!(!header(&plan).contains("cc_prompt_index"));
    assert!(plan.mode.request_class == gents_claude::headers::RequestClass::Auxiliary);
}

#[test]
fn prompt_and_turn_index_count_the_prompt_rows_of_the_history() {
    let mut history = vec![Message::user("first")];
    history.extend(tool_exchange("toolu_1"));
    history.push(Message::assistant("done"));
    history.push(Message::user("second"));
    history.extend(tool_exchange("toolu_2"));
    history.push(Message::user("third"));
    let plan = plan_claude_request("claude-opus-5-5", &request_of(history), &account()).unwrap();
    assert!(
        header(&plan).contains(" cc_prompt_index=3; cc_turn_index=3;"),
        "{}",
        header(&plan)
    );
}

#[test]
fn a_compaction_summary_that_lost_the_position_omits_both_indices() {
    let summary =
        crate::prompt::compaction_summary_message(&["# Continuation checkpoint".to_owned()])
            .unwrap();
    let plan = plan_claude_request(
        "claude-opus-5-5",
        &request_of(vec![summary, Message::user("next")]),
        &account(),
    )
    .unwrap();
    assert!(
        !header(&plan).contains("cc_prompt_index"),
        "{}",
        header(&plan)
    );
    assert!(header(&plan).contains("cc_turn_origin=human;"));
}

#[test]
fn system_reminders_are_not_prompts() {
    let reminder = crate::prompt::system_reminder("a skill");
    let plan = plan_claude_request(
        "claude-opus-5-5",
        &request_of(vec![reminder, Message::user("hello")]),
        &account(),
    )
    .unwrap();
    assert!(header(&plan).contains(" cc_prompt_index=1; cc_turn_index=1;"));
    assert!(header(&plan).contains(&attribution::fingerprint("hello", profile::VERSION)));
}

#[test]
fn the_previous_message_id_is_the_last_anthropic_assistant_message() {
    let diagnostics = |ids: [Option<&str>; 2]| {
        let history = vec![
            Message::user("a"),
            Message::Assistant {
                request_id: None,
                id: ids[0].map(str::to_owned),
                content: vec![AssistantContent::text("one")],
            },
            Message::user("b"),
            Message::Assistant {
                request_id: None,
                id: ids[1].map(str::to_owned),
                content: vec![AssistantContent::text("two")],
            },
            Message::user("c"),
        ];
        let plan =
            plan_claude_request("claude-opus-5-5", &request_of(history), &account()).unwrap();
        serde_json::to_value(&plan.body).unwrap()["diagnostics"].clone()
    };
    assert_eq!(
        diagnostics([Some("msg_1"), Some("msg_2")]),
        json!({"previous_message_id": "msg_2"})
    );
    assert_eq!(
        diagnostics([Some("msg_1"), Some("resp_x")]),
        json!({"previous_message_id": "msg_1"})
    );
    assert_eq!(
        diagnostics([None, None]),
        json!({"previous_message_id": null})
    );
}

#[test]
fn the_origin_decides_the_wire_mode_and_the_attribution() {
    let plan_of = |origin: Origin, agent: Option<ClaudeAgentIdentity>| {
        let mut context = context(origin);
        context.agent = agent;
        plan_claude_request(
            "claude-opus-5-5",
            &with_context(request_of(vec![Message::user("go")]), &context),
            &account(),
        )
        .unwrap()
    };
    let chat = plan_of(origin(Cause::Client, true, false, Kind::Turn), None);
    assert!(header(&chat).contains("cc_entrypoint=cli;"));
    assert!(header(&chat).contains("cc_turn_origin=human;"));
    assert!(!header(&chat).contains("cc_workload"));
    assert!(chat.agent.is_none());

    let scheduled = plan_of(origin(Cause::TaskTrigger, false, true, Kind::Turn), None);
    assert!(header(&scheduled).contains("cc_entrypoint=sdk-cli;"));
    assert!(header(&scheduled).contains(" cc_workload=cron;"));
    assert!(header(&scheduled)
        .contains("cc_turn_origin=scheduled; cc_prompt_index=0; cc_turn_index=1;"));
    assert!(scheduled.mode.background);

    let unattended = plan_of(origin(Cause::TaskTrigger, false, false, Kind::Turn), None);
    assert!(header(&unattended).contains("cc_turn_origin=sdk;"));

    let identity = ClaudeAgentIdentity {
        agent_did: "worker".to_owned(),
        parent_agent_did: Some("lead".to_owned()),
    };
    for cause in [Cause::AgentNew, Cause::PluginJob] {
        let subagent = plan_of(
            origin(cause, true, false, Kind::Turn),
            Some(identity.clone()),
        );
        assert!(header(&subagent).contains(" cc_is_subagent=true;"));
        assert!(!header(&subagent).contains("cc_turn_origin"));
        assert!(!header(&subagent).contains("cc_prompt_index"));
        assert_eq!(subagent.agent, Some(identity.clone()));
        assert!(subagent.body.system[1]
            .cache_control
            .as_ref()
            .is_some_and(|cc| cc.ttl.is_none()));
    }
    let top_level = plan_of(
        origin(Cause::Client, true, false, Kind::Turn),
        Some(identity.clone()),
    );
    assert!(
        top_level.agent.is_none(),
        "agent headers are for subagent turns only"
    );

    let compaction = plan_of(origin(Cause::Client, true, false, Kind::Compaction), None);
    assert!(!header(&compaction).contains("cc_turn_origin"));
    assert_eq!(
        serde_json::to_value(&compaction.body).unwrap()["diagnostics"],
        json!({"previous_message_id": null})
    );
}

#[test]
fn the_context_never_reaches_the_wire_and_fixes_the_ids() {
    let context = context(origin(Cause::Client, true, false, Kind::Turn));
    let request = with_context(request_of(vec![Message::user("hi")]), &context);
    let plan = plan_claude_request("claude-opus-5-5", &request, &account()).unwrap();
    let text = String::from_utf8(gents_claude::wire::to_bytes(&plan.body).unwrap()).unwrap();
    assert!(!text.contains(CLAUDE_REQUEST_PARAM));
    let ids = context.ids();
    assert_eq!(plan.session_id, ids.session);
    assert_eq!(plan.prompt_id, ids.prompt);
    assert_eq!(
        plan.session_id,
        gents_claude::metadata::stable_uuid(b"session-1")
    );
    assert_eq!(
        plan.prompt_id,
        gents_claude::metadata::stable_uuid(b"request-doc-1")
    );
    assert!(plan.body.metadata.user_id.contains(&ids.session));
    assert!(plan.body.metadata.user_id.contains(&"ab".repeat(32)));
    assert!(plan.body.metadata.user_id.contains("acct-1"));
    assert!(header(&plan).contains(&format!("cc_prompt_id={};", ids.prompt)));
}

#[test]
fn a_request_without_context_is_a_client_turn_of_its_rotation_session() {
    let mut request = request_of(vec![Message::user("hi")]);
    request.additional_params = Some(json!({ SESSION_KEY_PARAM: "rotation-session" }));
    let derived = ClaudeRequestContext::of_request(&request).unwrap();
    assert_eq!(
        derived,
        ClaudeRequestContext::client_turn("rotation-session")
    );
    request.additional_params = Some(json!({ CLAUDE_REQUEST_PARAM: {"origin": 3} }));
    assert!(matches!(
        ClaudeRequestContext::of_request(&request),
        Err(MessagesBodyError::Context(_))
    ));
}

#[test]
fn model_names_resolve_like_claude_code_sends_them() {
    let plan_of = |model: &str| {
        plan_claude_request(model, &request_of(vec![Message::user("hi")]), &account()).unwrap()
    };
    let long = plan_of("claude-opus-4-5[1m]");
    assert_eq!(long.body.model, "claude-opus-4-5");
    assert!(long.betas.contains(&betas::CONTEXT_1M));
    let dated = plan_of("claude-sonnet-4-5-20250929");
    assert_eq!(dated.body.model, "claude-sonnet-4-5-20250929");
    let alias = plan_of("opus");
    assert_eq!(
        alias.body.model,
        gents_claude::catalog::resolve_alias("opus", None)
            .and_then(gents_claude::catalog::find)
            .and_then(|model| model.id_for(gents_claude::catalog::CatalogProvider::FirstParty))
            .unwrap()
    );
    let unlisted = plan_of("claude-future-9");
    assert_eq!(unlisted.body.model, "claude-future-9");
    assert_eq!(unlisted.body.max_tokens, 32_000);
}

#[test]
fn the_requested_effort_follows_the_advertised_efforts() {
    let effort_of = |advertised: Value, effort: &str| {
        let mut request = request_of(vec![Message::user("hi")]);
        request.additional_params = Some(json!({
            ADVERTISED_REASONING_EFFORTS_PARAM: advertised,
            "output_config": {"effort": effort},
        }));
        let plan = plan_claude_request("claude-sonnet-5", &request, &account()).unwrap();
        plan.body.output_config.unwrap().effort
    };
    assert_eq!(
        effort_of(json!(["low", "high"]), "low").as_deref(),
        Some("low")
    );
    assert_eq!(
        effort_of(json!(["low"]), "high").as_deref(),
        Some("high"),
        "falls back to the model default"
    );
    assert_eq!(effort_of(Value::Null, "low").as_deref(), Some("high"));
}

#[test]
fn the_cache_prefix_parameter_moves_the_breakpoint_off_the_final_message() {
    let mut request = request_of(vec![
        Message::user("shared history"),
        Message::assistant("answer"),
        Message::user("final instruction"),
    ]);
    request.additional_params = Some(json!({ CACHE_PREFIX_BREAKPOINT_PARAM: true }));
    let plan = plan_claude_request("claude-opus-5-5", &request, &account()).unwrap();
    let marked: Vec<bool> = plan
        .body
        .messages
        .iter()
        .map(|message| match &message.content {
            gents_claude::wire::MessageContent::Blocks(blocks) => {
                blocks.iter().any(|block| block.cache_control().is_some())
            }
            gents_claude::wire::MessageContent::Text(_) => false,
        })
        .collect();
    // The second row is the per-turn effort control Claude Code inserts after the first prompt.
    assert_eq!(marked, [false, false, true, false]);
}

#[test]
fn an_api_key_account_is_neither_a_subscriber_nor_cached_for_an_hour() {
    let key = ClaudeAccountContext {
        subscriber: false,
        api_key: true,
        ..account()
    };
    let plan = plan_claude_request(
        "claude-opus-5-5",
        &request_of(vec![Message::user("hi")]),
        &key,
    )
    .unwrap();
    assert!(!plan.betas.contains(&betas::OAUTH));
    assert!(!plan.betas.contains(&betas::EXTENDED_CACHE_TTL));
    assert!(plan.body.system[1]
        .cache_control
        .as_ref()
        .is_some_and(|cc| cc.ttl.is_none()));
    let overage = ClaudeAccountContext {
        using_overage: true,
        ..account()
    };
    let plan = plan_claude_request(
        "claude-opus-5-5",
        &request_of(vec![Message::user("hi")]),
        &overage,
    )
    .unwrap();
    assert!(plan.body.system[1]
        .cache_control
        .as_ref()
        .is_some_and(|cc| cc.ttl.is_none()));
}

#[test]
fn tools_are_sent_with_their_schema_bytes() {
    let mut request = request_of(vec![Message::user("hi")]);
    request.tools = vec![ToolDefinition {
        name: "echo".into(),
        description: "echo".into(),
        parameters: json!({"type": "object"}),
    }];
    let plan = plan_claude_request("claude-opus-5-5", &request, &account()).unwrap();
    let body = serde_json::to_value(&plan.body).unwrap();
    assert_eq!(
        body["tools"],
        json!([{"name": "echo", "description": "echo", "input_schema": {"type": "object"}}])
    );
}

fn turn_context() -> ClaudeRequestContext {
    context(origin(Cause::Client, true, false, Kind::Turn))
}

#[test]
fn the_last_history_request_id_becomes_cc_prev_req_on_a_turn_only() {
    let answer = |request_id: Option<&str>| Message::Assistant {
        id: None,
        request_id: request_id.map(str::to_owned),
        content: vec![AssistantContent::text("ok")],
    };
    let plan_of = |kind: Kind, request_ids: &[Option<&str>]| {
        let mut history = vec![Message::user("hi")];
        for request_id in request_ids {
            history.extend([answer(*request_id), Message::user("again")]);
        }
        let request = with_context(
            request_of(history),
            &context(origin(Cause::Client, true, false, kind)),
        );
        plan_claude_request("claude-opus-5-5", &request, &account()).unwrap()
    };
    assert!(header(&plan_of(Kind::Turn, &[Some("req_abc")])).contains(" cc_prev_req=req_abc;"));
    assert!(!header(&plan_of(Kind::Turn, &[None])).contains("cc_prev_req"));
    // A later assistant row without an id leaves the last known one.
    let later = plan_of(Kind::Turn, &[Some("req_abc"), Some("req_def"), None]);
    assert!(header(&later).contains(" cc_prev_req=req_def;"));
    // A title request is not stamped, as in Claude Code.
    assert!(!header(&plan_of(Kind::Title, &[Some("req_abc")])).contains("cc_prev_req"));
    // An id Claude Code would not stamp is dropped by the attribution owner.
    assert!(!header(&plan_of(Kind::Turn, &[Some("not-a-request-id")])).contains("cc_prev_req"));
}

#[test]
fn cc_prev_req_is_stamped_only_on_a_request_carrying_its_claude_context() {
    let history = vec![
        Message::user("hi"),
        Message::Assistant {
            id: None,
            request_id: Some("req_abc".to_owned()),
            content: vec![AssistantContent::text("ok")],
        },
        Message::user("again"),
    ];
    let bare = request_of(history);
    let derived = ClaudeRequestContext::of_request(&bare).unwrap();
    let carried = with_context(bare.clone(), &derived);
    let plan = |request: &CompletionRequest| {
        plan_claude_request("claude-opus-5-5", request, &account()).unwrap()
    };
    let (with, without) = (header(&plan(&carried)), header(&plan(&bare)));
    assert!(with.contains(" cc_prev_req=req_abc;"), "{with}");
    assert!(!without.contains("cc_prev_req"), "{without}");
    assert_eq!(with.replace(" cc_prev_req=req_abc;", ""), without);
}

#[test]
fn tool_use_input_replays_the_streamed_text_in_insertion_order() {
    let text = r#"{ "z": 1, "a": {"y": 2.50, "b": 1e2}, "z": 3 }"#;
    let arguments: Value = serde_json::from_str(text).unwrap();
    let body_of = |raw: Option<&str>| {
        let mut call = ToolCall::new(
            "toolu_1".into(),
            ToolFunction::new("echo".into(), arguments.clone()),
        );
        call.raw_arguments = raw.map(str::to_owned);
        let history = vec![
            Message::user("go"),
            Message::Assistant {
                id: None,
                request_id: None,
                content: vec![AssistantContent::ToolCall(call)],
            },
            Message::User {
                content: vec![UserContent::tool_result(
                    "toolu_1",
                    vec![ToolResultContent::text("ok")],
                )],
            },
        ];
        let request = with_context(request_of(history), &turn_context());
        let plan = plan_claude_request("claude-opus-5-5", &request, &account()).unwrap();
        String::from_utf8(gents_claude::wire::to_bytes(&plan.body).unwrap()).unwrap()
    };
    let streamed = body_of(Some(text));
    assert!(
        streamed.contains(r#""input":{"z":3,"a":{"y":2.5,"b":100}}"#),
        "{streamed}"
    );
    // Without the streamed text the sorted value is replayed.
    let without = body_of(None);
    assert!(
        without.contains(r#""input":{"a":{"b":100.0,"y":2.5},"z":3}"#),
        "{without}"
    );
    // Text that is not these arguments is ignored.
    assert_eq!(body_of(Some(r#"{"q":1}"#)), without);
}

fn platform_account() -> ClaudeAccountContext {
    ClaudeAccountContext {
        device_id: "cd".repeat(32),
        account_uuid: String::new(),
        subscriber: false,
        using_overage: false,
        api_key: false,
    }
}

fn platform_plan(model: &str, target: ClaudeTarget) -> ClaudeRequestPlan {
    plan_claude_request_for(
        model,
        &request_of(vec![Message::user("hello")]),
        &platform_account(),
        target,
    )
    .unwrap()
}

fn catalog_id(model: &str, provider: gents_claude::catalog::CatalogProvider) -> &'static str {
    gents_claude::catalog::find(model)
        .unwrap()
        .id_for(provider)
        .unwrap()
}

#[test]
fn a_platform_request_is_not_a_subscription_request() {
    for provider in [
        betas::Provider::Gateway,
        betas::Provider::Foundry,
        betas::Provider::AnthropicAws,
        betas::Provider::Mantle,
    ] {
        let plan = platform_plan("claude-opus-5-5", ClaudeTarget::platform(provider, None));
        assert!(!plan.betas.contains(&betas::OAUTH), "{provider:?}");
        assert!(plan.betas.contains(&betas::CLAUDE_CODE), "{provider:?}");
        let system = header(&plan);
        assert!(!system.contains("cch="), "{provider:?} {system}");
        assert!(!system.contains("cc_prompt_id"), "{provider:?} {system}");
        assert!(!system.contains("cc_prev_req"), "{provider:?} {system}");
        let user_id = &plan.body.metadata.user_id;
        assert!(user_id.contains(&"cd".repeat(32)), "{user_id}");
        assert!(user_id.contains(r#""account_uuid":"""#), "{user_id}");
    }
}

#[test]
fn the_gateway_attribution_carries_the_token_mark_and_the_gateway_betas() {
    let plan = platform_plan(
        "claude-opus-5-5",
        ClaudeTarget::platform(betas::Provider::Gateway, Some("env")),
    );
    assert!(
        header(&plan).ends_with(" cc_gateway=env;"),
        "{}",
        header(&plan)
    );
    let vouched = platform_plan(
        "claude-opus-5-5",
        ClaudeTarget::platform(betas::Provider::Gateway, Some("1")),
    );
    assert!(
        header(&vouched).ends_with(" cc_gateway=1;"),
        "{}",
        header(&vouched)
    );
    // The gateway takes only the third-party beta subset.
    assert!(!plan.betas.contains(&betas::EXTENDED_CACHE_TTL));
    assert!(!plan.betas.contains(&betas::PROMPT_CACHING_SCOPE));
    assert!(!plan.betas.contains(&betas::CACHE_DIAGNOSIS));
    assert!(plan.body.diagnostics.is_none());
}

#[test]
fn a_gateway_alias_resolves_to_its_gateway_id_and_a_missing_id_falls_back_to_first_party() {
    use gents_claude::catalog::CatalogProvider as On;
    let gateway = ClaudeTarget::platform(betas::Provider::Gateway, None);
    assert_eq!(
        platform_plan("opus", gateway).body.model,
        catalog_id("claude-opus-4-7", On::Gateway)
    );
    // The catalog has no gateway id for haiku 5.5, so Claude Code sends the first-party id.
    assert_eq!(
        platform_plan("claude-haiku-5-5", gateway).body.model,
        "claude-haiku-5-5"
    );
}

#[test]
fn each_platform_sends_the_model_id_its_catalog_row_names() {
    use gents_claude::catalog::CatalogProvider as On;
    let mantle = ClaudeTarget::platform(betas::Provider::Mantle, None);
    assert_eq!(
        platform_plan("claude-opus-5-5", mantle).body.model,
        "anthropic.claude-opus-5-5"
    );
    assert_eq!(
        platform_plan("opus", mantle).body.model,
        catalog_id("claude-opus-5-5", On::Mantle)
    );
    // A name that is already a Mantle id, or not in the catalog, is sent as given.
    assert_eq!(
        platform_plan("anthropic.claude-opus-5-5", mantle)
            .body
            .model,
        "anthropic.claude-opus-5-5"
    );
    assert_eq!(
        platform_plan("my-deployment", mantle).body.model,
        "my-deployment"
    );
    let aws = ClaudeTarget::platform(betas::Provider::AnthropicAws, None);
    assert_eq!(
        platform_plan("sonnet", aws).body.model,
        catalog_id("claude-sonnet-4-6", On::AnthropicAws)
    );
    // Foundry model strings are deployment names: only an alias is translated.
    let foundry = ClaudeTarget::platform(betas::Provider::Foundry, None);
    assert_eq!(
        platform_plan("opus", foundry).body.model,
        catalog_id("claude-opus-4-6", On::Foundry)
    );
    assert_eq!(
        platform_plan("claude-opus-5-5", foundry).body.model,
        "claude-opus-5-5"
    );
    assert_eq!(
        platform_plan("claude-opus-5-5", ClaudeTarget::FIRST_PARTY)
            .body
            .model,
        "claude-opus-5-5"
    );
}

#[test]
fn foundry_and_claude_platform_on_aws_take_their_provider_betas() {
    let foundry = platform_plan(
        "claude-opus-5-5",
        ClaudeTarget::platform(betas::Provider::Foundry, None),
    );
    assert!(
        foundry.betas.contains(&betas::WEB_SEARCH),
        "{:?}",
        foundry.betas
    );
    let aws = platform_plan(
        "claude-opus-5-5",
        ClaudeTarget::platform(betas::Provider::AnthropicAws, None),
    );
    assert!(
        aws.betas.contains(&betas::PROMPT_CACHING_SCOPE),
        "{:?}",
        aws.betas
    );
    assert!(!aws.betas.contains(&betas::WEB_SEARCH), "{:?}", aws.betas);
    let mantle = platform_plan(
        "claude-opus-5-5",
        ClaudeTarget::platform(betas::Provider::Mantle, None),
    );
    assert!(!mantle.betas.contains(&betas::PROMPT_CACHING_SCOPE));
}

#[test]
fn a_platform_never_sends_disabled_thinking_or_first_party_diagnostics() {
    let title = |target| {
        let context = context(origin(Cause::Client, true, false, Kind::Title));
        plan_claude_request_for(
            "claude-sonnet-5",
            &with_context(request_of(vec![Message::user("name this")]), &context),
            &platform_account(),
            target,
        )
        .unwrap()
    };
    let first_party = title(ClaudeTarget::FIRST_PARTY);
    assert!(first_party.body.thinking.is_some());
    for provider in [
        betas::Provider::Gateway,
        betas::Provider::Foundry,
        betas::Provider::AnthropicAws,
        betas::Provider::Mantle,
    ] {
        let plan = title(ClaudeTarget::platform(provider, None));
        assert!(plan.body.thinking.is_none(), "{provider:?}");
        assert!(plan.body.diagnostics.is_none(), "{provider:?}");
    }
}

#[test]
fn bedrock_tools_stream_eagerly_for_flagged_models_on_the_default_endpoint_only() {
    let own = ClaudeTarget::platform(betas::Provider::Bedrock, None);
    let mut with_tool = request_of(vec![Message::user("hello")]);
    with_tool.tools = vec![crate::tool::ToolDefinition {
        name: "echo".into(),
        description: "echo".into(),
        parameters: serde_json::json!({"type": "object"}),
    }];
    let plan_for = |model: &str, target: ClaudeTarget| {
        plan_claude_request_for(model, &with_tool, &platform_account(), target).unwrap()
    };
    let eager = |plan: &ClaudeRequestPlan| {
        plan.body
            .tools
            .as_ref()
            .unwrap()
            .iter()
            .map(|tool| tool.eager_input_streaming)
            .collect::<Vec<_>>()
    };
    // opus-5 is flagged for Bedrock in the catalog, sonnet-4-5 is not.
    assert_eq!(eager(&plan_for("claude-opus-5", own)), [true]);
    assert_eq!(eager(&plan_for("claude-sonnet-4-5", own)), [false]);
    assert_eq!(
        eager(&plan_for("claude-opus-5", own.at_default_endpoint(false))),
        [false]
    );
    // Platforms that do not read the flag never stream eagerly.
    for provider in [
        betas::Provider::Mantle,
        betas::Provider::AnthropicAws,
        betas::Provider::Gateway,
    ] {
        let target = ClaudeTarget::platform(provider, None);
        assert_eq!(
            eager(&plan_for("claude-opus-5", target)),
            [false],
            "{provider:?}"
        );
    }
    assert_eq!(
        eager(&plan_for("claude-opus-5", ClaudeTarget::FIRST_PARTY)),
        [false]
    );
}

#[test]
fn a_bedrock_plan_carries_the_body_betas_and_the_catalog_model_it_translated() {
    let own = ClaudeTarget::platform(betas::Provider::Bedrock, None);
    let plan = platform_plan("claude-opus-5", own);
    assert_eq!(plan.translated_from, Some("claude-opus-5"));
    assert_eq!(plan.body.model, "us.anthropic.claude-opus-5");
    assert!(plan.body_betas.contains(&betas::INTERLEAVED_THINKING));
    assert!(!plan.betas.contains(&betas::INTERLEAVED_THINKING));
    // A model the caller named is sent as given and has no catalog model behind it.
    let arn = "arn:aws:bedrock:us-west-2:123456789012:application-inference-profile/abc";
    let named = platform_plan(arn, own);
    assert_eq!(named.translated_from, None);
    assert_eq!(named.body.model, arn);
    // The other platforms and the first party keep every beta in the header.
    for target in [
        ClaudeTarget::FIRST_PARTY,
        ClaudeTarget::platform(betas::Provider::Mantle, None),
    ] {
        assert!(platform_plan("claude-opus-5", target).body_betas.is_empty());
    }
}
