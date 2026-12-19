use gents_inference::served_target::{project_turn_targets, TurnAttempts, TurnTargetProjection};
use gents_lean_vocab::families::turn_targets_projection as family;
use gents_protocol::served_target::{ServedTarget, SwitchReasonKind};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum TestSwitchReasonKind {
    UsageLimit,
    TargetChanged,
}

fn served_target(target: ServedTarget) -> family::ServedTarget {
    family::ServedTarget {
        backend_id: target.backend_id,
        model_name: target.model_name,
    }
}

fn projection(value: TurnTargetProjection) -> family::TurnTargetProjection<TestSwitchReasonKind> {
    family::TurnTargetProjection {
        served: value.served.map(served_target),
        switched_from: value.switched_from.map(served_target),
        reason: value.reason.map(|reason| family::SwitchReason {
            kind: match reason.kind {
                SwitchReasonKind::UsageLimit => TestSwitchReasonKind::UsageLimit,
                SwitchReasonKind::TargetChanged => TestSwitchReasonKind::TargetChanged,
            },
            backend_id: reason.backend_id,
            resets_at: reason.resets_at,
        }),
        show_notice: value.show_notice,
    }
}

#[test]
fn turn_targets_projection_follows_the_model() {
    let cases = family::cases::<TestSwitchReasonKind>();
    assert!(!cases.is_empty(), "Lean emitted no turn target cases");
    for case in cases {
        let turns: Vec<TurnAttempts> = gents_lean_vocab::family::recode(&case.input.turns);
        let output = project_turn_targets(&turns)
            .into_iter()
            .map(projection)
            .collect::<Vec<_>>();
        case.check(output);
    }
}
