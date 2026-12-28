mod cycle;
mod oauth;

use std::sync::atomic::Ordering;

use axum::{routing::get, Json, Router};
use nuclei::sync::CancellationToken;
use nuclei::sync::{mpsc, oneshot};

use super::probe::{probe_selected_backends, record_probe_event, ProbeEnv, ProbeSchedule};
use super::prober::run_scheduled_backend_probe_cycle;
use super::*;
use crate::auth::credential::test_support::{
    bearer_refreshing_at, one_shot_token_server, seed_credential,
    seed_credential_with_refresh_token, test_node,
};
use gents_documents::inference_defaults::DEFAULT_MAX_QUEUE_DEPTH;

fn probe_event(event: &str) -> ProbeEvent {
    match event {
        "probeSuccess" => ProbeEvent::ProbeSuccess,
        "probeFail" => ProbeEvent::ProbeFail,
        "credentialsRejected" => ProbeEvent::CredentialsRejected,
        "subscriptionNotEntitled" => ProbeEvent::SubscriptionNotEntitled,
        "configurationChanged" => ProbeEvent::ConfigurationChanged,
        other => panic!("unknown probe event {other:?}"),
    }
}

#[nuclei::test]
async fn every_health_measurement_notifies_parked_request_watchers() {
    let health = BackendHealthMap::new();
    let mut observations = health.subscribe_observations();
    health
        .set_for_test("backend", BackendHealthState::Healthy, 0)
        .await;
    observations.changed().await.unwrap();
    health
        .set_for_test("backend", BackendHealthState::Healthy, 0)
        .await;
    nuclei::time::timeout(std::time::Duration::from_secs(1), observations.changed())
        .await
        .unwrap()
        .unwrap();
}

#[test]
fn backend_health_transitions_follow_the_lean_model() {
    let cases = gents_lean_vocab::families::contracts_backend_health_transition::cases::<
        ProbeEvent,
        BackendHealthState,
    >();
    assert!(cases.iter().any(|case| {
        case.input.threshold_k == u64::from(BackendProberOptions::default().failure_threshold_k)
    }));
    for state in [
        BackendHealthState::Unknown,
        BackendHealthState::Healthy,
        BackendHealthState::Degraded,
        BackendHealthState::Unhealthy,
        BackendHealthState::CredentialsRequired,
        BackendHealthState::SubscriptionNotEntitled,
    ] {
        assert!(
            cases.iter().any(|case| case.input.start_state == state),
            "no modeled transition starts from {state:?}"
        );
    }
    for case in cases {
        let (next_state, next_count) = step_backend(
            (
                case.input.start_state,
                u32::try_from(case.input.start_count).unwrap(),
            ),
            case.input.event,
            u32::try_from(case.input.threshold_k).unwrap(),
        );
        case.check(
            gents_lean_vocab::families::contracts_backend_health_transition::Output {
                next_state,
                next_count: u64::from(next_count),
                blocks_routing: next_state.blocks_routing(),
                readiness_reason: next_state.readiness_reason().map(|reason| {
                    serde_json::to_value(reason)
                        .unwrap()
                        .as_str()
                        .unwrap()
                        .to_owned()
                }),
            },
        );
    }
}

#[test]
fn generated_backend_probe_schedule_cases_match_runtime_selection() {
    use gents_lean_vocab::families::backend_probe_schedule_select as wire;

    fn configuration(value: &wire::ProbeConfiguration) -> InferenceBackend {
        let mut backend = backend(
            &format!("backend-{}", value.backend_id),
            format!("http://localhost/revision-{}", value.revision),
        );
        backend.enabled = value.enabled;
        backend
    }

    fn backend_number(backend_id: &str) -> u64 {
        backend_id
            .strip_prefix("backend-")
            .and_then(|id| id.parse().ok())
            .unwrap_or_else(|| panic!("schedule fixture backend id {backend_id:?}"))
    }

    gents_lean_vocab::families::backend_probe_schedule_select::replay(
        |input: &wire::SelectInput| {
            let mut schedule = ProbeSchedule::default();
            let empty_providers = RapidHashSet::default();
            let empty_health = RapidHashMap::default();
            let now = Utc::now();
            let base = Duration::from_secs(60);
            schedule.select_for_cycle(
                &input.known.iter().map(configuration).collect::<Vec<_>>(),
                true,
                &empty_providers,
                &empty_health,
                now,
                base,
            );
            let selected = schedule.select_for_cycle(
                &input.current.iter().map(configuration).collect::<Vec<_>>(),
                input.periodic,
                &empty_providers,
                &empty_health,
                now,
                base,
            );
            let mut due = selected
                .iter()
                .map(|id| backend_number(id))
                .collect::<Vec<_>>();
            due.sort_unstable();
            let mut observed = schedule
                .known
                .iter()
                .map(|(backend_id, backend)| {
                    assert_eq!(backend_id, &backend.backend_id);
                    wire::ProbeConfiguration {
                        backend_id: backend_number(&backend.backend_id),
                        revision: backend
                            .endpoint
                            .strip_prefix("http://localhost/revision-")
                            .and_then(|revision| revision.parse().ok())
                            .unwrap_or_else(|| {
                                panic!("schedule fixture endpoint {}", backend.endpoint)
                            }),
                        enabled: backend.enabled,
                    }
                })
                .collect::<Vec<_>>();
            observed.sort_unstable_by_key(|configuration| configuration.backend_id);
            wire::SelectOutput { due, observed }
        },
    );
}

#[test]
fn backend_fields_refine_the_modeled_probe_revision() {
    use gents_lean_vocab::families::backend_probe_schedule_field_edit as wire;

    gents_lean_vocab::families::backend_probe_schedule_field_edit::replay::<String>(
        |input: &wire::FieldEditInput<String>| {
            let base = backend("backend-0", "http://localhost/v1".into());
            let mut changed = base.clone();
            match input.field.as_str() {
                "provider" => {
                    changed.provider_kind =
                        crate::backends::provider::BackendProviderKind::OpenRouter
                }
                "wire_api" => {
                    changed.openai_wire_api =
                        Some(gents_loop::openai_wire::OpenAiWireApi::Responses)
                }
                "endpoint" => changed.endpoint.push_str("/changed"),
                "auth" => {
                    changed.auth = gents_documents::BackendAuth::ApiKey {
                        key: "test-key".into(),
                    }
                }
                "connect_timeout" => changed.connect_timeout_secs = Some(20),
                "discovery_timeout" => changed.discovery_timeout_secs = Some(20),
                "name" => changed.name = "Renamed".into(),
                "tags" => changed.tags = vec!["changed".into()],
                "capacity" => changed.max_concurrent = Some(2),
                "queue_capacity" => changed.max_queue_depth = Some(2),
                other => panic!("unknown modeled backend field {other:?}"),
            }
            let mut schedule = ProbeSchedule::default();
            let empty_providers = RapidHashSet::default();
            let empty_health = RapidHashMap::default();
            let now = Utc::now();
            let base_interval = Duration::from_secs(60);
            schedule.select_for_cycle(
                std::slice::from_ref(&base),
                true,
                &empty_providers,
                &empty_health,
                now,
                base_interval,
            );
            let mut selected = schedule.select_for_cycle(
                std::slice::from_ref(&changed),
                false,
                &empty_providers,
                &empty_health,
                now,
                base_interval,
            );
            if input.repeated {
                selected = schedule.select_for_cycle(
                    std::slice::from_ref(&changed),
                    false,
                    &empty_providers,
                    &empty_health,
                    now,
                    base_interval,
                );
            }
            let mut due = selected
                .iter()
                .map(|id| {
                    id.strip_prefix("backend-")
                        .and_then(|id| id.parse().ok())
                        .unwrap_or_else(|| panic!("schedule fixture backend id {id:?}"))
                })
                .collect::<Vec<u64>>();
            due.sort_unstable();
            due
        },
    );
}

#[test]
fn recovery_probe_schedule_follows_the_lean_model() {
    use gents_lean_vocab::families::backend_probe_schedule_recovery_select as wire;

    wire::replay(|input: &wire::RecoverySelectInput| {
        let mut oauth = backend("backend-0", "https://api.anthropic.com".into());
        oauth.provider_kind = crate::backends::provider::BackendProviderKind::ClaudeCliSubscription;
        oauth.auth = gents_documents::BackendAuth::NodeOAuth { account_ref: None };
        oauth.enabled = input.enabled;

        let mut schedule = ProbeSchedule::default();
        let now = Utc::now();
        let base = Duration::from_secs(60);
        let empty_providers = RapidHashSet::default();
        let empty_health = RapidHashMap::default();
        if input.known_present && input.enabled {
            schedule.select_for_cycle(
                std::slice::from_ref(&oauth),
                false,
                &empty_providers,
                &empty_health,
                now,
                base,
            );
        }
        let mut health = RapidHashMap::default();
        if input.needs_recovery {
            let elapsed = if input.recovery_backoff_due {
                chrono::Duration::minutes(10)
            } else {
                chrono::Duration::seconds(30)
            };
            health.insert(
                oauth.backend_id.clone(),
                BackendHealthSnapshot {
                    backend_id: oauth.backend_id.clone(),
                    state: BackendHealthState::CredentialsRequired,
                    failure_count: 1,
                    last_probe_at: now - elapsed,
                    last_error: Some("refresh token revoked".into()),
                    configuration_fingerprint: None,
                    credential_id: None,
                },
            );
        }
        let mut changed_providers = RapidHashSet::default();
        if input.credentials_changed {
            changed_providers.insert(crate::auth::claude::CLAUDE_OAUTH_PROVIDER.to_owned());
        }
        let selected = schedule.select_for_cycle(
            std::slice::from_ref(&oauth),
            input.periodic,
            &changed_providers,
            &health,
            now,
            base,
        );
        selected.contains("backend-0")
    });
}

#[test]
fn credentials_required_backend_backs_off_until_interval_or_credential_change() {
    let mut oauth = backend("claude-max", "https://api.anthropic.com".into());
    oauth.provider_kind = crate::backends::provider::BackendProviderKind::ClaudeCliSubscription;
    oauth.auth = gents_documents::BackendAuth::NodeOAuth { account_ref: None };

    let mut schedule = ProbeSchedule::default();
    let now = Utc::now();
    let base = Duration::from_secs(60);
    let empty_providers = RapidHashSet::default();
    let mut health = RapidHashMap::default();
    health.insert(
        oauth.backend_id.clone(),
        BackendHealthSnapshot {
            backend_id: oauth.backend_id.clone(),
            state: BackendHealthState::CredentialsRequired,
            failure_count: 1,
            last_probe_at: now - chrono::Duration::seconds(60),
            last_error: Some("refresh token revoked".into()),
            configuration_fingerprint: None,
            credential_id: None,
        },
    );

    // Seed schedule so backend is known.
    let _ = schedule.select_for_cycle(
        std::slice::from_ref(&oauth),
        false,
        &empty_providers,
        &health,
        now,
        base,
    );

    // 1 minute later on a periodic tick: skipped (< 5 minute backoff).
    let skipped = schedule.select_for_cycle(
        std::slice::from_ref(&oauth),
        true,
        &empty_providers,
        &health,
        now,
        base,
    );
    assert!(
        skipped.is_empty(),
        "credentials_required must skip 1/min periodic tick"
    );

    // Unrelated provider credential change does not wake Claude.
    let mut other_provider = RapidHashSet::default();
    other_provider.insert(crate::clients::chatgpt_codex::CHATGPT_CODEX_PROVIDER.to_owned());
    let unrelated = schedule.select_for_cycle(
        std::slice::from_ref(&oauth),
        false,
        &other_provider,
        &health,
        now,
        base,
    );
    assert!(unrelated.is_empty());

    // Matching provider credential change wakes immediately.
    let mut claude_provider = RapidHashSet::default();
    claude_provider.insert(crate::auth::claude::CLAUDE_OAUTH_PROVIDER.to_owned());
    let cred_wake = schedule.select_for_cycle(
        std::slice::from_ref(&oauth),
        false,
        &claude_provider,
        &health,
        now,
        base,
    );
    assert!(cred_wake.contains("claude-max"));

    // Once backoff elapses (5 minutes for failure_count=1), periodic tick re-probes.
    let later = now + chrono::Duration::minutes(5);
    let backoff_due = schedule.select_for_cycle(
        std::slice::from_ref(&oauth),
        true,
        &empty_providers,
        &health,
        later,
        base,
    );
    assert!(backoff_due.contains("claude-max"));

    // Backoff progresses exponentially and caps at 1 hour.
    assert_eq!(
        super::probe::recovery_backoff_interval(base, 1),
        Duration::from_secs(300)
    );
    assert_eq!(
        super::probe::recovery_backoff_interval(base, 2),
        Duration::from_secs(600)
    );
    assert_eq!(
        super::probe::recovery_backoff_interval(base, 10),
        Duration::from_secs(3600)
    );
}

fn backend(backend_id: &str, endpoint: String) -> InferenceBackend {
    InferenceBackend {
        physical_doc_id: None,
        node_did: "did:key:backend-owner".to_string(),
        backend_id: backend_id.to_string(),
        name: backend_id.to_string(),
        provider_kind: crate::backends::provider::BackendProviderKind::OpenAiCompatible,
        openai_wire_api: None,
        endpoint,
        claude_platform: None,
        auth: gents_documents::BackendAuth::Unauthenticated,
        connect_timeout_secs: None,
        discovery_timeout_secs: None,
        client_version: None,
        request_timeout_secs: None,
        max_concurrent: Some(1),
        max_queue_depth: Some(DEFAULT_MAX_QUEUE_DEPTH),
        enabled: true,
        tags: Vec::new(),
    }
}

fn probe_options() -> BackendProberOptions {
    BackendProberOptions {
        probe_interval: Duration::from_millis(50),
        probe_timeout: Duration::from_secs(2),
        failure_threshold_k: 3,
    }
}

fn assert_modeled_probe(
    previous: Option<&BackendHealthSnapshot>,
    current: &BackendHealthSnapshot,
    event: &str,
) {
    let threshold_k = probe_options().failure_threshold_k;
    let mut model = previous
        .map(|snapshot| (snapshot.state, snapshot.failure_count))
        .unwrap_or((BackendHealthState::Unknown, 0));
    if previous.is_some_and(|snapshot| {
        snapshot.configuration_fingerprint != current.configuration_fingerprint
    }) {
        model = step_backend(model, ProbeEvent::ConfigurationChanged, threshold_k);
    }
    let (state, count) = step_backend(model, probe_event(event), threshold_k);
    assert_eq!(current.state, state);
    assert_eq!(current.failure_count, count);
}

#[test]
fn probe_configuration_fingerprint_is_deterministic_across_processes() {
    let mut b = backend("claude-max", "https://api.anthropic.com".into());
    b.provider_kind = crate::backends::provider::BackendProviderKind::ClaudeCliSubscription;
    b.auth = gents_documents::BackendAuth::NodeOAuth {
        account_ref: Some("primary".into()),
    };
    let first = probe_configuration_fingerprint(&b);
    let second = probe_configuration_fingerprint(&b);
    assert_eq!(first, second);
    assert!(first.starts_with("sha256:probe-v1:"));
    assert_eq!(first.len(), "sha256:probe-v1:".len() + 64);
    assert!(probe_matches_backend(
        &b,
        &serde_json::json!({ "configuration_fingerprint": first })
    ));

    // Changing a probe-relevant field changes the deterministic fingerprint.
    let mut edited = b.clone();
    edited.auth = gents_documents::BackendAuth::NodeOAuth {
        account_ref: Some("secondary".into()),
    };
    assert!(!probe_matches_backend(
        &edited,
        &serde_json::json!({ "configuration_fingerprint": second })
    ));
}
