use super::*;
use crate::request::lifecycle::execution_policy::LeaseObservation;
use crate::request::lifecycle::execution_renewal::{renewal_step, RenewalTrigger};

#[test]
fn generated_provider_eof_cases_fence_production_policy() {
    gents_lean_vocab::families::request_execution_lease_contracts_provider_eof::replay(|case| {
        gents_lean_vocab::families::request_execution_lease_contracts_provider_eof::ProviderEofOutput {
            failure: crate::request::lifecycle::execution_policy::provider_eof_is_failure(
                case.saw_explicit_final,
            ),
        }
    });
}

/// The renewal loop's own decision answers the model's `renew` step on the
/// timer's wake and its `progress` step on the heartbeat's.
#[test]
fn generated_renewal_cases_fence_the_lease_owner_renewal_decision() {
    gents_lean_vocab::families::request_execution_lease_contracts_renewal::replay::<
        RequestLifecycleState,
    >(|case| {
        let generation = case.pre.lease.generation.expect("active lease").to_string();
        let observed = LeaseObservation {
            request: case.pre.request,
            generation: &generation,
            deadline_ms: i64::try_from(case.pre.lease.explicit_deadline.expect("active lease"))
                .unwrap(),
        };
        let expected = case.action.generation.expect("fenced renewal").to_string();
        let expected_deadline =
            i64::try_from(case.action.expected_deadline.expect("renewal CAS deadline")).unwrap();
        let duration = i64::try_from(case.pre.lease.duration.expect("active lease")).unwrap();
        let now = i64::try_from(case.pre.now).unwrap();
        let trigger = match case.action.kind.as_str() {
            "renew" => RenewalTrigger::Timer,
            "progress" => RenewalTrigger::Progress,
            kind => panic!("{}: no lease-owner wake for {kind}", case.name),
        };
        renewal_step(
            trigger,
            observed,
            &expected,
            expected_deadline,
            duration,
            now,
        )
        .map(|deadline| u64::try_from(deadline).unwrap())
    });
}
