use futures::future::BoxFuture;
use rapidhash::{HashMapExt, RapidHashMap};
use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;

use gents_protocol::request_lifecycle::RequestLifecycleState;
use nuclei::sync::CancellationToken;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::runner::executor::{
    Capture, CaptureResult, Isolation, StageEvidence, TrialEvidence, TrialExecutor, TrialLocator,
    TrialSpec,
};
use crate::{Anchor, OutcomeKind, ProviderReason, TrialUsage};

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ScriptKey {
    pub cell_label: String,
    pub case_id: String,
    pub trial_index: u32,
    pub attempt: u32,
}

pub struct ScriptedExecutor {
    table: RapidHashMap<ScriptKey, TrialEvidence>,
    default: Option<TrialEvidence>,
    provider: Mutex<VecDeque<bool>>,
    pub calls: Mutex<Vec<ScriptKey>>,
}

impl ScriptedExecutor {
    pub fn new() -> Self {
        Self {
            table: RapidHashMap::new(),
            default: None,
            provider: Mutex::new(VecDeque::new()),
            calls: Mutex::new(Vec::new()),
        }
    }

    /// The answers to the next `provider_answers` calls, in order; the provider
    /// answers once they run out.
    pub fn with_provider_answers(self, answers: impl IntoIterator<Item = bool>) -> Self {
        self.provider
            .lock()
            .expect("the scripted provider answers")
            .extend(answers);
        self
    }

    pub fn with(mut self, key: ScriptKey, evidence: TrialEvidence) -> Self {
        self.table.insert(key, evidence);
        self
    }

    pub fn with_default(mut self, evidence: TrialEvidence) -> Self {
        self.default = Some(evidence);
        self
    }

    pub fn passed_evidence(
        did: &str,
        stage_id: &str,
        capture_name: &str,
        rows: Vec<Value>,
    ) -> TrialEvidence {
        let mut captures = BTreeMap::new();
        captures.insert(capture_name.to_string(), CaptureResult::Documents { rows });
        evidence(
            locator(did),
            vec![StageEvidence {
                subject_agent: None,
                prods: 0,
                stage_id: stage_id.to_string(),
                request_id: None,
                terminal_state: Some(RequestLifecycleState::Completed),
                failure_kind: None,
                failure_detail: None,
                seed_drifted: false,
                cancelled: false,
                provider_reason: None,
                messages: Vec::new(),
                tool_calls: Vec::new(),
                inference_calls: Vec::new(),
                captures,
            }],
        )
    }

    pub fn not_evidence(did: &str) -> TrialEvidence {
        TrialEvidence::infrastructure(locator(did))
    }

    pub fn failed_evidence(
        did: &str,
        stage_id: &str,
        kind: OutcomeKind,
        reason: Option<ProviderReason>,
    ) -> TrialEvidence {
        evidence(
            locator(did),
            vec![StageEvidence {
                subject_agent: None,
                prods: 0,
                stage_id: stage_id.to_string(),
                request_id: None,
                terminal_state: Some(RequestLifecycleState::Failed),
                failure_kind: Some(kind),
                failure_detail: None,
                seed_drifted: false,
                cancelled: false,
                provider_reason: reason,
                messages: Vec::new(),
                tool_calls: Vec::new(),
                inference_calls: Vec::new(),
                captures: BTreeMap::new(),
            }],
        )
    }

    pub fn provider_answers_left(&self) -> usize {
        self.provider
            .lock()
            .expect("the scripted provider answers")
            .len()
    }

    fn scripted(&self, spec: &TrialSpec) -> Option<&TrialEvidence> {
        spec.script_key
            .as_ref()
            .and_then(|key| self.table.get(key))
            .or(self.default.as_ref())
    }
}

impl Default for ScriptedExecutor {
    fn default() -> Self {
        Self::new()
    }
}

impl TrialExecutor for ScriptedExecutor {
    fn isolation(&self) -> Isolation {
        Isolation::Embedded
    }

    fn wants_script_key(&self) -> bool {
        true
    }

    fn provider_answers<'a>(&'a self, _spec: &'a TrialSpec) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            self.provider
                .lock()
                .expect("the scripted provider answers")
                .pop_front()
                .unwrap_or(true)
        })
    }

    fn provision<'a>(&'a self, spec: &'a TrialSpec) -> BoxFuture<'a, TrialLocator> {
        Box::pin(async move {
            self.scripted(spec)
                .map(|evidence| evidence.locator.clone())
                .unwrap_or_else(unprovisioned)
        })
    }

    fn execute<'a>(
        &'a self,
        spec: &'a TrialSpec,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, TrialEvidence> {
        Box::pin(async move {
            if let Some(key) = spec.script_key.as_ref() {
                if let Ok(mut calls) = self.calls.lock() {
                    calls.push(key.clone());
                }
            }
            self.scripted(spec)
                .cloned()
                .unwrap_or_else(|| TrialEvidence::infrastructure(unprovisioned()))
        })
    }

    fn recollect<'a>(
        &'a self,
        _at: &'a TrialLocator,
        _captures: &'a [Capture],
    ) -> BoxFuture<'a, Option<TrialEvidence>> {
        Box::pin(async move { None })
    }
}

fn locator(did: &str) -> TrialLocator {
    TrialLocator {
        trial_node_did: did.to_string(),
        peer_node_dids: Vec::new(),
        session_id: String::new(),
        home_hint: None,
    }
}

fn unprovisioned() -> TrialLocator {
    locator("did:unprovisioned")
}

fn evidence(locator: TrialLocator, stages: Vec<StageEvidence>) -> TrialEvidence {
    let anchor = Anchor {
        terminal_states: stages
            .iter()
            .filter_map(|stage| stage.terminal_state)
            .collect(),
        requests: stages.len() as u32,
        inference_calls: 0,
    };
    TrialEvidence::new(locator, stages, TrialUsage::default(), anchor)
}
