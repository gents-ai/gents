use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::templates::{to_replication_filters, PairingFilters};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PairingDesired {
    pub replicator_addresses: BTreeSet<String>,
    #[serde(default)]
    pub replicator_collections: BTreeSet<String>,
    #[serde(default)]
    pub replicator_filter: PairingFilters,
    #[serde(default)]
    pub template_ids: BTreeSet<String>,
}

impl PairingDesired {
    pub fn has_wiring(&self) -> bool {
        !self.replicator_addresses.is_empty()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PairingActual {
    pub replicator_addresses: BTreeSet<String>,
    #[serde(default)]
    pub replicator_collections: BTreeMap<String, BTreeSet<String>>,
    #[serde(default)]
    pub replicator_filters: BTreeMap<String, defra_p2p_adapter::ReplicationFilters>,
    /// Unknown filters do not cause repeated reinstalls, but cannot certify a
    /// scoped route as matching.
    #[serde(default)]
    pub replicator_filters_unobserved: BTreeSet<String>,
    /// Keep the durable route key alongside transport-reported addresses to
    /// adopt restored peers without accepting stale ticket projections.
    #[serde(default)]
    pub replicator_observed_addresses: BTreeMap<String, BTreeSet<String>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PairingApplied {
    pub replicator_addresses: BTreeSet<String>,
    #[serde(default)]
    pub replicator_filter: PairingFilters,
}

impl PairingApplied {
    pub fn is_empty(&self) -> bool {
        self.replicator_addresses.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffOp {
    InstallReplicator(String),
    /// Removes only the collections the reconciler owns on the route.
    WithdrawReplicator(String),
    /// Removes the route with every collection it carries.
    TeardownReplicator(String),
}

impl DiffOp {
    pub fn address(&self) -> &str {
        match self {
            Self::InstallReplicator(address)
            | Self::WithdrawReplicator(address)
            | Self::TeardownReplicator(address) => address,
        }
    }
}

/// The collections of a live route the reconciler owns: the desired ones and
/// every managed one. Whatever else the route carries was added through the
/// database's native replication and is neither drift nor removed while the
/// peer stays desired.
pub(super) fn owned(
    managed: &dyn Fn(&str) -> bool,
    desired: &PairingDesired,
    collection: &str,
) -> bool {
    managed(collection) || desired.replicator_collections.contains(collection)
}

fn route_peer(address: &str) -> Option<String> {
    super::TransportEndpoint::parse_observed(address.to_string())
        .ok()
        .map(|endpoint| endpoint.peer_id().to_string())
}

pub fn compute_owned_pairing_diff(
    managed: &dyn Fn(&str) -> bool,
    desired: &PairingDesired,
    actual: &PairingActual,
    applied: &PairingApplied,
) -> Vec<DiffOp> {
    let mut ops = Vec::new();
    let filter_changed = desired.replicator_filter != applied.replicator_filter;
    let desired_live_filters = to_replication_filters(&desired.replicator_filter).ok();
    let desired_peers = desired
        .replicator_addresses
        .iter()
        .filter_map(|address| route_peer(address))
        .collect::<BTreeSet<_>>();
    for r in applied
        .replicator_addresses
        .difference(&desired.replicator_addresses)
    {
        if route_peer(r).is_some_and(|peer| desired_peers.contains(&peer)) {
            ops.push(DiffOp::WithdrawReplicator(r.clone()));
        } else {
            ops.push(DiffOp::TeardownReplicator(r.clone()));
        }
    }
    for r in actual
        .replicator_addresses
        .intersection(&applied.replicator_addresses)
        .filter(|r| desired.replicator_addresses.contains(*r))
    {
        let collections_changed = actual.replicator_collections.get(r).is_some_and(|carried| {
            !carried
                .iter()
                .filter(|collection| owned(managed, desired, collection))
                .eq(desired.replicator_collections.iter())
        });
        let live_filter_changed = if actual.replicator_filters_unobserved.contains(r) {
            !desired.replicator_filter.is_empty()
        } else {
            actual
                .replicator_filters
                .get(r)
                .map(|filters| {
                    let owned_filters = filters
                        .iter()
                        .filter(|(collection, _)| owned(managed, desired, collection))
                        .map(|(collection, filter)| (collection.clone(), filter.clone()))
                        .collect();
                    desired_live_filters.as_ref().is_none_or(|desired| {
                        !replication_filters_equivalent(desired, &owned_filters)
                    })
                })
                .unwrap_or(!desired.replicator_filter.is_empty())
        };
        let endpoint_changed =
            actual
                .replicator_observed_addresses
                .get(r)
                .is_some_and(|observed| {
                    observed.len() != 1
                        || observed
                            .iter()
                            .any(|address| !transport_addresses_equivalent(address, r))
                });
        if filter_changed || live_filter_changed || collections_changed || endpoint_changed {
            ops.push(DiffOp::WithdrawReplicator(r.clone()));
            ops.push(DiffOp::InstallReplicator(r.clone()));
        }
    }
    for r in desired
        .replicator_addresses
        .difference(&actual.replicator_addresses)
    {
        ops.push(DiffOp::InstallReplicator(r.clone()));
    }
    ops
}

pub fn owned_pairing_live_matches(
    managed: &dyn Fn(&str) -> bool,
    desired: &PairingDesired,
    actual: &PairingActual,
    applied: &PairingApplied,
) -> bool {
    compute_owned_pairing_diff(managed, desired, actual, applied).is_empty()
        && (desired.replicator_filter.is_empty()
            || desired
                .replicator_addresses
                .iter()
                .all(|address| !actual.replicator_filters_unobserved.contains(address)))
}

fn replication_filters_equivalent(
    desired: &defra_p2p_adapter::ReplicationFilters,
    live: &defra_p2p_adapter::ReplicationFilters,
) -> bool {
    desired.len() == live.len()
        && desired.iter().all(|(collection, desired_filter)| {
            live.get(collection).is_some_and(|live_filter| {
                replication_filter_equivalent(desired_filter, live_filter)
            })
        })
}

fn replication_filter_equivalent(
    left: &defra_p2p_adapter::ReplicationFilter,
    right: &defra_p2p_adapter::ReplicationFilter,
) -> bool {
    if left == right {
        return true;
    }
    matches!(
        (scalar_equality(left), scalar_equality(right)),
        (Some(left), Some(right)) if left == right
    )
}

fn scalar_equality(
    filter: &defra_p2p_adapter::ReplicationFilter,
) -> Option<(&str, &serde_json::Value)> {
    if filter.conditions.is_none() && !filter.field.is_empty() {
        return Some((&filter.field, &filter.value));
    }
    let conditions = filter.conditions.as_ref()?;
    if conditions.len() != 1 {
        return None;
    }
    let (field, operation) = conditions.iter().next()?;
    let operation = operation.as_object()?;
    if operation.len() != 1 {
        return None;
    }
    operation.get("_eq").map(|value| (field.as_str(), value))
}

fn transport_addresses_equivalent(left: &str, right: &str) -> bool {
    if left == right {
        return true;
    }
    match (
        super::TransportEndpoint::parse_observed(left.to_string()),
        super::TransportEndpoint::parse_observed(right.to_string()),
    ) {
        (Ok(left), Ok(right)) => left.equivalent_to(&right),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use gents_lean_vocab::families::pairing_owned_diff_cases as family;

    use super::super::templates::{equality_filter, filter_conditions};
    use super::*;

    #[derive(Debug, Clone, Copy, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum LiveForm {
        Scalar,
        Predicate,
    }

    #[derive(Debug, Clone, Copy, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum OpKind {
        Install,
        Withdraw,
        Teardown,
    }

    fn texts(addresses: &[family::Address]) -> BTreeSet<String> {
        addresses
            .iter()
            .map(|address| address.text.clone())
            .collect()
    }

    fn filters(scopes: &[family::Scope]) -> PairingFilters {
        scopes
            .iter()
            .map(|scope| {
                (
                    scope.collection.clone(),
                    equality_filter(&scope.field, &scope.value),
                )
            })
            .collect()
    }

    fn reported(live: &family::LiveScope<LiveForm>) -> defra_p2p_adapter::ReplicationFilter {
        let scope = &live.scope;
        match live.form {
            LiveForm::Scalar => defra_p2p_adapter::ReplicationFilter::eq(
                scope.field.as_str(),
                serde_json::Value::String(scope.value.clone()),
            ),
            LiveForm::Predicate => defra_p2p_adapter::ReplicationFilter::predicate(
                filter_conditions(&equality_filter(&scope.field, &scope.value))
                    .expect("an equality scope has conditions"),
            ),
        }
    }

    #[test]
    fn owned_pairing_diff_matches_lean() {
        family::replay::<LiveForm, OpKind>(|input| {
            let desired = PairingDesired {
                replicator_addresses: texts(&input.desired.routes),
                replicator_collections: input.desired.collections.iter().cloned().collect(),
                replicator_filter: filters(&input.desired.filter),
                template_ids: BTreeSet::new(),
            };
            let applied = PairingApplied {
                replicator_addresses: texts(&input.applied.routes),
                replicator_filter: filters(&input.applied.filter),
            };
            let mut actual = PairingActual::default();
            for route in &input.live {
                let address = route.address.text.clone();
                actual.replicator_addresses.insert(address.clone());
                if let Some(collections) = &route.collections {
                    actual
                        .replicator_collections
                        .insert(address.clone(), collections.iter().cloned().collect());
                }
                if route.filter_unobserved {
                    actual.replicator_filters_unobserved.insert(address.clone());
                }
                if let Some(scopes) = &route.filter {
                    actual.replicator_filters.insert(
                        address.clone(),
                        scopes
                            .iter()
                            .map(|live| (live.scope.collection.clone(), reported(live)))
                            .collect(),
                    );
                }
                if let Some(observed) = &route.observed {
                    actual
                        .replicator_observed_addresses
                        .insert(address, texts(observed));
                }
            }
            let managed = |collection: &str| input.managed.iter().any(|name| name == collection);
            family::Output {
                ops: compute_owned_pairing_diff(&managed, &desired, &actual, &applied)
                    .into_iter()
                    .map(|op| {
                        let (kind, address) = match op {
                            DiffOp::InstallReplicator(address) => (OpKind::Install, address),
                            DiffOp::WithdrawReplicator(address) => (OpKind::Withdraw, address),
                            DiffOp::TeardownReplicator(address) => (OpKind::Teardown, address),
                        };
                        family::Op { kind, address }
                    })
                    .collect(),
                live_matches: owned_pairing_live_matches(&managed, &desired, &actual, &applied),
            }
        });
    }

    fn pending_installs(
        state: &gents_lean_vocab::families::contracts_pairing_reconcile_projection::PairingStateWire,
    ) -> Vec<String> {
        compute_owned_pairing_diff(
            &gents_protocol::peer_schema::is_managed_collection,
            &PairingDesired {
                replicator_addresses: state.desired_replicators.iter().cloned().collect(),
                ..Default::default()
            },
            &PairingActual {
                replicator_addresses: state.actual_replicators.iter().cloned().collect(),
                ..Default::default()
            },
            &PairingApplied::default(),
        )
        .into_iter()
        .map(|op| match op {
            DiffOp::InstallReplicator(address) => address,
            DiffOp::WithdrawReplicator(address) | DiffOp::TeardownReplicator(address) => {
                panic!("a sampled state never owns a route to remove: {address}")
            }
        })
        .collect()
    }

    #[test]
    fn generated_pairing_reconcile_cases_drive_production_projector() {
        gents_lean_vocab::families::contracts_pairing_reconcile_projection::replay(|sample| {
            let before_pending = pending_installs(&sample.before);
            let after_pending = pending_installs(&sample.after);
            for (state, pending) in [
                (&sample.before, &before_pending),
                (&sample.after, &after_pending),
            ] {
                if state.connected {
                    assert_eq!(
                        pending.is_empty(),
                        state.converged,
                        "{}: resource completion",
                        sample.name
                    );
                }
            }
            Some(
                gents_lean_vocab::families::contracts_pairing_reconcile_projection::PairingSampleProjection {
                    before_pending,
                    after_pending,
                },
            )
        });
    }
}
