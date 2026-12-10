use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use rapidhash::{HashMapExt, RapidHashMap};
use serde::{Deserialize, Serialize};

pub const DEFAULT_REQUEST_DEADLINE_MS: u64 = 10_000;
pub const MAX_REQUEST_DEADLINE_MS: u64 = 30_000;
pub const MAX_RESULT_BYTES: usize = 1024 * 1024;
pub const MAX_SUBSCRIPTIONS_PER_PAGE: usize = 8;
pub const MAX_MUTATIONS_PER_WINDOW: usize = 60;
pub const MUTATION_WINDOW_MS: u64 = 60_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationKind {
    Query,
    Mutation,
    Subscription,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdmissionDecision {
    Admit,
    RefuseUnboundPackIdentity,
    RefuseSubscriptionLimit,
    RefuseMutationRateLimit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResponseDecision {
    Deliver,
    RefuseDeadlineExceeded,
    RefuseResultTooLarge,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SandboxDbLimits {
    pub default_deadline_ms: u64,
    pub max_deadline_ms: u64,
    pub max_result_bytes: usize,
    pub max_subscriptions_per_page: usize,
    pub max_mutations_per_window: usize,
    pub mutation_window_ms: u64,
}

impl Default for SandboxDbLimits {
    fn default() -> Self {
        Self {
            default_deadline_ms: DEFAULT_REQUEST_DEADLINE_MS,
            max_deadline_ms: MAX_REQUEST_DEADLINE_MS,
            max_result_bytes: MAX_RESULT_BYTES,
            max_subscriptions_per_page: MAX_SUBSCRIPTIONS_PER_PAGE,
            max_mutations_per_window: MAX_MUTATIONS_PER_WINDOW,
            mutation_window_ms: MUTATION_WINDOW_MS,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SandboxDbBudgetError {
    #[error("sandbox database call requires a host-bound pack identity")]
    UnboundPackIdentity,
    #[error("page {page_id:?} reached the active subscription limit ({limit})")]
    SubscriptionLimitReached { page_id: String, limit: usize },
    #[error("page {page_id:?} exceeded the mutation rate limit ({limit} per {window_ms}ms)")]
    MutationRateLimited {
        page_id: String,
        limit: usize,
        window_ms: u64,
    },
    #[error("sandbox database request deadline must be greater than zero")]
    InvalidDeadline,
    #[error("subscriptions must be admitted with try_admit_subscription")]
    SubscriptionRequiresPermit,
    #[error(
        "sandbox database request exceeded its {deadline_ms}ms deadline ({elapsed_ms}ms elapsed)"
    )]
    DeadlineExceeded { deadline_ms: u64, elapsed_ms: u64 },
    #[error("sandbox database response of {result_bytes} bytes exceeds the {max_result_bytes}-byte limit")]
    ResultTooLarge {
        result_bytes: usize,
        max_result_bytes: usize,
    },
}

pub fn admit_operation_gate(
    operation: OperationKind,
    pack_bound: bool,
    subscription_slot_available: bool,
    mutation_rate_available: bool,
) -> AdmissionDecision {
    if !pack_bound {
        return AdmissionDecision::RefuseUnboundPackIdentity;
    }
    match operation {
        OperationKind::Query => AdmissionDecision::Admit,
        OperationKind::Subscription => {
            if subscription_slot_available {
                AdmissionDecision::Admit
            } else {
                AdmissionDecision::RefuseSubscriptionLimit
            }
        }
        OperationKind::Mutation => {
            if mutation_rate_available {
                AdmissionDecision::Admit
            } else {
                AdmissionDecision::RefuseMutationRateLimit
            }
        }
    }
}

pub fn resolve_deadline(default_ms: u64, max_ms: u64, requested_ms: Option<u64>) -> Option<u64> {
    if max_ms == 0 {
        return None;
    }
    match requested_ms {
        None => (default_ms > 0).then(|| default_ms.min(max_ms)),
        Some(0) => None,
        Some(requested) => Some(requested.min(max_ms)),
    }
}

/// Ordering: callers must pass timestamps sampled from a monotonic clock; using
/// `saturating_sub` matches Lean `Nat` subtraction even at `u64::MAX`.
pub fn in_mutation_window(window_ms: u64, now_ms: u64, timestamp_ms: u64) -> bool {
    window_ms > 0 && now_ms.saturating_sub(timestamp_ms) < window_ms
}

pub fn count_mutations_in_window(timestamps_ms: &[u64], window_ms: u64, now_ms: u64) -> usize {
    timestamps_ms
        .iter()
        .filter(|&&timestamp_ms| in_mutation_window(window_ms, now_ms, timestamp_ms))
        .count()
}

pub fn admit_operation(
    limits: &SandboxDbLimits,
    operation: OperationKind,
    pack_bound: bool,
    active_subscriptions: usize,
    recent_mutations_ms: &[u64],
    now_ms: u64,
) -> AdmissionDecision {
    let subscription_slot_available = active_subscriptions < limits.max_subscriptions_per_page;
    let mutation_count =
        count_mutations_in_window(recent_mutations_ms, limits.mutation_window_ms, now_ms);
    let mutation_rate_available =
        limits.mutation_window_ms > 0 && mutation_count < limits.max_mutations_per_window;
    admit_operation_gate(
        operation,
        pack_bound,
        subscription_slot_available,
        mutation_rate_available,
    )
}

pub fn admit_response(
    effective_deadline_ms: u64,
    max_result_bytes: usize,
    elapsed_ms: u64,
    result_bytes: usize,
) -> ResponseDecision {
    if effective_deadline_ms == 0 || elapsed_ms > effective_deadline_ms {
        ResponseDecision::RefuseDeadlineExceeded
    } else if result_bytes > max_result_bytes {
        ResponseDecision::RefuseResultTooLarge
    } else {
        ResponseDecision::Deliver
    }
}

pub fn admit_subscription_frame(max_result_bytes: usize, frame_bytes: usize) -> ResponseDecision {
    if frame_bytes > max_result_bytes {
        ResponseDecision::RefuseResultTooLarge
    } else {
        ResponseDecision::Deliver
    }
}

#[derive(Debug, Default)]
struct PageBudgetState {
    active_subscriptions: usize,
    recent_mutations_ms: VecDeque<u64>,
}

impl PageBudgetState {
    fn prune_mutations(&mut self, window_ms: u64, now_ms: u64) {
        self.recent_mutations_ms
            .retain(|&timestamp_ms| in_mutation_window(window_ms, now_ms, timestamp_ms));
    }

    fn is_idle(&self) -> bool {
        self.active_subscriptions == 0 && self.recent_mutations_ms.is_empty()
    }
}

/// Opaque admission token binding the resolved deadline, response cap, and
/// admission timestamp to the response check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdmittedGraphql {
    effective_deadline_ms: u64,
    max_result_bytes: usize,
    admitted_at_ms: u64,
}

impl AdmittedGraphql {
    pub fn effective_deadline_ms(&self) -> u64 {
        self.effective_deadline_ms
    }

    pub fn max_result_bytes(&self) -> usize {
        self.max_result_bytes
    }
}

/// RAII subscription slot; dropping releases the slot and reclaims idle page
/// state under the tracker lock.
#[must_use = "dropping a SubscriptionPermit immediately releases the subscription slot"]
pub struct SubscriptionPermit {
    page_id: String,
    max_result_bytes: usize,
    pages: Arc<Mutex<RapidHashMap<String, PageBudgetState>>>,
}

impl SubscriptionPermit {
    pub fn page_id(&self) -> &str {
        &self.page_id
    }

    pub fn check_frame(&self, frame_bytes: usize) -> Result<(), SandboxDbBudgetError> {
        match admit_subscription_frame(self.max_result_bytes, frame_bytes) {
            ResponseDecision::Deliver => Ok(()),
            ResponseDecision::RefuseResultTooLarge => Err(SandboxDbBudgetError::ResultTooLarge {
                result_bytes: frame_bytes,
                max_result_bytes: self.max_result_bytes,
            }),
            ResponseDecision::RefuseDeadlineExceeded => {
                Err(SandboxDbBudgetError::DeadlineExceeded {
                    deadline_ms: 0,
                    elapsed_ms: 0,
                })
            }
        }
    }
}

impl Drop for SubscriptionPermit {
    fn drop(&mut self) {
        let mut pages = self
            .pages
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(state) = pages.get_mut(&self.page_id) {
            state.active_subscriptions = state.active_subscriptions.saturating_sub(1);
            if state.is_idle() {
                pages.remove(&self.page_id);
            }
        }
    }
}

/// Host tracker enforcing per-page sandbox GraphQL and subscription budgets;
/// callers must cancel in-flight execution at `effective_deadline_ms()` and
/// bound streaming serialization before invoking `check_response`.
#[derive(Debug, Clone)]
pub struct PageDbBudgetTracker {
    limits: SandboxDbLimits,
    origin: Instant,
    pages: Arc<Mutex<RapidHashMap<String, PageBudgetState>>>,
}

impl Default for PageDbBudgetTracker {
    fn default() -> Self {
        Self::new(SandboxDbLimits::default())
    }
}

impl PageDbBudgetTracker {
    pub fn new(limits: SandboxDbLimits) -> Self {
        Self {
            limits,
            origin: Instant::now(),
            pages: Arc::new(Mutex::new(RapidHashMap::new())),
        }
    }

    pub fn limits(&self) -> SandboxDbLimits {
        self.limits
    }

    fn monotonic_now_ms(&self) -> u64 {
        u64::try_from(self.origin.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    pub fn active_subscriptions(&self, page_id: &str) -> usize {
        let pages = self
            .pages
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        pages
            .get(page_id)
            .map_or(0, |state| state.active_subscriptions)
    }

    pub fn tracked_pages(&self) -> usize {
        let pages = self
            .pages
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        pages.len()
    }

    pub fn sweep_expired_at(&self, now_ms: u64) {
        let mut pages = self
            .pages
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        sweep_expired_locked(&mut pages, self.limits.mutation_window_ms, now_ms);
    }

    pub fn try_admit_graphql(
        &self,
        page_id: &str,
        operation: OperationKind,
        pack_bound: bool,
        requested_deadline_ms: Option<u64>,
    ) -> Result<AdmittedGraphql, SandboxDbBudgetError> {
        self.admit_graphql_inner(page_id, operation, pack_bound, requested_deadline_ms, None)
    }

    pub fn try_admit_graphql_at(
        &self,
        page_id: &str,
        operation: OperationKind,
        pack_bound: bool,
        requested_deadline_ms: Option<u64>,
        now_ms: u64,
    ) -> Result<AdmittedGraphql, SandboxDbBudgetError> {
        self.admit_graphql_inner(
            page_id,
            operation,
            pack_bound,
            requested_deadline_ms,
            Some(now_ms),
        )
    }

    fn admit_graphql_inner(
        &self,
        page_id: &str,
        operation: OperationKind,
        pack_bound: bool,
        requested_deadline_ms: Option<u64>,
        explicit_now_ms: Option<u64>,
    ) -> Result<AdmittedGraphql, SandboxDbBudgetError> {
        if !pack_bound {
            return Err(SandboxDbBudgetError::UnboundPackIdentity);
        }
        if operation == OperationKind::Subscription {
            return Err(SandboxDbBudgetError::SubscriptionRequiresPermit);
        }
        let effective_deadline_ms = resolve_deadline(
            self.limits.default_deadline_ms,
            self.limits.max_deadline_ms,
            requested_deadline_ms,
        )
        .ok_or(SandboxDbBudgetError::InvalidDeadline)?;

        let mut pages = self
            .pages
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let now_ms = explicit_now_ms.unwrap_or_else(|| self.monotonic_now_ms());
        sweep_expired_locked(&mut pages, self.limits.mutation_window_ms, now_ms);

        let (active_subscriptions, recent) = match pages.get_mut(page_id) {
            Some(state) => (
                state.active_subscriptions,
                state.recent_mutations_ms.make_contiguous() as &[u64],
            ),
            None => (0, &[][..]),
        };
        let decision = admit_operation(
            &self.limits,
            operation,
            pack_bound,
            active_subscriptions,
            recent,
            now_ms,
        );
        match decision {
            AdmissionDecision::Admit => {
                if operation == OperationKind::Mutation {
                    pages
                        .entry(page_id.to_owned())
                        .or_default()
                        .recent_mutations_ms
                        .push_back(now_ms);
                }
                Ok(AdmittedGraphql {
                    effective_deadline_ms,
                    max_result_bytes: self.limits.max_result_bytes,
                    admitted_at_ms: now_ms,
                })
            }
            AdmissionDecision::RefuseUnboundPackIdentity => {
                Err(SandboxDbBudgetError::UnboundPackIdentity)
            }
            AdmissionDecision::RefuseMutationRateLimit => {
                Err(SandboxDbBudgetError::MutationRateLimited {
                    page_id: page_id.to_owned(),
                    limit: self.limits.max_mutations_per_window,
                    window_ms: self.limits.mutation_window_ms,
                })
            }
            AdmissionDecision::RefuseSubscriptionLimit => {
                Err(SandboxDbBudgetError::SubscriptionLimitReached {
                    page_id: page_id.to_owned(),
                    limit: self.limits.max_subscriptions_per_page,
                })
            }
        }
    }

    pub fn try_admit_subscription(
        &self,
        page_id: &str,
        pack_bound: bool,
    ) -> Result<SubscriptionPermit, SandboxDbBudgetError> {
        self.admit_subscription_inner(page_id, pack_bound, None)
    }

    pub fn try_admit_subscription_at(
        &self,
        page_id: &str,
        pack_bound: bool,
        now_ms: u64,
    ) -> Result<SubscriptionPermit, SandboxDbBudgetError> {
        self.admit_subscription_inner(page_id, pack_bound, Some(now_ms))
    }

    fn admit_subscription_inner(
        &self,
        page_id: &str,
        pack_bound: bool,
        explicit_now_ms: Option<u64>,
    ) -> Result<SubscriptionPermit, SandboxDbBudgetError> {
        if !pack_bound {
            return Err(SandboxDbBudgetError::UnboundPackIdentity);
        }
        let mut pages = self
            .pages
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let now_ms = explicit_now_ms.unwrap_or_else(|| self.monotonic_now_ms());
        sweep_expired_locked(&mut pages, self.limits.mutation_window_ms, now_ms);

        let (active_subscriptions, recent) = match pages.get_mut(page_id) {
            Some(state) => (
                state.active_subscriptions,
                state.recent_mutations_ms.make_contiguous() as &[u64],
            ),
            None => (0, &[][..]),
        };
        let decision = admit_operation(
            &self.limits,
            OperationKind::Subscription,
            pack_bound,
            active_subscriptions,
            recent,
            now_ms,
        );
        match decision {
            AdmissionDecision::Admit => {
                pages
                    .entry(page_id.to_owned())
                    .or_default()
                    .active_subscriptions += 1;
                Ok(SubscriptionPermit {
                    page_id: page_id.to_owned(),
                    max_result_bytes: self.limits.max_result_bytes,
                    pages: self.pages.clone(),
                })
            }
            AdmissionDecision::RefuseUnboundPackIdentity => {
                Err(SandboxDbBudgetError::UnboundPackIdentity)
            }
            AdmissionDecision::RefuseSubscriptionLimit => {
                Err(SandboxDbBudgetError::SubscriptionLimitReached {
                    page_id: page_id.to_owned(),
                    limit: self.limits.max_subscriptions_per_page,
                })
            }
            AdmissionDecision::RefuseMutationRateLimit => {
                Err(SandboxDbBudgetError::MutationRateLimited {
                    page_id: page_id.to_owned(),
                    limit: self.limits.max_mutations_per_window,
                    window_ms: self.limits.mutation_window_ms,
                })
            }
        }
    }

    pub fn check_response(
        &self,
        admitted: &AdmittedGraphql,
        result_bytes: usize,
    ) -> Result<(), SandboxDbBudgetError> {
        self.check_response_at(admitted, self.monotonic_now_ms(), result_bytes)
    }

    pub fn check_response_at(
        &self,
        admitted: &AdmittedGraphql,
        completed_at_ms: u64,
        result_bytes: usize,
    ) -> Result<(), SandboxDbBudgetError> {
        let elapsed_ms = completed_at_ms.saturating_sub(admitted.admitted_at_ms);
        match admit_response(
            admitted.effective_deadline_ms,
            admitted.max_result_bytes,
            elapsed_ms,
            result_bytes,
        ) {
            ResponseDecision::Deliver => Ok(()),
            ResponseDecision::RefuseDeadlineExceeded => {
                Err(SandboxDbBudgetError::DeadlineExceeded {
                    deadline_ms: admitted.effective_deadline_ms,
                    elapsed_ms,
                })
            }
            ResponseDecision::RefuseResultTooLarge => Err(SandboxDbBudgetError::ResultTooLarge {
                result_bytes,
                max_result_bytes: admitted.max_result_bytes,
            }),
        }
    }
}

fn sweep_expired_locked(
    pages: &mut RapidHashMap<String, PageBudgetState>,
    window_ms: u64,
    now_ms: u64,
) {
    pages.retain(|_, state| {
        state.prune_mutations(window_ms, now_ms);
        !state.is_idle()
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admit_operation_gate_matches_lean_cases() {
        gents_lean_vocab::families::pack_sandbox_db_budget_admit_operation_gate::replay::<
            AdmissionDecision,
            OperationKind,
        >(|input| {
            admit_operation_gate(
                input.operation,
                input.pack_bound,
                input.subscription_slot_available,
                input.mutation_rate_available,
            )
        });
    }

    #[test]
    fn sandbox_db_budget_deadline_matches_lean_cases() {
        use gents_lean_vocab::families::sandbox_db_budget_deadline as family;

        family::replay(|input| family::DeadlineOutput {
            effective_ms: resolve_deadline(input.default_ms, input.max_ms, input.requested_ms),
        });
    }

    #[test]
    fn sandbox_db_budget_admission_matches_lean_cases() {
        use gents_lean_vocab::families::sandbox_db_budget_admission as family;

        family::replay::<AdmissionDecision, OperationKind>(|input| {
            let limits = SandboxDbLimits {
                default_deadline_ms: input.limits.default_deadline_ms,
                max_deadline_ms: input.limits.max_deadline_ms,
                max_result_bytes: usize::try_from(input.limits.max_result_bytes).unwrap(),
                max_subscriptions_per_page: usize::try_from(
                    input.limits.max_subscriptions_per_page,
                )
                .unwrap(),
                max_mutations_per_window: usize::try_from(input.limits.max_mutations_per_window)
                    .unwrap(),
                mutation_window_ms: input.limits.mutation_window_ms,
            };
            let decision = admit_operation(
                &limits,
                input.operation,
                input.pack_bound,
                usize::try_from(input.active_subscriptions).unwrap(),
                &input.recent_mutations_ms,
                input.now_ms,
            );
            let mutations_in_window = count_mutations_in_window(
                &input.recent_mutations_ms,
                limits.mutation_window_ms,
                input.now_ms,
            ) as u64;
            family::AdmissionOutput {
                decision,
                mutations_in_window,
            }
        });
    }

    #[test]
    fn sandbox_db_budget_response_matches_lean_cases() {
        use gents_lean_vocab::families::sandbox_db_budget_response as family;

        family::replay::<ResponseDecision>(|input| family::ResponseOutput {
            decision: admit_response(
                input.effective_deadline_ms,
                usize::try_from(input.max_result_bytes).unwrap(),
                input.elapsed_ms,
                usize::try_from(input.result_bytes).unwrap(),
            ),
        });
    }

    #[test]
    fn sandbox_db_budget_subscription_frame_matches_lean_cases() {
        use gents_lean_vocab::families::sandbox_db_budget_subscription_frame as family;

        family::replay::<ResponseDecision>(|input| family::ResponseOutput {
            decision: admit_subscription_frame(
                usize::try_from(input.max_result_bytes).unwrap(),
                usize::try_from(input.frame_bytes).unwrap(),
            ),
        });
    }

    #[test]
    fn sandbox_db_budget_tracker_trace_matches_lean_cases() {
        use gents_lean_vocab::families::sandbox_db_budget_tracker_trace as family;

        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        enum TrackerStepKind {
            AdmitQuery,
            AdmitMutation,
            AdmitSubscription,
            ReleaseSubscription,
            SweepExpired,
        }

        let map_err = |error: SandboxDbBudgetError| match error {
            SandboxDbBudgetError::UnboundPackIdentity => {
                AdmissionDecision::RefuseUnboundPackIdentity
            }
            SandboxDbBudgetError::SubscriptionLimitReached { .. } => {
                AdmissionDecision::RefuseSubscriptionLimit
            }
            SandboxDbBudgetError::MutationRateLimited { .. } => {
                AdmissionDecision::RefuseMutationRateLimit
            }
            other => panic!("unexpected tracker budget error: {other}"),
        };

        family::replay::<AdmissionDecision, TrackerStepKind>(|input| {
            let limits = SandboxDbLimits {
                default_deadline_ms: input.limits.default_deadline_ms,
                max_deadline_ms: input.limits.max_deadline_ms,
                max_result_bytes: usize::try_from(input.limits.max_result_bytes).unwrap(),
                max_subscriptions_per_page: usize::try_from(
                    input.limits.max_subscriptions_per_page,
                )
                .unwrap(),
                max_mutations_per_window: usize::try_from(input.limits.max_mutations_per_window)
                    .unwrap(),
                mutation_window_ms: input.limits.mutation_window_ms,
            };
            let tracker = PageDbBudgetTracker::new(limits);
            let mut permits: RapidHashMap<String, Vec<SubscriptionPermit>> = RapidHashMap::new();
            let mut observations = Vec::with_capacity(input.steps.len());

            for step in &input.steps {
                let decision = match step.kind {
                    TrackerStepKind::AdmitQuery => match tracker.try_admit_graphql_at(
                        &step.page_id,
                        OperationKind::Query,
                        step.pack_bound,
                        None,
                        step.now_ms,
                    ) {
                        Ok(_) => AdmissionDecision::Admit,
                        Err(error) => map_err(error),
                    },
                    TrackerStepKind::AdmitMutation => match tracker.try_admit_graphql_at(
                        &step.page_id,
                        OperationKind::Mutation,
                        step.pack_bound,
                        None,
                        step.now_ms,
                    ) {
                        Ok(_) => AdmissionDecision::Admit,
                        Err(error) => map_err(error),
                    },
                    TrackerStepKind::AdmitSubscription => {
                        match tracker.try_admit_subscription_at(
                            &step.page_id,
                            step.pack_bound,
                            step.now_ms,
                        ) {
                            Ok(permit) => {
                                permits
                                    .entry(step.page_id.clone())
                                    .or_default()
                                    .push(permit);
                                AdmissionDecision::Admit
                            }
                            Err(error) => map_err(error),
                        }
                    }
                    TrackerStepKind::ReleaseSubscription => {
                        if let Some(held) = permits.get_mut(&step.page_id) {
                            let _ = held.pop();
                        }
                        AdmissionDecision::Admit
                    }
                    TrackerStepKind::SweepExpired => {
                        tracker.sweep_expired_at(step.now_ms);
                        AdmissionDecision::Admit
                    }
                };
                observations.push(family::TrackerStepObservation {
                    decision,
                    page_active_subscriptions: tracker.active_subscriptions(&step.page_id) as u64,
                    tracked_pages: tracker.tracked_pages() as u64,
                });
            }
            family::TrackerTraceOutput { observations }
        });
    }

    #[test]
    fn tracker_enforces_per_page_limits_precedence_and_reclaims_expired_pages() {
        let tracker = PageDbBudgetTracker::new(SandboxDbLimits {
            default_deadline_ms: 5_000,
            max_deadline_ms: 10_000,
            max_result_bytes: 512,
            max_subscriptions_per_page: 2,
            max_mutations_per_window: 2,
            mutation_window_ms: 1_000,
        });

        assert!(matches!(
            tracker.try_admit_graphql_at(
                "page/notes",
                OperationKind::Subscription,
                false,
                Some(0),
                1_000
            ),
            Err(SandboxDbBudgetError::UnboundPackIdentity)
        ));
        assert!(matches!(
            tracker.try_admit_subscription_at("page/notes", false, 1_000),
            Err(SandboxDbBudgetError::UnboundPackIdentity)
        ));

        let permit_a = tracker
            .try_admit_subscription_at("page/notes", true, 1_000)
            .unwrap();
        let permit_b = tracker
            .try_admit_subscription_at("page/notes", true, 1_000)
            .unwrap();
        assert_eq!(permit_a.page_id(), "page/notes");
        assert_eq!(tracker.active_subscriptions("page/notes"), 2);
        permit_a.check_frame(512).unwrap();
        assert!(matches!(
            permit_a.check_frame(513),
            Err(SandboxDbBudgetError::ResultTooLarge {
                result_bytes: 513,
                max_result_bytes: 512
            })
        ));
        assert!(matches!(
            tracker.try_admit_subscription_at("page/notes", true, 1_000),
            Err(SandboxDbBudgetError::SubscriptionLimitReached { limit: 2, .. })
        ));
        let other_page_permit = tracker
            .try_admit_subscription_at("page/calendar", true, 1_000)
            .unwrap();
        assert_eq!(tracker.active_subscriptions("page/calendar"), 1);

        drop(permit_a);
        assert_eq!(tracker.active_subscriptions("page/notes"), 1);
        let permit_c = tracker
            .try_admit_subscription_at("page/notes", true, 1_000)
            .unwrap();
        assert_eq!(tracker.active_subscriptions("page/notes"), 2);
        drop(permit_b);
        drop(permit_c);
        drop(other_page_permit);
        assert_eq!(tracker.active_subscriptions("page/notes"), 0);
        assert_eq!(tracker.tracked_pages(), 0);

        let admitted = tracker
            .try_admit_graphql_at(
                "page/notes",
                OperationKind::Mutation,
                true,
                Some(20_000),
                1_000,
            )
            .unwrap();
        assert_eq!(admitted.effective_deadline_ms(), 10_000);
        assert_eq!(admitted.max_result_bytes(), 512);
        tracker
            .try_admit_graphql_at("page/notes", OperationKind::Mutation, true, None, 1_200)
            .unwrap();
        assert!(matches!(
            tracker.try_admit_graphql_at("page/notes", OperationKind::Mutation, true, None, 1_999),
            Err(SandboxDbBudgetError::MutationRateLimited {
                limit: 2,
                window_ms: 1_000,
                ..
            })
        ));
        tracker
            .try_admit_graphql_at("page/notes", OperationKind::Query, true, None, 1_999)
            .unwrap();
        tracker
            .try_admit_graphql_at("page/notes", OperationKind::Mutation, true, None, 2_000)
            .unwrap();

        tracker
            .try_admit_graphql_at("page/ephemeral", OperationKind::Mutation, true, None, 2_000)
            .unwrap();
        assert_eq!(tracker.tracked_pages(), 2);
        tracker
            .try_admit_graphql_at("page/other", OperationKind::Query, true, None, 3_500)
            .unwrap();
        assert_eq!(tracker.tracked_pages(), 0);

        tracker.check_response_at(&admitted, 11_000, 512).unwrap();
        assert!(matches!(
            tracker.check_response_at(&admitted, 11_001, 100),
            Err(SandboxDbBudgetError::DeadlineExceeded {
                deadline_ms: 10_000,
                elapsed_ms: 10_001
            })
        ));
        assert!(matches!(
            tracker.check_response_at(&admitted, 1_100, 513),
            Err(SandboxDbBudgetError::ResultTooLarge {
                result_bytes: 513,
                max_result_bytes: 512
            })
        ));
    }

    #[test]
    fn tracker_handles_concurrent_subscription_and_mutation_contention() {
        let tracker = PageDbBudgetTracker::new(SandboxDbLimits {
            default_deadline_ms: 5_000,
            max_deadline_ms: 10_000,
            max_result_bytes: 1024,
            max_subscriptions_per_page: 4,
            max_mutations_per_window: 5,
            mutation_window_ms: 60_000,
        });
        let barrier = Arc::new(std::sync::Barrier::new(8));
        let mut handles = Vec::new();
        for _ in 0..8 {
            let tracker = tracker.clone();
            let barrier = barrier.clone();
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                let sub = tracker.try_admit_subscription("page/shared", true);
                let mut_ok = tracker
                    .try_admit_graphql("page/shared", OperationKind::Mutation, true, None)
                    .is_ok();
                barrier.wait();
                let sub_ok = sub.is_ok();
                drop(sub);
                (sub_ok, mut_ok)
            }));
        }
        let mut admitted_subs = 0usize;
        let mut admitted_muts = 0usize;
        for handle in handles {
            let (sub_ok, mut_ok) = handle.join().unwrap();
            admitted_subs += usize::from(sub_ok);
            admitted_muts += usize::from(mut_ok);
        }
        assert_eq!(admitted_subs, 4);
        assert_eq!(admitted_muts, 5);
        assert_eq!(tracker.active_subscriptions("page/shared"), 0);
    }
}
