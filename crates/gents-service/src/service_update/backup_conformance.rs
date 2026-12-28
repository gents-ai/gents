use super::repair_backups::{retained, shared_with, Recorded};
use super::{
    classify_update_status, prune_entry_decision, retained_updates, PrunePayloadAction,
    UpdateRetentionEntry, UpdateRetentionStatus,
};
use gents_lean_vocab::families;
use gents_protocol::serve_lifecycle::update::Phase;

#[test]
fn repair_backup_retention_matches_lean() {
    for case in families::repair_backups_retentions::cases() {
        let ids: Vec<u64> = case.input.backups.iter().map(|backup| backup.id).collect();
        let kept: Vec<u64> = retained(&ids, case.input.in_use.as_ref())
            .into_iter()
            .copied()
            .collect();
        case.check(kept);
    }
}

#[test]
fn repair_backup_program_sharing_matches_lean() {
    for case in families::repair_backups_shares::cases() {
        let kept: Vec<Recorded<u64, u64>> = case
            .input
            .kept
            .iter()
            .map(|backup| Recorded {
                id: backup.id,
                program: backup.program,
            })
            .collect();
        case.check(shared_with(&kept, case.input.program.as_ref()).copied());
    }
}

#[test]
fn finished_service_update_retention_matches_lean() {
    families::update_handoff_finished_retention::replay::<UpdateRetentionStatus>(|case| {
        let entries: Vec<UpdateRetentionEntry<u64>> = case
            .entries
            .iter()
            .map(|entry| UpdateRetentionEntry {
                id: entry.id,
                status: entry.status,
            })
            .collect();
        retained_updates(
            &entries,
            case.current.as_ref(),
            case.in_use.as_ref(),
            case.in_use_known,
        )
        .into_iter()
        .copied()
        .collect()
    });
    families::runtime_reconcile_update_handoff_classify_update_status::replay::<
        Phase,
        UpdateRetentionStatus,
    >(|i| classify_update_status(i.phase, i.expired, i.unlocked));
    families::runtime_reconcile_update_handoff_prune_entry_decision::replay::<
        PrunePayloadAction,
        UpdateRetentionStatus,
    >(|i| {
        prune_entry_decision(
            i.status,
            i.is_current,
            i.is_in_use,
            i.in_use_known,
            i.within_finished_limit,
        )
    });
}
