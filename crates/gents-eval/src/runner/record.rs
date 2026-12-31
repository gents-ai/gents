use std::path::Path;

use anyhow::Result;
use futures::future::BoxFuture;

use crate::report::{load_report, EvalReport};
use crate::{
    append_verdict, complete_trial, create_trial, load_trials, TrialCompletion, TrialIdentity,
    TrialRecord, VerdictDraft,
};
use gents_documents::EvalSplit;
use gents_store::config_client::ConfigAccess;

pub trait Recorder: Send + Sync {
    fn create_trial<'a>(
        &'a self,
        owner: &'a str,
        identity: &'a TrialIdentity,
    ) -> BoxFuture<'a, Result<()>>;

    fn append_verdict<'a>(
        &'a self,
        owner: &'a str,
        split: EvalSplit,
        draft: &'a VerdictDraft,
    ) -> BoxFuture<'a, Result<()>>;

    fn complete_trial<'a>(
        &'a self,
        owner: &'a str,
        trial_id: &'a str,
        completion: &'a TrialCompletion,
    ) -> BoxFuture<'a, Result<()>>;

    fn load_trials<'a>(
        &'a self,
        owner: &'a str,
        run_id: &'a str,
    ) -> BoxFuture<'a, Result<Vec<TrialRecord>>>;

    fn report<'a>(
        &'a self,
        _owner: &'a str,
        _runs_dir: &'a Path,
        _run_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<EvalReport>>> {
        Box::pin(async move { Ok(None) })
    }

    fn invalidate_run<'a>(
        &'a self,
        _owner: &'a str,
        _run_id: &'a str,
        _by: &'a str,
        _reason: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move { Ok(()) })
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

impl Recorder for DocumentRecorder<'_> {
    fn create_trial<'a>(
        &'a self,
        owner: &'a str,
        identity: &'a TrialIdentity,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let _write = self.writes.lock().await;
            create_trial(self.access, owner, identity).await
        })
    }

    fn append_verdict<'a>(
        &'a self,
        owner: &'a str,
        split: EvalSplit,
        draft: &'a VerdictDraft,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let _write = self.writes.lock().await;
            append_verdict(self.access, owner, split, draft).await
        })
    }

    fn complete_trial<'a>(
        &'a self,
        owner: &'a str,
        trial_id: &'a str,
        completion: &'a TrialCompletion,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let _write = self.writes.lock().await;
            complete_trial(self.access, owner, trial_id, completion).await
        })
    }

    fn load_trials<'a>(
        &'a self,
        owner: &'a str,
        run_id: &'a str,
    ) -> BoxFuture<'a, Result<Vec<TrialRecord>>> {
        Box::pin(async move { load_trials(self.access, owner, run_id).await })
    }

    fn report<'a>(
        &'a self,
        owner: &'a str,
        runs_dir: &'a Path,
        run_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<EvalReport>>> {
        Box::pin(async move {
            load_report(self.access, owner, runs_dir, run_id)
                .await
                .map(Some)
        })
    }

    fn invalidate_run<'a>(
        &'a self,
        owner: &'a str,
        run_id: &'a str,
        by: &'a str,
        reason: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let _write = self.writes.lock().await;
            crate::invalidate_run(self.access, owner, run_id, by, reason).await
        })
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
            gents_observe::lifecycle_hooks::composition(),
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
