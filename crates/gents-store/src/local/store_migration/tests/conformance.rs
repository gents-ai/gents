use gents_lean_vocab::families;

use super::super::*;

#[test]
fn store_migration_contract_matches_lean_model() {
    families::store_migration_open_disposition::replay(|input| {
        open_disposition(
            input.lineage,
            input.manifest,
            input.migratable_from,
            input.before_lock,
        )
    });
    families::store_migration_change_rule::replay(|input| {
        let rule = change_rule(input.kind);
        families::store_migration_change_rule::ChangeRule {
            handling: rule.handling,
            signer: rule.signer,
            bumps_lineage: rule.bumps_lineage,
        }
    });
    families::store_migration_migration_step::replay(|input| {
        migration_step(input.phase, input.source, input.stage, input.retired)
    });
    families::store_migration_may_finish::replay(|input| {
        may_finish(input.phase, input.target_accepted)
    });
    families::store_migration_policy_transition::replay(|input| {
        let plan = policy_transition(
            input.policy_id_changed,
            input.resource_changed,
            input.same_policy_id_rules_changed,
            input.provider,
        );
        families::store_migration_policy_transition::PolicyTransitionPlan {
            policy_registration: plan.policy_registration,
            rebind_collections: plan.rebind_collections,
            re_register_documents: plan.re_register_documents,
            rebuild_staged_store: plan.rebuild_staged_store,
            signer: plan.signer,
        }
    });
    families::store_migration_classify_manifest::replay(|input| {
        classify_manifest(
            input.contract_rel,
            input.parse_ok,
            input.backend,
            input.lineage_rel,
            input.marker_agreement,
        )
    });
    families::store_migration_classify_promoted_journal::replay(|input| {
        classify_promoted_journal(
            input.matches_target,
            input.manifest_matches_promoted_journal,
            input.prior_target_verified,
            input.valid_hop,
            input.stage_exists,
        )
    });
    families::store_migration_deployment_admit_deployment_migration::replay(|input| {
        admit_deployment_migration(
            input.mode,
            input.requested_provider,
            input.vera_available,
            input.node_key_signs,
            input.deployment_intact,
            input.pending_switch,
            input.pending_handover,
        )
    });
    families::store_migration_deployment_plan_policy_bundle_rotation::replay(|input| {
        let plan = plan_policy_bundle_rotation(
            input.provider,
            input.household_changed,
            input.client_journal_changed,
            input.tool_file_change_changed,
            input.resource_binding_changed,
            input.drops_legacy_mailbox,
            input.uses_transport_v2,
        );
        families::store_migration_deployment_plan_policy_bundle_rotation::PolicyRotationPlan {
            provider: plan.provider,
            registration: plan.registration,
            rotates_household: plan.rotates_household,
            rotates_client_journal: plan.rotates_client_journal,
            rotates_tool_file_change: plan.rotates_tool_file_change,
            drops_legacy_mailbox: plan.drops_legacy_mailbox,
            binds_transport_v2: plan.binds_transport_v2,
            rebuilds_staged_store: plan.rebuilds_staged_store,
            re_registers_documents: plan.re_registers_documents,
            signer: plan.signer,
        }
    });
    families::store_migration_ownership_resolve_owner_custody::replay(|input| {
        resolve_owner_custody(
            input.provider,
            input.actor_class,
            input.user_custody_held,
            input.node_key_available,
            input.valid_creation_nonce,
            input.derived_did_matches,
        )
    });
    families::store_migration_startup_admission::replay(|input| {
        startup_admission(
            input.status,
            input.journal,
            input.deployment,
            input.invocation,
            input.signer_ready,
        )
    });
    families::store_migration_home_deployment_family::replay(|input| {
        HomeDeployment::of_deployment_mode(input.mode)
    });
    families::store_migration_compose_strategy::replay(|input| compose_strategy(input.a, input.b));
    families::store_migration_rc9_upgrade_plan_family::replay(|input| {
        rc9_upgrade_plan(
            input.from_lineage,
            input.from_contract,
            input.to_lineage,
            input.to_contract,
            input.provider,
        )
        .map(
            |plan| families::store_migration_rc9_upgrade_plan_family::UpgradePlan {
                from_lineage: plan.from_lineage,
                to_lineage: plan.to_lineage,
                from_contract: plan.from_contract,
                to_contract: plan.to_contract,
                strategy: plan.strategy,
                signer: plan.signer,
                policy_plan:
                    families::store_migration_rc9_upgrade_plan_family::PolicyTransitionPlan {
                        policy_registration: plan.policy_plan.policy_registration,
                        rebind_collections: plan.policy_plan.rebind_collections,
                        re_register_documents: plan.policy_plan.re_register_documents,
                        rebuild_staged_store: plan.policy_plan.rebuild_staged_store,
                        signer: plan.policy_plan.signer,
                    },
                rewrites_inline_blobs_to_refs: plan.rewrites_inline_blobs_to_refs,
                moves_external_import_cursor: plan.moves_external_import_cursor,
                drops_retired_collections: plan.drops_retired_collections,
                step_count: plan.step_count,
            },
        )
    });
    families::store_migration_disposition::replay(|input| collection_disposition(input.c));
    families::store_migration_tier::replay(|input| collection_tier(input.c));
    families::store_migration_normalize_in_flight_request::replay(|input| {
        let norm = normalize_in_flight_request(input.state);
        families::store_migration_normalize_in_flight_request::NormalizedRequest {
            lifecycle: norm.lifecycle,
            mutated: norm.mutated,
            cleared_lease: norm.cleared_lease,
        }
    });
    families::store_migration_evaluate_verification::replay(|input| {
        evaluate_verification(
            input.doc_count_parity,
            input.identity_did_parity,
            input.acp_read_probe,
            input.acp_write_probe,
            input.schema_compatible,
            input.manifest_written,
            input.provenance_hmac_written,
        )
    });
    families::store_migration_stage_seal_step::replay(|input| {
        stage_seal_step(
            input.needs_deployment_record,
            input.deployment_written,
            input.compat_written,
            input.manifest_written,
            input.provenance_written,
        )
    });
    families::store_migration_verification_transition::replay(|input| {
        verification_transition(input.phase, input.outcome)
    });
    families::store_migration_acp_relation_migration_family::replay(|input| {
        migrate_household_relation(&input.target_resource, &input.relation, &input.subject_type)
    });
    families::store_migration_node_key_backfill_family::replay(|input| {
        backfill_node_key_relations(input.from_lineage, &input.existing_node_key_rels)
    });
    families::store_migration_field_reference_resolution_family::replay(|input| {
        resolve_field_reference(
            input.collection,
            &input.field,
            &input.value,
            input.mapped_collection,
        )
    });
}
