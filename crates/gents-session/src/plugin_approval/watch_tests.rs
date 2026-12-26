use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::plugin_approval::{self as approval, Answer, Request};
use gents_protocol::operations::pack::BindAccess;
use notify::event::{AccessKind, CreateKind, Flag, ModifyKind, RenameMode};
use notify::{Event, EventKind};
use nuclei::sync::{mpsc, watch};

use super::{
    changes_queue, watch_queue, watch_queue_with_ticks, PendingQueue, PromptSubscriptions,
    QueueWatch,
};

#[path = "watch_scoped_tests.rs"]
mod scoped;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

fn question(id: &str) -> Request {
    let mut request = Request::new(
        "team/ocr",
        &gents_documents::plugin_allowed::Resolved {
            target: PathBuf::from("/data/x.pdf"),
            is_dir: false,
        },
        BindAccess::Read,
        None,
    );
    request.id = id.to_owned();
    request.created_at_ms = now_ms();
    request.expires_at_ms = now_ms() + approval::WAIT.as_millis() as u64;
    request
}

fn file_question(home: &Path, id: &str) {
    use std::io::Write;
    let queue = approval::queue_dir(home);
    std::fs::create_dir_all(&queue).unwrap();
    let mut file = tempfile::NamedTempFile::new_in(&queue).unwrap();
    file.write_all(&serde_json::to_vec(&question(id)).unwrap())
        .unwrap();
    file.persist(queue.join(format!("{id}.json"))).unwrap();
}

async fn signalled<T>(receive: &mut mpsc::Receiver<T>) -> T {
    nuclei::time::timeout(Duration::from_secs(5), receive.recv())
        .await
        .expect("native queue change was not delivered")
        .expect("watch ended")
}

fn subscribed_prompt() -> PromptSubscriptions {
    let mut prompts = PromptSubscriptions::default();
    prompts.subscribe("main", "prompt".into());
    prompts
}

fn spawn_watch_with_ticks(
    home: PathBuf,
    heartbeat_interval: Duration,
    subscriptions: super::PromptActivity,
    observed: impl FnMut(bool, Vec<Request>) + Send + 'static,
) -> (nuclei::Task<()>, watch::Receiver<u64>) {
    let (ticks_tx, ticks_rx) = watch::channel(0u64);
    let task = nuclei::spawn(watch_queue_with_ticks(
        home,
        heartbeat_interval,
        subscriptions,
        observed,
        move || {
            ticks_tx.send_modify(|count| *count += 1);
        },
    ));
    (task, ticks_rx)
}

async fn await_heartbeat_ticks(ticks: &mut watch::Receiver<u64>, count: u64) {
    let target = *ticks.borrow() + count;
    nuclei::time::timeout(
        Duration::from_secs(5),
        ticks.wait_for(|&seen| seen >= target),
    )
    .await
    .expect("heartbeat ticks did not advance")
    .expect("heartbeat tick channel closed");
}

#[test]
fn pending_changes_include_questions_and_answers() {
    let home = tempfile::tempdir().unwrap();
    let mut pending = PendingQueue::default();
    assert!(!pending.refresh(home.path()).unwrap().0);
    assert!(pending.expires_at.is_none());
    file_question(home.path(), "q1");
    assert!(pending.refresh(home.path()).unwrap().0);
    assert!(pending.expires_at.is_some());
    assert!(!pending.refresh(home.path()).unwrap().0);
    approval::decide(home.path(), "q1", Answer::Once).unwrap();
    assert!(pending.refresh(home.path()).unwrap().0);
    assert!(pending.expires_at.is_none());
}

#[test]
fn listener_marks_and_read_notifications_are_not_queue_changes() {
    let queue = Path::new("/home/plugin-approvals");
    let create = |name| Event::new(EventKind::Create(CreateKind::File)).add_path(queue.join(name));
    assert!(!changes_queue(&create(".listening"), queue));
    assert!(changes_queue(&create("temporary"), queue));
    assert!(changes_queue(&create("q1.json"), queue));
    assert!(changes_queue(&create("q1.decision"), queue));
    assert!(!changes_queue(
        &Event::new(EventKind::Access(AccessKind::Read)).add_path(queue.join("q1.json")),
        queue
    ));
    assert!(changes_queue(
        &Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::Both)))
            .add_path(queue.join("temporary"))
            .add_path(queue.join("q1.json")),
        queue
    ));
    assert!(changes_queue(
        &Event::new(EventKind::Any).set_flag(Flag::Rescan),
        queue
    ));
}

#[nuclei::test]
async fn filesystem_notifications_cover_atomic_questions_and_decisions() {
    let home = tempfile::tempdir().unwrap();
    let (send, mut receive) = mpsc::channel(1);
    let _watch = QueueWatch::start(home.path(), send).unwrap();
    let mut pending = PendingQueue::default();
    pending.refresh(home.path()).unwrap();
    file_question(home.path(), "q1");
    loop {
        signalled(&mut receive).await;
        if pending.refresh(home.path()).unwrap().0 {
            break;
        }
    }
    while receive.try_recv().is_ok() {}
    approval::decide(home.path(), "q1", Answer::Once).unwrap();
    loop {
        signalled(&mut receive).await;
        if pending.refresh(home.path()).unwrap().0 {
            break;
        }
    }
    assert!(pending.seen.is_empty());
}

#[nuclei::test]
async fn a_partial_question_is_announced_when_its_write_finishes() {
    let home = tempfile::tempdir().unwrap();
    let (send, mut receive) = mpsc::channel(1);
    let mut watch = QueueWatch::start(home.path(), send).unwrap();
    let mut pending = PendingQueue::default();
    let path = approval::queue_dir(home.path()).join("q1.json");
    std::fs::write(&path, b"{").unwrap();
    signalled(&mut receive).await;
    watch.reattach(home.path()).unwrap();
    assert!(!pending.refresh(home.path()).unwrap().0);
    std::fs::write(&path, serde_json::to_vec(&question("q1")).unwrap()).unwrap();
    loop {
        signalled(&mut receive).await;
        if pending.refresh(home.path()).unwrap().0 {
            break;
        }
    }
    assert_eq!(pending.seen.into_iter().collect::<Vec<_>>(), ["q1"]);
}

#[nuclei::test]
async fn native_watch_recovers_after_the_queue_is_replaced() {
    let home = tempfile::tempdir().unwrap();
    let (send, mut receive) = mpsc::channel(8);
    let active = subscribed_prompt();
    let task = nuclei::spawn(watch_queue(
        home.path().to_owned(),
        Duration::from_millis(100),
        active.changes(),
        move |changed, _| {
            if changed {
                let _ = send.try_send(());
            }
        },
    ));
    file_question(home.path(), "q1");
    signalled(&mut receive).await;
    let replaced = home.path().join("replaced-queue");
    std::fs::rename(approval::queue_dir(home.path()), &replaced).unwrap();
    std::fs::remove_dir_all(&replaced).unwrap();
    signalled(&mut receive).await;
    assert!(approval::pending_requests(home.path()).unwrap().is_empty());
    assert!(
        approval::queue_dir(home.path())
            .join(".listening")
            .metadata()
            .unwrap()
            .modified()
            .unwrap()
            > UNIX_EPOCH,
        "reattaching a live prompt must renew the replacement queue immediately"
    );
    file_question(home.path(), "q2");
    signalled(&mut receive).await;
    let pending = approval::pending_requests(home.path()).unwrap();
    assert_eq!(
        pending
            .iter()
            .map(|request| request.id.as_str())
            .collect::<Vec<_>>(),
        ["q2"]
    );
    task.abort();
}

#[nuclei::test]
async fn native_heartbeat_keeps_listening_without_queue_reads_or_webview_commands() {
    let home = tempfile::tempdir().unwrap();
    let (send, mut receive) = mpsc::channel(8);
    let active = subscribed_prompt();
    let task = nuclei::spawn(watch_queue(
        home.path().to_owned(),
        Duration::from_millis(100),
        active.changes(),
        move |changed, _| {
            let _ = send.try_send(changed);
        },
    ));
    let mark = approval::queue_dir(home.path()).join(".listening");
    assert!(!signalled(&mut receive).await, "the startup queue is empty");
    let (mark_tx, mut mark_changed) = mpsc::channel(8);
    let mut mark_watcher = notify::recommended_watcher(move |event: notify::Result<Event>| {
        if event.is_ok() {
            let _ = mark_tx.try_send(());
        }
    })
    .unwrap();
    notify::Watcher::watch(
        &mut mark_watcher,
        &mark,
        notify::RecursiveMode::NonRecursive,
    )
    .unwrap();
    let stale = SystemTime::now() - Duration::from_secs(60);
    std::fs::OpenOptions::new()
        .write(true)
        .open(&mark)
        .unwrap()
        .set_modified(stale)
        .unwrap();
    nuclei::time::timeout(Duration::from_secs(5), async {
        while mark.metadata().unwrap().modified().unwrap() <= stale {
            signalled(&mut mark_changed).await;
        }
    })
    .await
    .expect("the Rust heartbeat did not renew the listener mark");
    assert!(
        receive.try_recv().is_err(),
        "heartbeats must not scan the queue"
    );
    task.abort();
}

#[nuclei::test]
async fn a_replaced_queue_root_reattaches_the_current_format_watch() {
    let home = tempfile::tempdir().unwrap();
    let (send, mut receive) = mpsc::channel(8);
    let active = subscribed_prompt();
    let task = nuclei::spawn(watch_queue(
        home.path().to_owned(),
        Duration::from_millis(100),
        active.changes(),
        move |changed, _| {
            if changed {
                let _ = send.try_send(());
            }
        },
    ));
    file_question(home.path(), "first");
    signalled(&mut receive).await;
    let replaced = home.path().join("replaced-queue-root");
    std::fs::rename(
        approval::queue_dir(home.path()).parent().unwrap(),
        &replaced,
    )
    .unwrap();
    std::fs::remove_dir_all(&replaced).unwrap();
    signalled(&mut receive).await;
    assert!(approval::pending_requests(home.path()).unwrap().is_empty());
    file_question(home.path(), "second");
    signalled(&mut receive).await;
    assert_eq!(
        approval::pending_requests(home.path()).unwrap()[0].id,
        "second"
    );
    task.abort();
}

#[nuclei::test]
async fn a_short_waiter_deadline_expires_without_waiting_for_the_heartbeat() {
    let home = tempfile::tempdir().unwrap();
    let queue = approval::prepare_listener(home.path()).unwrap();
    let (send, mut receive) = mpsc::channel(8);
    let active = subscribed_prompt();
    let task = nuclei::spawn(watch_queue(
        home.path().to_owned(),
        Duration::from_secs(60),
        active.changes(),
        move |changed, _| {
            let _ = send.try_send(changed);
        },
    ));
    assert!(!signalled(&mut receive).await);
    let mut request = question("short");
    request.expires_at_ms = now_ms() + 2_000;
    std::fs::write(
        queue.join("short.json"),
        serde_json::to_vec(&request).unwrap(),
    )
    .unwrap();
    while !signalled(&mut receive).await {}
    assert_eq!(approval::pending_requests(home.path()).unwrap().len(), 1);
    while !signalled(&mut receive).await {}
    assert!(approval::pending_requests(home.path()).unwrap().is_empty());
    task.abort();
}

#[test]
fn prompt_tokens_keep_other_mounts_and_windows_subscribed() {
    let mut subscriptions = PromptSubscriptions::default();
    let active = subscriptions.changes();
    assert!(!active.is_active());
    subscriptions.subscribe("main", "old".into());
    subscriptions.subscribe("main", "new".into());
    subscriptions.unsubscribe("main", "old");
    subscriptions.unsubscribe("second", "new");
    assert!(subscriptions.contains_window("main"));
    assert!(active.is_active());
    subscriptions.subscribe("second", "second".into());
    subscriptions.remove_window("main");
    assert!(active.is_active());
    subscriptions.unsubscribe("second", "second");
    assert!(!active.is_active());
}

#[nuclei::test]
async fn native_watch_advertises_only_while_a_prompt_is_subscribed() {
    let home = tempfile::tempdir().unwrap();
    let (send, mut receive) = mpsc::channel(8);
    let mut active = PromptSubscriptions::default();
    let (task, mut ticks) = spawn_watch_with_ticks(
        home.path().to_owned(),
        Duration::from_millis(20),
        active.changes(),
        move |changed, _| {
            if changed {
                let _ = send.try_send(changed);
            }
        },
    );
    let mark = approval::queue_dir(home.path()).join(".listening");
    file_question(home.path(), "q1");
    await_heartbeat_ticks(&mut ticks, 3).await;
    assert!(
        !mark.exists(),
        "startup without a prompt must not advertise"
    );
    assert!(receive.try_recv().is_err());

    active.subscribe("main", "prompt".into());
    assert!(signalled(&mut receive).await);
    assert!(mark.metadata().is_ok());
    active.unsubscribe("main", "prompt");
    let stale = SystemTime::now() - Duration::from_secs(60);
    std::fs::OpenOptions::new()
        .write(true)
        .open(&mark)
        .unwrap()
        .set_modified(stale)
        .unwrap();
    file_question(home.path(), "q2");
    await_heartbeat_ticks(&mut ticks, 3).await;
    assert_eq!(mark.metadata().unwrap().modified().unwrap(), stale);
    assert!(receive.try_recv().is_err());

    approval::mark_listening(home.path()).unwrap();
    let cli_mark = mark.metadata().unwrap().modified().unwrap();
    await_heartbeat_ticks(&mut ticks, 3).await;
    assert_eq!(
        mark.metadata().unwrap().modified().unwrap(),
        cli_mark,
        "unsubscribing must preserve a CLI listener's mark"
    );
    task.abort();
}

#[test]
fn listener_renewal_does_not_recreate_a_removed_home() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    std::fs::create_dir(&home).unwrap();
    let prompts = subscribed_prompt();
    let active = prompts.changes();
    let (send, _receive) = mpsc::channel(1);
    let watch = super::renew(&home, &send, &active, None).unwrap();
    std::fs::remove_dir_all(&home).unwrap();
    assert!(super::renew(&home, &send, &active, Some(watch)).is_none());
    assert!(approval::mark_listening(&home).is_err());
    assert!(!home.exists());
}

#[nuclei::test]
async fn an_unavailable_queue_does_not_advertise_a_prompt_listener() {
    let home = tempfile::tempdir().unwrap();
    let queue = approval::queue_dir(home.path());
    std::fs::create_dir_all(queue.parent().unwrap()).unwrap();
    std::fs::write(&queue, b"not a directory").unwrap();
    let active = subscribed_prompt();
    let (task, mut ticks) = spawn_watch_with_ticks(
        home.path().to_owned(),
        Duration::from_millis(20),
        active.changes(),
        |_, _| panic!("an unavailable queue must not be announced"),
    );
    await_heartbeat_ticks(&mut ticks, 3).await;
    assert!(!queue.join(".listening").exists());
    assert!(!task.is_finished(), "the native watcher must stay alive");
    assert!(task.cancel().await.is_none());
}

#[nuclei::test]
async fn an_incompatible_question_does_not_advertise_a_prompt_listener() {
    let home = tempfile::tempdir().unwrap();
    let queue = approval::prepare_listener(home.path()).unwrap();
    let mut value = serde_json::to_value(question("q1")).unwrap();
    value.as_object_mut().unwrap().remove("expires_at_ms");
    std::fs::write(queue.join("q1.json"), serde_json::to_vec(&value).unwrap()).unwrap();
    let active = subscribed_prompt();
    let (task, mut ticks) = spawn_watch_with_ticks(
        home.path().to_owned(),
        Duration::from_millis(20),
        active.changes(),
        |_, _| panic!("an incompatible queue must not be announced"),
    );
    await_heartbeat_ticks(&mut ticks, 3).await;
    assert_eq!(
        queue
            .join(".listening")
            .metadata()
            .unwrap()
            .modified()
            .unwrap(),
        UNIX_EPOCH
    );
    assert!(task.cancel().await.is_none());
}

#[cfg(target_os = "macos")]
#[test]
fn unrelated_home_changes_do_not_exhaust_watch_descriptors() {
    use std::os::unix::ffi::OsStrExt;
    const CHILD: &str = "GENTS_APPROVAL_WATCH_FD_TEST_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "plugin_approval::watch::tests::unrelated_home_changes_do_not_exhaust_watch_descriptors",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let mut limits = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: this subprocess owns its limits; the initialized rlimit storage is valid.
    assert_eq!(
        unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limits) },
        0
    );
    limits.rlim_cur = 256.min(limits.rlim_max);
    // SAFETY: only this test subprocess's soft limit changes, within its hard limit.
    assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limits) }, 0);
    #[expect(
        clippy::disallowed_methods,
        reason = "subprocess entry point must lower RLIMIT_NOFILE before starting the test runtime"
    )]
    gents_store::test_support::test_edge()
        .block_on(async {
            let home = tempfile::tempdir().unwrap();
            let unrelated = home.path().join("unrelated-pack");
            std::fs::create_dir(&unrelated).unwrap();
            for index in 0..512 {
                std::fs::write(
                    unrelated.join(format!("schema-{index}.graphql")),
                    "type Example",
                )
                .unwrap();
            }
            let (send, mut receive) = mpsc::channel(1);
            let _watch = QueueWatch::start(home.path(), send).unwrap();
            std::fs::create_dir(home.path().join("unrelated-directory-change")).unwrap();
            assert!(
                nuclei::time::timeout(Duration::from_millis(500), receive.recv())
                    .await
                    .is_err(),
                "unrelated home change must not notify the approval queue watcher"
            );
            let unrelated = unrelated.canonicalize().unwrap();
            for fd in 0..256 {
                let mut path = [0 as libc::c_char; libc::MAXPATHLEN as usize];
                // SAFETY: F_GETPATH writes at most MAXPATHLEN bytes and succeeds
                // only with a terminated path; failed descriptors are ignored.
                if unsafe { libc::fcntl(fd, libc::F_GETPATH, path.as_mut_ptr()) } == 0 {
                    let path = unsafe { std::ffi::CStr::from_ptr(path.as_ptr()) };
                    let path = Path::new(std::ffi::OsStr::from_bytes(path.to_bytes()));
                    assert!(
                        !path.starts_with(&unrelated),
                        "approval watcher opened unrelated path {}",
                        path.display()
                    );
                }
            }
            let _headroom: Vec<_> = (0..64)
                .map(|_| std::fs::File::open(unrelated.join("schema-0.graphql")).unwrap())
                .collect();
            file_question(home.path(), "stillreadable");
            assert_eq!(approval::pending_requests(home.path()).unwrap().len(), 1);
        })
        .unwrap();
}

/// A queue read held inside the blocking pool: its entry is a pipe, whose read
/// waits until the writer this holds is dropped.
#[cfg(target_os = "linux")]
struct HeldRead {
    _writer: std::fs::File,
}

#[cfg(target_os = "linux")]
impl HeldRead {
    /// Answers once a read of the queue waits on the pipe.
    async fn entered(home: &Path) -> Self {
        let pipe = approval::queue_dir(home).join("held.json");
        let made = std::process::Command::new("mkfifo").arg(&pipe).status();
        assert!(made.unwrap().success());
        let opened = nuclei::task::spawn_blocking(move || {
            let writer = std::fs::OpenOptions::new().write(true).open(&pipe).unwrap();
            std::fs::remove_file(&pipe).unwrap();
            writer
        });
        let ceiling = gents_store::test_support::STALL_CEILING;
        let writer = nuclei::time::timeout(ceiling, opened).await;
        Self {
            _writer: writer.expect("no read of the queue began"),
        }
    }
}

#[cfg(target_os = "linux")]
#[nuclei::test(threads = 0)]
async fn a_question_filed_during_a_held_read_is_told_and_the_runtime_stays_free() {
    let home = tempfile::tempdir().unwrap();
    let (send, mut receive) = mpsc::channel(8);
    let active = subscribed_prompt();
    let task = nuclei::spawn(watch_queue(
        home.path().to_owned(),
        gents_store::test_support::UNREACHED_DEADLINE,
        active.changes(),
        move |_, requests| {
            let ids: Vec<_> = requests.into_iter().map(|request| request.id).collect();
            let _ = send.try_send(ids);
        },
    ));
    assert!(signalled(&mut receive).await.is_empty());
    let held = HeldRead::entered(home.path()).await;
    nuclei::spawn(async {}).await;
    file_question(home.path(), "q1");
    drop(held);
    while signalled(&mut receive).await != ["q1"] {}
    drop(active);
    task.await;
}

#[cfg(target_os = "linux")]
#[nuclei::test(threads = 0)]
async fn a_listener_dropped_during_a_held_read_is_not_marked_again() {
    let home = tempfile::tempdir().unwrap();
    let (send, mut receive) = mpsc::channel(8);
    let active = subscribed_prompt();
    let task = nuclei::spawn(watch_queue(
        home.path().to_owned(),
        gents_store::test_support::UNREACHED_DEADLINE,
        active.changes(),
        move |_, _| {
            let _ = send.try_send(());
        },
    ));
    signalled(&mut receive).await;
    let held = HeldRead::entered(home.path()).await;
    drop(active);
    let mark = approval::queue_dir(home.path()).join(".listening");
    let marked = std::fs::File::options().write(true).open(&mark).unwrap();
    marked.set_modified(UNIX_EPOCH).unwrap();
    drop(held);
    task.await;
    assert_eq!(mark.metadata().unwrap().modified().unwrap(), UNIX_EPOCH);
}
