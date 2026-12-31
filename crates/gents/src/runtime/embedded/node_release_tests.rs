use std::sync::{Arc, Weak};

use gents_store::local::home::StoreRelease;
use gents_store::test_support::STALL_CEILING;
use serde::{Deserialize, Serialize};

/// Set in an isolated child process, naming the file it reports to. Thread
/// and descriptor counts are process-wide, so concurrent tests in the parent,
/// or another stage in the same process, would make them meaningless.
const REPORT_ENV: &str = "GENTS_NODE_RELEASE_REPORT";
const STAGE_ENV: &str = "GENTS_NODE_RELEASE_STAGE";
const STAGES: [&str; 3] = ["embedded_home", "trial_store", "signed_home"];
const TEST_NAME: &str =
    "runtime::embedded::node_release_tests::dropped_fixture_nodes_release_threads_and_descriptors";
const CYCLES: usize = 20;
/// Process-wide residue that does not grow with cycles: lazily started
/// threads, and a few store files whose handles close after their node is
/// released (measured at 3 to 8 over 20 and 60 signed cycles). A leaked
/// HTTP-serving node costs about 15 threads and 11 descriptors per cycle.
const SLACK: usize = 16;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
struct ProcessResources {
    threads: usize,
    fds: usize,
}

#[derive(Debug, Serialize, Deserialize)]
struct StageReport {
    stage: String,
    cycles: usize,
    baseline: ProcessResources,
    after: ProcessResources,
}

#[cfg(target_vendor = "apple")]
fn thread_count() -> usize {
    let mut info = std::mem::MaybeUninit::<libc::proc_taskinfo>::zeroed();
    let size = libc::c_int::try_from(std::mem::size_of::<libc::proc_taskinfo>()).unwrap();
    // SAFETY: `info` is a writable buffer of exactly `size` bytes, the layout
    // PROC_PIDTASKINFO fills.
    let written = unsafe {
        libc::proc_pidinfo(
            libc::c_int::try_from(std::process::id()).unwrap(),
            libc::PROC_PIDTASKINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    assert_eq!(written, size, "proc_pidinfo(PROC_PIDTASKINFO)");
    // SAFETY: the call above filled the whole struct.
    usize::try_from(unsafe { info.assume_init() }.pti_threadnum).unwrap()
}

#[cfg(target_os = "linux")]
fn thread_count() -> usize {
    std::fs::read_dir("/proc/self/task").unwrap().count()
}

fn fd_count() -> usize {
    #[cfg(target_vendor = "apple")]
    let dir = "/dev/fd";
    #[cfg(target_os = "linux")]
    let dir = "/proc/self/fd";
    std::fs::read_dir(dir).unwrap().count()
}

fn sample() -> ProcessResources {
    ProcessResources {
        threads: thread_count(),
        fds: fd_count(),
    }
}

/// A dropped fixture's store release is its node's last step: the node's last
/// owner drops it before the store lock, and the notice follows the lock.
async fn assert_released(
    stage: &str,
    cycle: &str,
    (node, release): (Weak<defra_node::Node>, StoreRelease),
) {
    assert!(
        nuclei::time::timeout(STALL_CEILING, release.released())
            .await
            .is_ok(),
        "{stage} {cycle}: the dropped fixture never released its store"
    );
    assert_eq!(
        node.strong_count(),
        0,
        "{stage} {cycle}: the node outlived its store release"
    );
}

/// One warm-up cycle starts process-wide services before the baseline.
async fn measure<F, Fut>(stage: &str, mut cycle: F) -> StageReport
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = (Weak<defra_node::Node>, StoreRelease)>,
{
    assert_released(stage, "warm-up", cycle().await).await;
    let baseline = sample();
    for index in 1..=CYCLES {
        assert_released(stage, &format!("cycle {index} of {CYCLES}"), cycle().await).await;
    }
    StageReport {
        stage: stage.to_owned(),
        cycles: CYCLES,
        baseline,
        after: sample(),
    }
}

async fn measure_stage(stage: &str) -> StageReport {
    match stage {
        "embedded_home" => {
            measure(stage, || async {
                let home = crate::runtime::embedded::EmbeddedHome::create_temp("node-release")
                    .await
                    .unwrap();
                (Arc::downgrade(&home.node), home.release_notice().unwrap())
            })
            .await
        }
        "trial_store" => {
            measure(stage, || async {
                let db = crate::support::trial_store("node-release-db").await;
                (Arc::downgrade(&db.node), db.release_notice().unwrap())
            })
            .await
        }
        "signed_home" => {
            measure(stage, || async {
                let db = gents_documents::test_support::SignedHome::enroll(
                    crate::support::trial_store("node-release-signed").await,
                    "node-release-signed",
                )
                .await;
                let _binding = gents_inference::test_support::default_agent(&db).await;
                (Arc::downgrade(&db.node), db.release_notice().unwrap())
            })
            .await
        }
        other => panic!("unknown node release stage {other}"),
    }
}

async fn isolated_stage(stage: &str, dir: &std::path::Path) -> StageReport {
    let report = dir.join(format!("{stage}.json"));
    let output = nuclei::process::Command::new(std::env::current_exe().unwrap())
        .args([TEST_NAME, "--exact", "--test-threads=1"])
        .env(REPORT_ENV, &report)
        .env(STAGE_ENV, stage)
        .kill_on_drop(true)
        .output()
        .await
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "isolated measurement of {stage} failed: {}\n{stdout}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&nuclei::fs::read(&report).await.unwrap()).unwrap()
}

#[nuclei::test]
async fn dropped_fixture_nodes_release_threads_and_descriptors() {
    if let Some(report) = std::env::var_os(REPORT_ENV) {
        let stage = std::env::var(STAGE_ENV).unwrap();
        let measured = measure_stage(&stage).await;
        nuclei::fs::write(report, serde_json::to_vec(&measured).unwrap())
            .await
            .unwrap();
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let reports =
        futures::future::join_all(STAGES.map(|stage| isolated_stage(stage, dir.path()))).await;
    for report in &reports {
        assert!(
            report.after.threads <= report.baseline.threads + SLACK
                && report.after.fds <= report.baseline.fds + SLACK,
            "dropped fixture nodes kept process resources: {report:?}"
        );
    }
}
