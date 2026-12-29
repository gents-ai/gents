use super::*;

#[test]
fn successful_streaks_follow_the_executable_lean_owner() {
    for case in gents_lean_vocab::families::repeated_tool_success_contracts_streak::cases() {
        let mut guard = RepeatedToolProgress::new(DEFAULT_REPEATED_TOOL_FAILURE_LIMIT);
        let mut counts = Vec::new();
        for (index, event) in case.input.events.iter().enumerate() {
            if guard.success_stop_reason().is_some() {
                break;
            }
            let outcome = match &event.result {
                Some(result) => ToolOutcome::Completed(format!(
                    "gents_exec: {{\"ok\":true,\"duration_ms\":{},\"hint\":\"hint {}\"}}\nstdout:\nresult {}\nstderr:\n(empty)",
                    result.volatile, result.volatile, result.stable,
                )),
                None => match index % 4 {
                    0 => ToolOutcome::Cancelled,
                    1 => ToolOutcome::TimedOut { deadline_at: None },
                    2 => ToolOutcome::tool_returned_error("ordinary failure"),
                    _ => ToolOutcome::Failed {
                        class: FailureClass::PolicyDenied, denial: None, text: "denied".into(),
                    },
                },
            };
            guard.record_dispatched(
                &format!("tool-{}", event.tool),
                &event.args.to_string(),
                &outcome,
                event.command_envelope,
            );
            counts.push(
                guard
                    .streak
                    .as_ref()
                    .filter(|s| s.kind == StreakKind::Success)
                    .map_or(0, |s| u64::from(s.count)),
            );
        }
        case.check(
            gents_lean_vocab::families::repeated_tool_success_contracts_streak::Output {
                counts,
                stopped: guard.success_stop_reason().is_some(),
            },
        );
    }
}

#[test]
fn repeated_failure_suppression_directs_model_to_inspect_error_and_help() {
    let mut guard = RepeatedToolProgress::new(2);
    let outcome = ToolOutcome::tool_returned_error("unknown field foo");
    for _ in 0..2 {
        assert_eq!(
            guard.decide("config", r#"{"argv":["task","list"]}"#),
            RepeatDecision::Dispatch
        );
        guard.record_dispatched("config", r#"{"argv":["task","list"]}"#, &outcome, false);
    }
    assert_eq!(
        guard.decide("config", r#"{"argv":["task","list"]}"#),
        RepeatDecision::Suppress
    );
    let ToolOutcome::Failed { class, text, .. } = guard.suppress() else {
        panic!("suppression must return a Failed outcome");
    };
    assert_eq!(class, FailureClass::PolicyDenied);
    assert!(
        text.starts_with("repeated_tool_call_not_run: ")
            && text.contains("Stop repeating the failing call")
            && text.contains("help/schema")
            && text.contains("Last error: unknown field foo"),
        "unexpected suppression diagnostic: {text}"
    );
}

#[test]
fn repeated_raw_json_command_timeout_strips_volatile_fields_and_suppresses() {
    let mut guard = RepeatedToolProgress::new(2);
    let args = r#"{"command":"sleep 300","raw_json":true}"#;
    let first = ToolOutcome::CommandTimedOut {
        text: serde_json::json!({
            "stdout": "tick\n",
            "stderr": "",
            "metadata": {
                "exit_code": null,
                "timed_out": true,
                "duration_ms": 120001,
                "hint": "try background: true"
            }
        })
        .to_string(),
    };
    let second = ToolOutcome::CommandTimedOut {
        text: serde_json::json!({
            "stdout": "tick\n",
            "stderr": "",
            "metadata": {
                "exit_code": null,
                "timed_out": true,
                "duration_ms": 120049,
                "hint": "different hint"
            }
        })
        .to_string(),
    };
    assert_eq!(guard.decide("bash", args), RepeatDecision::Dispatch);
    guard.record_dispatched("bash", args, &first, true);
    assert_eq!(guard.decide("bash", args), RepeatDecision::Dispatch);
    guard.record_dispatched("bash", args, &second, true);
    assert_eq!(guard.decide("bash", args), RepeatDecision::Suppress);
}
