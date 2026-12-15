use gents_loop::tool::{Tool, ToolDefinition, ToolDyn};
use serde::Deserialize;
use serde_json::{json, Map, Value};

use gents_protocol::goal_names::GOAL_TOOL_NAME;

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct GoalToolError(#[from] anyhow::Error);

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GoalParams {
    pub argv: Vec<String>,
    #[serde(default)]
    pub options: Map<String, Value>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetGoalArgs {}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateGoalArgs {
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub objective: Option<String>,
    #[serde(default)]
    pub token_budget: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateGoalArgs {
    pub objective: String,
    #[serde(default)]
    pub token_budget: Option<i64>,
}

#[derive(Debug, Clone)]
pub enum GoalCommand {
    Help(Option<String>),
    Get(GetGoalArgs),
    Create(CreateGoalArgs),
    Update(UpdateGoalArgs),
}

#[derive(Debug, Clone, thiserror::Error)]
#[error("{reason}; next call: {GOAL_TOOL_NAME} {next_call}")]
pub struct GoalCommandError {
    pub reason: String,
    pub next_call: Value,
}

impl GoalCommandError {
    fn new(reason: impl Into<String>, next_call: Value) -> Self {
        Self {
            reason: reason.into(),
            next_call,
        }
    }
}

pub fn goal_advertised_verbs(can_create: bool) -> Vec<&'static str> {
    let mut verbs = vec!["get"];
    if can_create {
        verbs.push("create");
    }
    verbs.push("update");
    verbs.push("help");
    verbs
}

fn goal_verbs_list(can_create: bool) -> String {
    goal_advertised_verbs(can_create)
        .into_iter()
        .filter(|verb| *verb != "help")
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn parse_goal_command(raw_args: &str) -> Result<GoalCommand, GoalCommandError> {
    parse_goal_command_for(raw_args, true)
}

pub fn parse_goal_command_for(
    raw_args: &str,
    can_create: bool,
) -> Result<GoalCommand, GoalCommandError> {
    let params: GoalParams = serde_json::from_str(raw_args).map_err(|error| {
        GoalCommandError::new(
            format!("invalid goal arguments: {error}"),
            json!({"argv":["help"]}),
        )
    })?;
    let words: Vec<&str> = params.argv.iter().map(String::as_str).collect();
    match words.as_slice() {
        [] => Err(GoalCommandError::new(
            format!(
                "argv requires a goal verb: {}, or help",
                goal_verbs_list(can_create)
            ),
            json!({"argv":["help"]}),
        )),
        ["help"] | ["--help"] => {
            if !params.options.is_empty() {
                return Err(GoalCommandError::new(
                    "help does not accept options",
                    json!({"argv":["help"]}),
                ));
            }
            Ok(GoalCommand::Help(None))
        }
        ["help", topic] | [topic, "--help"] => {
            if !params.options.is_empty() {
                return Err(GoalCommandError::new(
                    "help does not accept options",
                    json!({"argv":["help", topic]}),
                ));
            }
            Ok(GoalCommand::Help(Some((*topic).to_owned())))
        }
        ["get"] => {
            let args: GetGoalArgs =
                serde_json::from_value(Value::Object(params.options)).map_err(|error| {
                    GoalCommandError::new(
                        format!("invalid goal get options: {error}"),
                        json!({"argv":["help","get"]}),
                    )
                })?;
            Ok(GoalCommand::Get(args))
        }
        ["create"] => {
            if !can_create {
                return Err(GoalCommandError::new(
                    format!(
                        "goal creation is not enabled for this agent; valid verbs: {}, help",
                        goal_verbs_list(can_create)
                    ),
                    json!({"argv":["help"]}),
                ));
            }
            let args: CreateGoalArgs = serde_json::from_value(Value::Object(params.options))
                .map_err(|error| {
                    GoalCommandError::new(
                        format!("invalid goal create options: {error}"),
                        json!({"argv":["help","create"]}),
                    )
                })?;
            Ok(GoalCommand::Create(args))
        }
        ["update"] => {
            if params.options.contains_key("completion_evidence") {
                return Err(GoalCommandError::new(
                    "invalid goal update options: unknown field `completion_evidence`; use `reason` to record completion evidence",
                    json!({"argv":["help","update"]}),
                ));
            }
            let args: UpdateGoalArgs = serde_json::from_value(Value::Object(params.options))
                .map_err(|error| {
                    GoalCommandError::new(
                        format!("invalid goal update options: {error}"),
                        json!({"argv":["help","update"]}),
                    )
                })?;
            Ok(GoalCommand::Update(args))
        }
        _ => Err(GoalCommandError::new(
            format!(
                "unknown goal command {:?}; valid verbs: {}, help",
                words.join(" "),
                goal_verbs_list(can_create)
            ),
            json!({"argv":["help"]}),
        )),
    }
}

pub fn goal_help(topic: Option<&str>, can_create: bool) -> Result<String, GoalCommandError> {
    let non_help_verbs = goal_verbs_list(can_create);
    let help_calls = goal_advertised_verbs(can_create)
        .into_iter()
        .filter(|verb| *verb != "help")
        .map(|verb| format!("[\"help\",{verb:?}]"))
        .collect::<Vec<_>>()
        .join(", ");
    match topic {
        None => Ok(format!(
            "Manage the durable goal attached to the current session. Call {{\"argv\":[VERB],\"options\"?:{{...}}}}. Verbs: {non_help_verbs}. Call {help_calls} for exact fields and rules."
        )),
        Some("get") => Ok(
            r#"{"argv":["get"]}. Read the durable goal attached to the current session, including status, charged token usage, active time, and continuation state. Takes no options."#.to_owned(),
        ),
        Some("create") if can_create => Ok(
            r#"{"argv":["create"],"options":{"objective":"...","token_budget"?:N}}. Create a durable goal owned by the current node and session. Repeating the exact same objective and budget is idempotent; a different request conflicts. Ownership cannot be supplied by the model. Options: objective (required non-empty string), token_budget (optional positive integer 1..=9223372036854775807; omit to create an uncapped goal with no default cap; reaching a budget pauses the goal after one wrap-up turn)."#.to_owned(),
        ),
        Some("create") => Err(GoalCommandError::new(
            format!("goal creation is not enabled for this agent; valid help topics: {non_help_verbs}"),
            json!({"argv":["help"]}),
        )),
        Some("update") => Ok(
            r#"{"argv":["update"],"options":{"status"?:"active"|"complete"|"blocked","reason"?:"...","objective"?:"...","token_budget"?:N}}. Edit the active goal's objective or token budget, or mark it complete or blocked. Update objective/token_budget in a separate call (omitting status) BEFORE setting status to complete or blocked; edits apply only while the goal is active, and a refusal says how that goal can run again. Completion requires the objective to be achieved. Blocked pauses the goal and hands control to the user: use it when you need something only they can give, not because the work is hard. Options: status ("active" | "complete" | "blocked"), reason (concise completion evidence — use reason, not completion_evidence — or what you need from the user), objective (revised non-empty objective; omit to keep it), token_budget (positive aggregate goal budget 1..=9223372036854775807; omit to keep the goal's existing budget unchanged, because an omitted budget never clears or resets an explicit cap; budget changes apply to the active goal only, and the user raises or lifts the budget of a budget_limited goal)."#.to_owned(),
        ),
        Some(other) => Err(GoalCommandError::new(
            format!("unknown goal help topic {other:?}; topics: {non_help_verbs}"),
            json!({"argv":["help"]}),
        )),
    }
}

#[derive(Clone, Copy)]
struct GoalTool {
    include_creation: bool,
}

impl Tool for GoalTool {
    const NAME: &'static str = GOAL_TOOL_NAME;
    type Error = GoalToolError;
    type Args = GoalParams;
    type Output = String;

    async fn definition(&self, _prompt: String) -> ToolDefinition {
        let advertised = goal_advertised_verbs(self.include_creation);
        let verbs = advertised
            .iter()
            .map(|verb| {
                if *verb == "help" {
                    "help [verb]".to_owned()
                } else {
                    (*verb).to_owned()
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        let argv_choices = advertised
            .iter()
            .map(|verb| {
                if *verb == "help" {
                    r#"["help",VERB]"#.to_owned()
                } else {
                    format!("[{verb:?}]")
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        ToolDefinition {
            name: Self::NAME.to_string(),
            description: format!(
                "Manage the durable goal for this session. Call {{\"argv\":[VERB],\"options\"?:{{...}}}}. Verbs: {verbs}. Use [\"help\",VERB] for fields, budget rules, and blocked/complete semantics."
            ),
            parameters: json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["argv"],
                "properties": {
                    "argv": {
                        "type": "array",
                        "items": { "type": "string" },
                        "minItems": 1,
                        "description": format!("Verb: {argv_choices}.")
                    },
                    "options": {
                        "type": "object",
                        "additionalProperties": true,
                        "description": "Named options for the verb (see [\"help\",VERB])."
                    }
                }
            }),
        }
    }

    async fn call(
        &self,
        _args: Self::Args,
        _context: &gents_loop::tool::ToolCallEnvelope,
    ) -> Result<Self::Output, Self::Error> {
        Err(anyhow::anyhow!("goal is executed by the session persistence hook").into())
    }
}

pub fn build_goal_tools(include_creation: bool) -> Vec<Box<dyn ToolDyn>> {
    vec![Box::new(GoalTool { include_creation })]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn goal_arguments_reject_model_supplied_ownership() {
        assert!(parse_goal_command(
            r#"{"argv":["create"],"options":{"objective":"ship","node_did":"did:test:other"}}"#,
        )
        .is_err());
        assert!(parse_goal_command(
            r#"{"argv":["create"],"options":{"objective":"ship","session_id":"other-session"}}"#,
        )
        .is_err());
        assert!(parse_goal_command(
            r#"{"argv":["update"],"options":{"status":"complete","session_id":"other-session"}}"#,
        )
        .is_err());
        let evidence_err = parse_goal_command(
            r#"{"argv":["update"],"options":{"status":"complete","completion_evidence":"done"}}"#,
        )
        .unwrap_err();
        assert!(
            evidence_err.reason.contains("use `reason`"),
            "{}",
            evidence_err.reason
        );
    }

    #[test]
    fn goal_arguments_reject_model_supplied_auto_resume() {
        assert!(parse_goal_command(
            r#"{"argv":["update"],"options":{"status":"active","auto_resume_at_reset":true}}"#,
        )
        .is_err());
        assert!(parse_goal_command(
            r#"{"argv":["create"],"options":{"objective":"x","auto_resume_at_reset":true}}"#,
        )
        .is_err());
    }

    #[test]
    fn goal_budget_deserialization_is_bounded_to_storage_type() {
        assert!(parse_goal_command(
            r#"{"argv":["create"],"options":{"objective":"ship","token_budget":9223372036854775808}}"#,
        )
        .is_err());
        let GoalCommand::Create(maximum) = parse_goal_command(
            r#"{"argv":["create"],"options":{"objective":"ship","token_budget":9223372036854775807}}"#,
        )
        .unwrap()
        else {
            panic!("expected create command");
        };
        assert_eq!(maximum.token_budget, Some(i64::MAX));
    }

    #[nuclei::test]
    async fn goal_create_help_states_omitted_budget_is_uncapped_and_a_budget_pauses() {
        let tools = build_goal_tools(true);
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name(), GOAL_TOOL_NAME);
        let definition = tools[0].definition(String::new()).await;
        assert!(definition.description.contains("create"));
        let help = goal_help(Some("create"), true).unwrap();
        assert!(
            help.contains("uncapped")
                && help.contains("no default cap")
                && help.contains("pauses the goal"),
            "goal create help must say an omitted budget is uncapped with no default cap and that reaching a budget pauses the goal, got: {help}"
        );
    }

    #[nuclei::test]
    async fn goal_update_help_states_omission_preserves_cap_and_what_blocked_does() {
        let tools = build_goal_tools(false);
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name(), GOAL_TOOL_NAME);
        let definition = tools[0].definition(String::new()).await;
        assert!(!definition.description.contains("create"));
        let create_help_disabled = goal_help(Some("create"), false).unwrap_err();
        assert!(
            !create_help_disabled.reason.contains("\"create\"")
                && create_help_disabled.reason.contains("get, update"),
            "goal create help must refuse without advertising create when disabled: {}",
            create_help_disabled.reason
        );
        let help = goal_help(Some("update"), false).unwrap();
        assert!(help.contains("edits apply only while the goal is active"));
        assert!(
            help.contains("a refusal says how that goal can run again")
                && !help.contains("gents automation"),
            "the operator command lives in the refusal, not the help: {help}"
        );
        assert!(
            gents_protocol::operations::goal::GoalOperationError::NotEditable(
                gents_protocol::goal_status::GoalStatus::Blocked
            )
            .to_string()
            .contains("gents automation goal resume-request --session SESSION --from REQUEST_ID")
        );
        assert!(
            help.contains("omit to keep the goal's existing budget unchanged"),
            "goal update help must say an omitted budget preserves the existing cap, got: {help}"
        );
        assert!(
            help.contains("the user raises or lifts the budget"),
            "goal update help must say the user raises or lifts a reached budget, got: {help}"
        );
        assert!(
            help.contains("Blocked pauses the goal and hands control to the user")
                && help.contains("not because the work is hard"),
            "goal update help must say a blocked report pauses the goal, got: {help}"
        );
        assert!(
            help.contains(r#""active" | "complete" | "blocked""#),
            "goal update help must only offer active/complete/blocked; got: {help}"
        );
    }

    #[nuclei::test]
    async fn goal_advertised_verbs_conform_to_lean() {
        use gents_lean_vocab::families::tool_policy_advertised_surface_goal_advertised_verbs as family;
        let cases = family::cases();
        assert_eq!(cases.len(), 2);

        for case in cases {
            let can_create = case.input.can_create;
            let advertised = goal_advertised_verbs(can_create);
            case.check(advertised.iter().map(|verb| (*verb).to_owned()).collect());

            let tools = build_goal_tools(can_create);
            let def = tools[0].definition(String::new()).await;
            let argv_desc = def.parameters["properties"]["argv"]["description"]
                .as_str()
                .unwrap();
            let overview = goal_help(None, can_create).unwrap();
            let empty_err = parse_goal_command_for(r#"{"argv":[]}"#, can_create)
                .unwrap_err()
                .reason;
            let unknown_err = parse_goal_command_for(r#"{"argv":["bogus"]}"#, can_create)
                .unwrap_err()
                .reason;
            let unknown_help = goal_help(Some("bogus"), can_create).unwrap_err().reason;
            let create_help = goal_help(Some("create"), can_create);

            if !can_create {
                assert!(!def.description.contains("create"), "{}", def.description);
                assert!(!argv_desc.contains("create"), "{argv_desc}");
                assert!(!overview.contains("create"), "{overview}");
                assert!(!empty_err.contains("create"), "{empty_err}");
                assert!(!unknown_err.contains("create"), "{unknown_err}");
                assert!(!unknown_help.contains("create"), "{unknown_help}");
                assert!(create_help.is_err());

                // Grant must be checked BEFORE create option validation when create is disabled.
                let disabled_create = parse_goal_command_for(
                    r#"{"argv":["create"],"options":{"bogus":true}}"#,
                    false,
                )
                .unwrap_err();
                assert!(
                    disabled_create.reason.contains("not enabled"),
                    "{disabled_create:?}"
                );
                assert!(
                    !disabled_create
                        .reason
                        .contains("invalid goal create options"),
                    "{disabled_create:?}"
                );
                assert_eq!(disabled_create.next_call, json!({"argv": ["help"]}));
            } else {
                assert!(def.description.contains("create"), "{}", def.description);
                assert!(argv_desc.contains(r#"["create"]"#), "{argv_desc}");
                assert!(overview.contains("create"), "{overview}");
                assert!(create_help.is_ok());
            }
        }
    }
}
