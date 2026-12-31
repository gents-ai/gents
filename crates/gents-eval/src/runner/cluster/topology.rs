use gents_documents::CLUSTER_NODES;
use serde::{Deserialize, Serialize};

use super::ClusterError;

/// Lean `Eval.TrialExecutorKind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrialExecutorKind {
    Embedded,
    InProcess,
    ChildProcess,
}

/// Lean `Eval.MultiNodeAdmission`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MultiNodeAdmission {
    SingleNode,
    DedicatedCluster,
    RefuseExecutor,
    RefuseContainerized,
}

/// Lean `Eval.multiNodeCase`.
pub fn multi_node_case(node_count: usize) -> bool {
    node_count >= *CLUSTER_NODES.start() as usize
}

/// Lean `Eval.multiNodeAdmission`.
pub fn multi_node_admission(
    node_count: usize,
    executor: TrialExecutorKind,
    containerized: bool,
) -> MultiNodeAdmission {
    if !multi_node_case(node_count) {
        MultiNodeAdmission::SingleNode
    } else if executor != TrialExecutorKind::ChildProcess {
        MultiNodeAdmission::RefuseExecutor
    } else if containerized {
        MultiNodeAdmission::RefuseContainerized
    } else {
        MultiNodeAdmission::DedicatedCluster
    }
}

/// Whether a trial of `node_count` nodes runs as its own cluster, or as the
/// single node its executor places.
pub fn admit_trial_nodes(
    node_count: usize,
    executor: TrialExecutorKind,
    containerized: bool,
) -> Result<bool, ClusterError> {
    match multi_node_admission(node_count, executor, containerized) {
        MultiNodeAdmission::SingleNode => Ok(false),
        MultiNodeAdmission::DedicatedCluster => Ok(true),
        MultiNodeAdmission::RefuseExecutor => {
            Err(ClusterError::MultiNodeNeedsChildProcesses { node_count })
        }
        MultiNodeAdmission::RefuseContainerized => {
            Err(ClusterError::MultiNodeContained { node_count })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multi_node_trial_matches_lean() {
        use gents_lean_vocab::families::eval_multi_node_trial::{replay, MultiNodeTrialOutput};
        replay::<MultiNodeAdmission, TrialExecutorKind>(|input| {
            let node_count = usize::try_from(input.node_count).unwrap();
            MultiNodeTrialOutput {
                multi_node: multi_node_case(node_count),
                admission: multi_node_admission(node_count, input.executor, input.containerized),
            }
        });
    }

    #[test]
    fn a_refused_cluster_says_what_would_run_it() {
        let refused = |executor, containerized| {
            admit_trial_nodes(2, executor, containerized)
                .unwrap_err()
                .to_string()
        };
        assert_eq!(
            refused(TrialExecutorKind::Embedded, false),
            "a case of 2 peered nodes runs only as gents child processes; run it with the child-process executor"
        );
        assert_eq!(
            refused(TrialExecutorKind::ChildProcess, true),
            "a case of 2 peered nodes cannot run contained: a --network none child reaches no peer; run it uncontained"
        );
        assert!(admit_trial_nodes(2, TrialExecutorKind::ChildProcess, false).unwrap());
        assert!(!admit_trial_nodes(1, TrialExecutorKind::Embedded, true).unwrap());
    }
}
