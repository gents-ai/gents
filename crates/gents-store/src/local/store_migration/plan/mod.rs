use serde::{Deserialize, Serialize};

use super::{
    change_rule, policy_transition, AcpProvider, ChangeHandling, ChangeKind, MigrationSigner,
    PolicyTransitionPlan,
};

mod transforms;
pub use transforms::{
    normalize_in_flight_request, normalize_request_row, plan_data_transforms,
    validate_request_input, DataTransform, NormalizedRequest, RequestLifecycle,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpgradeStrategy {
    CopyAndPatch,
    RebuildAndReplay,
    Forbidden,
}

pub fn compose_strategy(a: UpgradeStrategy, b: UpgradeStrategy) -> UpgradeStrategy {
    match (a, b) {
        (UpgradeStrategy::Forbidden, _) | (_, UpgradeStrategy::Forbidden) => {
            UpgradeStrategy::Forbidden
        }
        (UpgradeStrategy::RebuildAndReplay, _) | (_, UpgradeStrategy::RebuildAndReplay) => {
            UpgradeStrategy::RebuildAndReplay
        }
        (UpgradeStrategy::CopyAndPatch, UpgradeStrategy::CopyAndPatch) => {
            UpgradeStrategy::CopyAndPatch
        }
    }
}

pub fn required_signer_of_strategy(strategy: UpgradeStrategy) -> MigrationSigner {
    match strategy {
        UpgradeStrategy::CopyAndPatch => MigrationSigner::Node,
        UpgradeStrategy::RebuildAndReplay => MigrationSigner::User,
        UpgradeStrategy::Forbidden => MigrationSigner::None,
    }
}

pub fn signer_satisfied(required: MigrationSigner, user_key_available: bool) -> bool {
    match required {
        MigrationSigner::None => false,
        MigrationSigner::Node => true,
        MigrationSigner::User => user_key_available,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpgradeEdge {
    pub from_lineage: u64,
    pub to_lineage: u64,
    pub from_contract: u64,
    pub to_contract: u64,
    pub change_kind: ChangeKind,
    pub policy_id_changed: bool,
    pub resource_changed: bool,
    pub same_policy_id_rules_changed: bool,
    pub rewrites_inline_blobs_to_refs: bool,
    pub moves_external_import_cursor: bool,
    pub drops_retired_collections: bool,
}

impl UpgradeEdge {
    pub fn strategy(&self) -> UpgradeStrategy {
        let rule = change_rule(self.change_kind);
        match rule.handling {
            ChangeHandling::Forbidden | ChangeHandling::InPlaceOnBoot => UpgradeStrategy::Forbidden,
            ChangeHandling::StagedMigration => {
                if self.policy_id_changed
                    || self.resource_changed
                    || self.same_policy_id_rules_changed
                    || self.rewrites_inline_blobs_to_refs
                    || self.moves_external_import_cursor
                    || self.drops_retired_collections
                    || rule.signer == MigrationSigner::User
                {
                    UpgradeStrategy::RebuildAndReplay
                } else {
                    UpgradeStrategy::CopyAndPatch
                }
            }
        }
    }

    pub fn is_valid(&self) -> bool {
        self.from_lineage < self.to_lineage
            && self.from_contract > 0
            && self.from_contract <= self.to_contract
            && self.strategy() != UpgradeStrategy::Forbidden
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpgradePlan {
    pub from_lineage: u64,
    pub to_lineage: u64,
    pub from_contract: u64,
    pub to_contract: u64,
    pub strategy: UpgradeStrategy,
    pub signer: MigrationSigner,
    pub policy_plan: PolicyTransitionPlan,
    pub rewrites_inline_blobs_to_refs: bool,
    pub moves_external_import_cursor: bool,
    pub drops_retired_collections: bool,
    pub step_count: u64,
}

impl UpgradePlan {
    pub fn primary_change_kind(&self) -> ChangeKind {
        match self.strategy {
            UpgradeStrategy::CopyAndPatch => ChangeKind::AdditiveNullableField,
            UpgradeStrategy::RebuildAndReplay => {
                if self.policy_plan.rebuild_staged_store {
                    ChangeKind::PolicyIdOrRuleChange
                } else {
                    ChangeKind::BreakingSchemaChange
                }
            }
            UpgradeStrategy::Forbidden => ChangeKind::IdentityDerivationChange,
        }
    }
}

pub fn compose_edges(edges: &[UpgradeEdge], provider: AcpProvider) -> Option<UpgradePlan> {
    let (first, rest) = edges.split_first()?;
    if !first.is_valid() {
        return None;
    }
    let first_lineage = first.from_lineage;
    let first_contract = first.from_contract;
    let mut prev_lineage = first.to_lineage;
    let mut prev_contract = first.to_contract;
    let mut strategy = first.strategy();
    let mut pol_id = first.policy_id_changed;
    let mut res_ch = first.resource_changed;
    let mut rules_ch = first.same_policy_id_rules_changed;
    let mut blobs = first.rewrites_inline_blobs_to_refs;
    let mut cursors = first.moves_external_import_cursor;
    let mut drops = first.drops_retired_collections;
    let mut count = 1u64;

    for edge in rest {
        if !(edge.is_valid()
            && edge.from_lineage == prev_lineage
            && edge.from_contract == prev_contract)
        {
            return None;
        }
        prev_lineage = edge.to_lineage;
        prev_contract = edge.to_contract;
        strategy = compose_strategy(strategy, edge.strategy());
        pol_id |= edge.policy_id_changed;
        res_ch |= edge.resource_changed;
        rules_ch |= edge.same_policy_id_rules_changed;
        blobs |= edge.rewrites_inline_blobs_to_refs;
        cursors |= edge.moves_external_import_cursor;
        drops |= edge.drops_retired_collections;
        count += 1;
    }
    if strategy == UpgradeStrategy::Forbidden {
        return None;
    }
    Some(UpgradePlan {
        from_lineage: first_lineage,
        to_lineage: prev_lineage,
        from_contract: first_contract,
        to_contract: prev_contract,
        strategy,
        signer: required_signer_of_strategy(strategy),
        policy_plan: policy_transition(pol_id, res_ch, rules_ch, provider),
        rewrites_inline_blobs_to_refs: blobs,
        moves_external_import_cursor: cursors,
        drops_retired_collections: drops,
        step_count: count,
    })
}

pub fn find_upgrade_chain(
    catalog: &[UpgradeEdge],
    from_lineage: u64,
    from_contract: u64,
    to_lineage: u64,
    to_contract: u64,
) -> Option<Vec<UpgradeEdge>> {
    if to_lineage <= from_lineage {
        return None;
    }
    fn search(
        catalog: &[UpgradeEdge],
        fuel: u64,
        cur_lineage: u64,
        cur_contract: u64,
        to_lineage: u64,
        to_contract: u64,
    ) -> Option<Vec<UpgradeEdge>> {
        if fuel == 0 {
            return None;
        }
        for edge in catalog {
            if !(edge.is_valid()
                && edge.from_lineage == cur_lineage
                && edge.from_contract == cur_contract
                && edge.to_lineage <= to_lineage
                && edge.to_contract <= to_contract)
            {
                continue;
            }
            if edge.to_lineage == to_lineage && edge.to_contract == to_contract {
                return Some(vec![*edge]);
            }
            if let Some(mut tail) = search(
                catalog,
                fuel - 1,
                edge.to_lineage,
                edge.to_contract,
                to_lineage,
                to_contract,
            ) {
                let mut chain = Vec::with_capacity(tail.len() + 1);
                chain.push(*edge);
                chain.append(&mut tail);
                return Some(chain);
            }
        }
        None
    }
    search(
        catalog,
        to_lineage - from_lineage,
        from_lineage,
        from_contract,
        to_lineage,
        to_contract,
    )
}

pub fn resolve_upgrade_plan(
    catalog: &[UpgradeEdge],
    from_lineage: u64,
    from_contract: u64,
    to_lineage: u64,
    to_contract: u64,
    provider: AcpProvider,
) -> Option<UpgradePlan> {
    let chain = find_upgrade_chain(
        catalog,
        from_lineage,
        from_contract,
        to_lineage,
        to_contract,
    )?;
    compose_edges(&chain, provider)
}

pub const RC9_UPGRADE_CATALOG: &[UpgradeEdge] = &[
    UpgradeEdge {
        from_lineage: 3,
        to_lineage: 4,
        from_contract: 1,
        to_contract: 1,
        change_kind: ChangeKind::BreakingSchemaChange,
        policy_id_changed: false,
        resource_changed: false,
        same_policy_id_rules_changed: false,
        rewrites_inline_blobs_to_refs: true,
        moves_external_import_cursor: false,
        drops_retired_collections: false,
    },
    UpgradeEdge {
        from_lineage: 4,
        to_lineage: 5,
        from_contract: 1,
        to_contract: 2,
        change_kind: ChangeKind::PolicyIdOrRuleChange,
        policy_id_changed: true,
        resource_changed: false,
        same_policy_id_rules_changed: false,
        rewrites_inline_blobs_to_refs: false,
        moves_external_import_cursor: false,
        drops_retired_collections: false,
    },
    UpgradeEdge {
        from_lineage: 5,
        to_lineage: 6,
        from_contract: 2,
        to_contract: 2,
        change_kind: ChangeKind::DocumentOwnershipOrResourceChange,
        policy_id_changed: false,
        resource_changed: true,
        same_policy_id_rules_changed: true,
        rewrites_inline_blobs_to_refs: false,
        moves_external_import_cursor: true,
        drops_retired_collections: false,
    },
    UpgradeEdge {
        from_lineage: 6,
        to_lineage: 7,
        from_contract: 2,
        to_contract: 3,
        change_kind: ChangeKind::PolicyIdOrRuleChange,
        policy_id_changed: true,
        resource_changed: false,
        same_policy_id_rules_changed: false,
        rewrites_inline_blobs_to_refs: false,
        moves_external_import_cursor: false,
        drops_retired_collections: true,
    },
    UpgradeEdge {
        from_lineage: 6,
        to_lineage: 7,
        from_contract: 3,
        to_contract: 3,
        change_kind: ChangeKind::PolicyIdOrRuleChange,
        policy_id_changed: false,
        resource_changed: false,
        same_policy_id_rules_changed: true,
        rewrites_inline_blobs_to_refs: false,
        moves_external_import_cursor: false,
        drops_retired_collections: true,
    },
];

pub fn rc9_upgrade_plan(
    from_lineage: u64,
    from_contract: u64,
    to_lineage: u64,
    to_contract: u64,
    provider: AcpProvider,
) -> Option<UpgradePlan> {
    resolve_upgrade_plan(
        RC9_UPGRADE_CATALOG,
        from_lineage,
        from_contract,
        to_lineage,
        to_contract,
        provider,
    )
}
