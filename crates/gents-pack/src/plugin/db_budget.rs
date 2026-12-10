//! Host-enforced resource limits for pack page/plugin direct DefraDB GraphQL
//! and subscription calls (Lean `Pack.SandboxDbBudget`).

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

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

/// Pure finite admission gate matching Lean `Pack.SandboxDbBudget.admitOperationGate`.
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

/// Resolves the effective request deadline in milliseconds (Lean
/// `Pack.SandboxDbBudget.resolveDeadline`).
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

/// Whether `timestamp_ms` still falls inside the sliding window of length
/// `window_ms` at `now_ms` (Lean `Pack.SandboxDbBudget.inMutationWindow`).
pub fn in_mutation_window(window_ms: u64, now_ms: u64, timestamp_ms: u64) -> bool {
    window_ms > 0 && now_ms < timestamp_ms.saturating_add(window_ms)
}

/// Number of recorded mutations active inside the sliding window at `now_ms`
/// (Lean `Pack.SandboxDbBudget.countMutationsInWindow`).
pub fn count_mutations_in_window(timestamps_ms: &[u64], window_ms: u64, now_ms: u64) -> usize {
    timestamps_ms
        .iter()
        .filter(|&&timestamp_ms| in_mutation_window(window_ms, now_ms, timestamp_ms))
        .count()
}

/// Decides whether a sandbox operation is admitted against host-enforced limits
/// (Lean `Pack.SandboxDbBudget.admitOperation`).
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
    let mutation_rate_available = mutation_count < limits.max_mutations_per_window;
    admit_operation_gate(
        operation,
        pack_bound,
        subscription_slot_available,
        mutation_rate_available,
    )
}

/// Decides whether a completed response or subscription frame may be delivered
/// (Lean `Pack.SandboxDbBudget.admitResponse`).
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdmittedGraphql {
    pub effective_deadline_ms: u64,
    pub max_result_bytes: usize,
}

/// RAII subscription slot held for the lifetime of an active sandbox page
/// subscription; dropping it frees the slot immediately.
pub struct SubscriptionPermit {
    page_id: String,
    pages: Arc<Mutex<RapidHashMap<String, PageBudgetState>>>,
}

impl SubscriptionPermit {
    pub fn page_id(&self) -> &str {
        &self.page_id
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

/// Stateful per-page tracker enforcing host sandbox GraphQL and subscription
/// budgets across concurrent pages.
#[derive(Debug, Clone)]
pub struct PageDbBudgetTracker {
    limits: SandboxDbLimits,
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
            pages: Arc::new(Mutex::new(RapidHashMap::new())),
        }
    }

    pub fn limits(&self) -> SandboxDbLimits {
        self.limits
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

    /// Admits a one-shot GraphQL query or mutation for `page_id`, resolving its
    /// effective deadline and recording the mutation timestamp on admission.
    pub fn try_admit_graphql(
        &self,
        page_id: &str,
        operation: OperationKind,
        pack_bound: bool,
        requested_deadline_ms: Option<u64>,
        now_ms: u64,
    ) -> Result<AdmittedGraphql, SandboxDbBudgetError> {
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
        let state = pages.entry(page_id.to_owned()).or_default();
        state.prune_mutations(self.limits.mutation_window_ms, now_ms);
        let recent = state.recent_mutations_ms.make_contiguous();
        let decision = admit_operation(
            &self.limits,
            operation,
            pack_bound,
            state.active_subscriptions,
            recent,
            now_ms,
        );
        match decision {
            AdmissionDecision::Admit => {
                if operation == OperationKind::Mutation {
                    state.recent_mutations_ms.push_back(now_ms);
                } else if state.is_idle() {
                    pages.remove(page_id);
                }
                Ok(AdmittedGraphql {
                    effective_deadline_ms,
                    max_result_bytes: self.limits.max_result_bytes,
                })
            }
            AdmissionDecision::RefuseUnboundPackIdentity => {
                if state.is_idle() {
                    pages.remove(page_id);
                }
                Err(SandboxDbBudgetError::UnboundPackIdentity)
            }
            AdmissionDecision::RefuseMutationRateLimit => {
                if state.is_idle() {
                    pages.remove(page_id);
                }
                Err(SandboxDbBudgetError::MutationRateLimited {
                    page_id: page_id.to_owned(),
                    limit: self.limits.max_mutations_per_window,
                    window_ms: self.limits.mutation_window_ms,
                })
            }
            AdmissionDecision::RefuseSubscriptionLimit => {
                unreachable!("subscriptions are rejected before admit_operation")
            }
        }
    }

    /// Admits a new concurrent subscription for `page_id` and returns an RAII
    /// permit that releases the slot on drop.
    pub fn try_admit_subscription(
        &self,
        page_id: &str,
        pack_bound: bool,
        now_ms: u64,
    ) -> Result<SubscriptionPermit, SandboxDbBudgetError> {
        let mut pages = self
            .pages
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let state = pages.entry(page_id.to_owned()).or_default();
        state.prune_mutations(self.limits.mutation_window_ms, now_ms);
        let recent = state.recent_mutations_ms.make_contiguous();
        let decision = admit_operation(
            &self.limits,
            OperationKind::Subscription,
            pack_bound,
            state.active_subscriptions,
            recent,
            now_ms,
        );
        match decision {
            AdmissionDecision::Admit => {
                state.active_subscriptions += 1;
                Ok(SubscriptionPermit {
                    page_id: page_id.to_owned(),
                    pages: self.pages.clone(),
                })
            }
            AdmissionDecision::RefuseUnboundPackIdentity => {
                if state.is_idle() {
                    pages.remove(page_id);
                }
                Err(SandboxDbBudgetError::UnboundPackIdentity)
            }
            AdmissionDecision::RefuseSubscriptionLimit => {
                if state.is_idle() {
                    pages.remove(page_id);
                }
                Err(SandboxDbBudgetError::SubscriptionLimitReached {
                    page_id: page_id.to_owned(),
                    limit: self.limits.max_subscriptions_per_page,
                })
            }
            AdmissionDecision::RefuseMutationRateLimit => {
                unreachable!("subscriptions do not consume mutation rate budget")
            }
        }
    }

    /// Checks a completed response or subscription payload against the
    /// effective deadline and result byte cap.
    pub fn check_response(
        &self,
        effective_deadline_ms: u64,
        elapsed_ms: u64,
        result_bytes: usize,
    ) -> Result<(), SandboxDbBudgetError> {
        match admit_response(
            effective_deadline_ms,
            self.limits.max_result_bytes,
            elapsed_ms,
            result_bytes,
        ) {
            ResponseDecision::Deliver => Ok(()),
            ResponseDecision::RefuseDeadlineExceeded => {
                Err(SandboxDbBudgetError::DeadlineExceeded {
                    deadline_ms: effective_deadline_ms,
                    elapsed_ms,
                })
            }
            ResponseDecision::RefuseResultTooLarge => Err(SandboxDbBudgetError::ResultTooLarge {
                result_bytes,
                max_result_bytes: self.limits.max_result_bytes,
            }),
        }
    }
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
    fn tracker_enforces_per_page_subscriptions_mutations_and_response_caps() {
        let tracker = PageDbBudgetTracker::new(SandboxDbLimits {
            default_deadline_ms: 5_000,
            max_deadline_ms: 10_000,
            max_result_bytes: 512,
            max_subscriptions_per_page: 2,
            max_mutations_per_window: 2,
            mutation_window_ms: 1_000,
        });

        // Unbound calls fail closed.
        assert!(matches!(
            tracker.try_admit_graphql("page/notes", OperationKind::Query, false, None, 1_000),
            Err(SandboxDbBudgetError::UnboundPackIdentity)
        ));
        assert!(matches!(
            tracker.try_admit_subscription("page/notes", false, 1_000),
            Err(SandboxDbBudgetError::UnboundPackIdentity)
        ));

        // Per-page subscription permits are capped and freed on drop, isolated across pages.
        let permit_a = tracker
            .try_admit_subscription("page/notes", true, 1_000)
            .unwrap();
        let permit_b = tracker
            .try_admit_subscription("page/notes", true, 1_000)
            .unwrap();
        assert_eq!(permit_a.page_id(), "page/notes");
        assert_eq!(tracker.active_subscriptions("page/notes"), 2);
        assert!(matches!(
            tracker.try_admit_subscription("page/notes", true, 1_000),
            Err(SandboxDbBudgetError::SubscriptionLimitReached { limit: 2, .. })
        ));
        let other_page_permit = tracker
            .try_admit_subscription("page/calendar", true, 1_000)
            .unwrap();
        assert_eq!(tracker.active_subscriptions("page/calendar"), 1);

        drop(permit_a);
        assert_eq!(tracker.active_subscriptions("page/notes"), 1);
        let permit_c = tracker
            .try_admit_subscription("page/notes", true, 1_000)
            .unwrap();
        assert_eq!(tracker.active_subscriptions("page/notes"), 2);
        drop(permit_b);
        drop(permit_c);
        drop(other_page_permit);
        assert_eq!(tracker.active_subscriptions("page/notes"), 0);

        // Mutations enforce sliding-window rate limit without blocking queries.
        let admitted = tracker
            .try_admit_graphql(
                "page/notes",
                OperationKind::Mutation,
                true,
                Some(20_000),
                1_000,
            )
            .unwrap();
        assert_eq!(admitted.effective_deadline_ms, 10_000);
        assert_eq!(admitted.max_result_bytes, 512);
        tracker
            .try_admit_graphql("page/notes", OperationKind::Mutation, true, None, 1_200)
            .unwrap();
        assert!(matches!(
            tracker.try_admit_graphql("page/notes", OperationKind::Mutation, true, None, 1_999),
            Err(SandboxDbBudgetError::MutationRateLimited {
                limit: 2,
                window_ms: 1_000,
                ..
            })
        ));
        // Queries stay admitted even while mutations are rate-limited.
        tracker
            .try_admit_graphql("page/notes", OperationKind::Query, true, None, 1_999)
            .unwrap();
        // Once the first mutation expires at t=2_000, another mutation succeeds.
        tracker
            .try_admit_graphql("page/notes", OperationKind::Mutation, true, None, 2_000)
            .unwrap();

        // Response checks enforce deadline and size cap.
        tracker.check_response(5_000, 5_000, 512).unwrap();
        assert!(matches!(
            tracker.check_response(5_000, 5_001, 100),
            Err(SandboxDbBudgetError::DeadlineExceeded {
                deadline_ms: 5_000,
                elapsed_ms: 5_001
            })
        ));
        assert!(matches!(
            tracker.check_response(5_000, 100, 513),
            Err(SandboxDbBudgetError::ResultTooLarge {
                result_bytes: 513,
                max_result_bytes: 512
            })
        ));
    }
}
