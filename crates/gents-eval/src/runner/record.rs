use std::path::Path;

use anyhow::Result;

use crate::report::{load_report, EvalReport};
use crate::{
    append_verdict, complete_trial, create_trial, load_trials, TrialCompletion, TrialIdentity,
    TrialRecord, VerdictDraft,
};
use gents_documents::EvalSplit;
use gents_store::config_client::ConfigAccess;

#[async_trait::async_trait]
pub trait Recorder: Send + Sync {
    async fn create_trial(&self, owner: &str, identity: &TrialIdentity) -> Result<()>;

    async fn append_verdict(
        &self,
        owner: &str,
        split: EvalSplit,
        draft: &VerdictDraft,
    ) -> Result<()>;

    async fn complete_trial(
        &self,
        owner: &str,
        trial_id: &str,
        completion: &TrialCompletion,
    ) -> Result<()>;

    async fn load_trials(&self, owner: &str, run_id: &str) -> Result<Vec<TrialRecord>>;

    async fn report(
        &self,
        _owner: &str,
        _runs_dir: &Path,
        _run_id: &str,
    ) -> Result<Option<EvalReport>> {
        Ok(None)
    }

    async fn invalidate_run(
        &self,
        _owner: &str,
        _run_id: &str,
        _by: &str,
        _reason: &str,
    ) -> Result<()> {
        Ok(())
    }
}

pub struct DocumentRecorder<'a> {
    access: &'a ConfigAccess,
    writes: nuclei::sync::Mutex<()>,
}

impl<'a> DocumentRecorder<'a> {
    pub fn new(access: &'a ConfigAccess) -> Self {
        Self {
            access,
            writes: nuclei::sync::Mutex::new(()),
        }
    }
}

#[async_trait::async_trait]
impl Recorder for DocumentRecorder<'_> {
    async fn create_trial(&self, owner: &str, identity: &TrialIdentity) -> Result<()> {
        let _write = self.writes.lock().await;
        create_trial(self.access, owner, identity).await
    }

    async fn append_verdict(
        &self,
        owner: &str,
        split: EvalSplit,
        draft: &VerdictDraft,
    ) -> Result<()> {
        let _write = self.writes.lock().await;
        append_verdict(self.access, owner, split, draft).await
    }

    async fn complete_trial(
        &self,
        owner: &str,
        trial_id: &str,
        completion: &TrialCompletion,
    ) -> Result<()> {
        let _write = self.writes.lock().await;
        complete_trial(self.access, owner, trial_id, completion).await
    }

    async fn load_trials(&self, owner: &str, run_id: &str) -> Result<Vec<TrialRecord>> {
        load_trials(self.access, owner, run_id).await
    }

    async fn report(
        &self,
        owner: &str,
        runs_dir: &Path,
        run_id: &str,
    ) -> Result<Option<EvalReport>> {
        load_report(self.access, owner, runs_dir, run_id)
            .await
            .map(Some)
    }

    async fn invalidate_run(
        &self,
        owner: &str,
        run_id: &str,
        by: &str,
        reason: &str,
    ) -> Result<()> {
        let _write = self.writes.lock().await;
        crate::invalidate_run(self.access, owner, run_id, by, reason).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{load_verdicts, Anchor, OutcomeKind, TrialUsage};
    use futures::{stream, StreamExt, TryStreamExt};
    use gents_documents::EvalTier;
    use serde_json::json;

    #[nuclei::test]
    async fn thirty_two_trials_record_over_http_without_losing_completions_or_verdicts() {
        let (db, _user, access) = gents_documents::test_support::SignedHome::start(
            "thirty-two-trials-record-over-http",
            gents_automation::lifecycle_hooks::composition(),
        )
        .await
        .into_parts();
        let owner = db.node_identity.did();
        let recorder = DocumentRecorder::new(&access);
        let completion = TrialCompletion {
            ended_at: "2026-09-30T00:00:00Z".into(),
            stages: Vec::new(),
            usage: TrialUsage::default(),
            anchor: Anchor {
                terminal_states: Vec::new(),
                requests: 0,
                inference_calls: 0,
            },
            evidence_digest: None,
            subject_usage: None,
        };
        stream::iter(0..32u32)
            .map(|i| {
                let recorder = &recorder;
                let completion = &completion;
                async move {
                    let id = format!("trial-{i}");
                    recorder
                        .create_trial(
                            owner,
                            &TrialIdentity {
                                trial_id: id.clone(),
                                run_id: "parallel-http".into(),
                                cell_id: "engineer".into(),
                                case_id: "case".into(),
                                trial_index: i,
                                attempt: 1,
                                trial_node_did: owner.into(),
                                session_id: format!("session-{i}"),
                                seed: i.into(),
                                home_hint: None,
                            },
                        )
                        .await?;
                    recorder
                        .append_verdict(
                            owner,
                            EvalSplit::Train,
                            &VerdictDraft {
                                verdict_id: format!("verdict-{i}"),
                                run_id: "parallel-http".into(),
                                trial_id: id.clone(),
                                stage_id: "stage".into(),
                                check: "captured_rows_count".into(),
                                check_version: "1".into(),
                                tier: EvalTier::Acceptance,
                                kind: OutcomeKind::Passed,
                                provider_reason: None,
                                score_bp: Some(10_000),
                                weight: 1,
                                raw: json!({"reason_code":"in_range","count":1}),
                                feedback: None,
                                regrade_of: None,
                            },
                        )
                        .await?;
                    recorder.complete_trial(owner, &id, completion).await
                }
            })
            .buffer_unordered(32)
            .try_collect::<Vec<_>>()
            .await
            .unwrap();
        let trials = recorder.load_trials(owner, "parallel-http").await.unwrap();
        assert_eq!(trials.len(), 32);
        assert!(trials
            .iter()
            .all(|trial| trial.completion.as_ref() == Some(&completion)));
        assert_eq!(
            load_verdicts(&access, owner, "parallel-http")
                .await
                .unwrap()
                .len(),
            32
        );
        db.node.shutdown().await.expect("shutdown node");
    }
}
