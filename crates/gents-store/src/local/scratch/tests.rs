use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use super::*;

const CLASS: ScratchClass = ScratchClass::Source;
const KEY: &str = "workspace";

fn scratch() -> (tempfile::TempDir, ScratchRoot) {
    let home = tempfile::tempdir().unwrap();
    let root = ScratchRoot::open(home.path()).unwrap();
    (home, root)
}

fn key_dir(home: &Path) -> std::path::PathBuf {
    home.join(SCRATCH_DIR_NAME).join("source").join(KEY)
}

fn pass(root: &ScratchRoot, liveness: OwnerLiveness) -> Vec<SweepPass> {
    root.observe()
        .unwrap()
        .into_iter()
        .map(|observation| root.settle(observation, liveness).unwrap())
        .collect()
}

#[test]
fn disposition_matches_the_lean_model() {
    use gents_lean_vocab::families::scratch_disposition as family;
    family::replay(|input: &family::Input<OwnerLiveness>| {
        disposition(input.liveness, input.held, input.same_generation)
    });
}

#[test]
fn stays_due_matches_the_lean_model() {
    use gents_lean_vocab::families::scratch_stays_due as family;
    family::replay(|input: &family::Input<OwnerLiveness>| {
        stays_due(input.liveness, input.held, input.same_generation)
    });
}

#[test]
fn request_settle_matches_the_lean_model() {
    use gents_lean_vocab::families::scratch_request_settled as family;
    family::replay(|input: &family::SettleInput| {
        let request = SweepRequest {
            raised: input.raised,
            settled: input.settled,
        }
        .settle(input.seen, input.stays_due);
        family::SettleOutput {
            settled: request.settled,
            due: request.due(),
        }
    });
}

#[test]
fn an_acquire_gives_a_private_attempt_directory_and_release_drops_it() {
    let (home, root) = scratch();
    let first = root.acquire(CLASS, KEY, "first").unwrap();
    let second = root.acquire(CLASS, KEY, "second").unwrap();
    assert_ne!(first.generation(), second.generation());
    for part in ScratchPart::ALL {
        first.dir(part).write("mine", b"first").unwrap();
        assert!(!second.dir(part).exists("mine"));
    }
    first.sealed().write("archive", b"sealed").unwrap();
    let attempts = key_dir(home.path()).join(ATTEMPTS_DIR_NAME);
    let dropped = attempts.join(first.generation().to_string());
    let kept = attempts.join(second.generation().to_string());

    first.release().unwrap();

    assert!(!dropped.exists());
    assert!(kept.is_dir());
    assert_eq!(second.sealed().read("archive").unwrap(), b"sealed");
}

#[test]
fn two_passes_that_read_one_generation_remove_the_directory_once() {
    let (home, root) = scratch();
    root.acquire(CLASS, KEY, "step").unwrap().release().unwrap();
    let first = root.observe().unwrap();
    let second = root.observe().unwrap();
    assert_eq!(first, second);

    let [first] = <[_; 1]>::try_from(first).unwrap();
    let [second] = <[_; 1]>::try_from(second).unwrap();
    let removed = root.settle(first, OwnerLiveness::Dead).unwrap();
    assert_eq!(removed.disposition, Disposition::Remove);
    assert!(!key_dir(home.path()).exists());

    let late = root.settle(second, OwnerLiveness::Dead).unwrap();
    assert_eq!(late.disposition, Disposition::Keep);
    assert_eq!(root.observe().unwrap(), Vec::new());
}

#[test]
fn a_generation_is_never_issued_again_after_its_directory_is_removed() {
    let (_home, root) = scratch();
    let first = root.acquire(CLASS, KEY, "step").unwrap();
    let issued = first.generation();
    first.release().unwrap();
    let stale = root.observe().unwrap().pop().unwrap();
    assert_eq!(
        pass(&root, OwnerLiveness::Dead)[0].disposition,
        Disposition::Remove
    );

    let other = root.acquire(CLASS, "another", "step").unwrap();
    let revived = root.acquire(CLASS, KEY, "step").unwrap();
    assert!(issued < other.generation() && other.generation() < revived.generation());
    revived
        .dir(ScratchPart::Src)
        .write("lib.rs", b"source")
        .unwrap();

    let late = root.settle(stale, OwnerLiveness::Dead).unwrap();

    assert_eq!(late.disposition, Disposition::Keep);
    assert_eq!(
        revived.dir(ScratchPart::Src).read("lib.rs").unwrap(),
        b"source"
    );
}

#[nuclei::test]
async fn an_acquire_during_the_liveness_read_voids_the_pass() {
    let (_home, root) = scratch();
    let first = root.acquire(CLASS, KEY, "step").unwrap();
    first.sealed().write("archive", b"sealed").unwrap();
    first.release().unwrap();
    let running = Mutex::new(None);

    let report = root
        .sweep(async |class, key: &str| {
            let lease = root.acquire(class, key, "step").unwrap();
            lease
                .dir(ScratchPart::Src)
                .write("lib.rs", b"source")
                .unwrap();
            running.lock().unwrap().replace(lease);
            OwnerLiveness::Dead
        })
        .await
        .unwrap();

    assert_eq!(
        report.passes,
        vec![SweepPass {
            class: CLASS,
            key: KEY.to_owned(),
            disposition: Disposition::Keep,
            stays_due: true,
        }]
    );
    let lease = running.lock().unwrap().take().unwrap();
    assert_eq!(
        lease.dir(ScratchPart::Src).read("lib.rs").unwrap(),
        b"source"
    );
    assert_eq!(lease.sealed().read("archive").unwrap(), b"sealed");
    let again = root.observe().unwrap();
    assert_eq!(again.len(), 1);
    assert!(again[0].held);
}

#[nuclei::test]
async fn an_unknown_owner_keeps_everything_and_stays_due() {
    let (home, root) = scratch();
    let orphan = root.acquire(CLASS, KEY, "exited").unwrap();
    orphan
        .dir(ScratchPart::Tmp)
        .write("partial", b"left")
        .unwrap();
    orphan.sealed().write("archive", b"sealed").unwrap();
    let attempt = key_dir(home.path())
        .join(ATTEMPTS_DIR_NAME)
        .join(orphan.generation().to_string());
    std::mem::forget(orphan);
    let sealed = key_dir(home.path()).join(SEALED_DIR_NAME).join("archive");

    let held = root
        .sweep(async |_, _: &str| OwnerLiveness::Dead)
        .await
        .unwrap();
    assert_eq!(held.passes, Vec::new());
    assert_eq!(root.release_exited(|holder| holder == "exited").unwrap(), 1);

    for _ in 0..2 {
        let report = root
            .sweep(async |_, _: &str| OwnerLiveness::Unknown)
            .await
            .unwrap();
        assert_eq!(report.passes.len(), 1);
        assert_eq!(report.passes[0].disposition, Disposition::Keep);
        assert_eq!(fs::read(attempt.join("tmp/partial")).unwrap(), b"left");
        assert_eq!(fs::read(&sealed).unwrap(), b"sealed");
    }

    let live = root
        .sweep(async |_, _: &str| OwnerLiveness::Live)
        .await
        .unwrap();
    assert_eq!(live.passes[0].disposition, Disposition::ClearTmp);
    assert!(!attempt.exists());
    assert_eq!(fs::read(&sealed).unwrap(), b"sealed");
    let settled = root
        .sweep(async |_, _: &str| OwnerLiveness::Dead)
        .await
        .unwrap();
    assert_eq!(settled.passes, Vec::new());

    root.request(CLASS, KEY).unwrap();
    let dead = root
        .sweep(async |_, _: &str| OwnerLiveness::Dead)
        .await
        .unwrap();
    assert_eq!(dead.passes[0].disposition, Disposition::Remove);
    assert!(!key_dir(home.path()).exists());
}

#[test]
fn a_boot_requests_every_key_and_a_held_one_waits_for_its_release() {
    let (home, root) = scratch();
    let lease = root.acquire(CLASS, KEY, "step").unwrap();
    lease
        .dir(ScratchPart::Out)
        .write("artifact", b"bytes")
        .unwrap();
    assert_eq!(root.observe().unwrap(), Vec::new());

    root.request_all().unwrap();
    let held = pass(&root, OwnerLiveness::Dead);
    assert_eq!(held[0].disposition, Disposition::Keep);
    assert!(!held[0].stays_due);
    assert_eq!(
        lease.dir(ScratchPart::Out).read("artifact").unwrap(),
        b"bytes"
    );
    assert_eq!(root.observe().unwrap(), Vec::new());

    drop(lease);
    assert_eq!(
        pass(&root, OwnerLiveness::Dead)[0].disposition,
        Disposition::Remove
    );
    assert!(!key_dir(home.path()).exists());
}

#[test]
fn concurrent_passes_never_touch_a_held_attempt() {
    const WORKERS: usize = 2;
    const ROUNDS: usize = 40;
    let (home, root) = scratch();
    let working = AtomicBool::new(true);

    std::thread::scope(|scope| {
        let sweepers: Vec<_> = (0..2)
            .map(|_| {
                scope.spawn(|| {
                    let reads = [
                        OwnerLiveness::Dead,
                        OwnerLiveness::Live,
                        OwnerLiveness::Unknown,
                    ];
                    let mut settled = 0;
                    while working.load(Ordering::Acquire) {
                        for observation in root.observe().unwrap() {
                            root.settle(observation, reads[settled % reads.len()])
                                .unwrap();
                            settled += 1;
                        }
                    }
                })
            })
            .collect();
        let workers: Vec<_> = (0..WORKERS)
            .map(|worker| {
                let root = &root;
                scope.spawn(move || {
                    let holder = format!("worker-{worker}");
                    for _ in 0..ROUNDS {
                        let lease = root.acquire(CLASS, KEY, &holder).unwrap();
                        for part in ScratchPart::ALL {
                            lease.dir(part).write("mine", &holder).unwrap();
                        }
                        root.request(CLASS, KEY).unwrap();
                        for part in ScratchPart::ALL {
                            assert_eq!(lease.dir(part).read("mine").unwrap(), holder.as_bytes());
                        }
                        lease.release().unwrap();
                    }
                })
            })
            .collect();
        let finished: Vec<_> = workers.into_iter().map(|worker| worker.join()).collect();
        working.store(false, Ordering::Release);
        for thread in sweepers
            .into_iter()
            .map(|sweeper| sweeper.join())
            .chain(finished)
        {
            thread.unwrap();
        }
    });

    root.request(CLASS, KEY).unwrap();
    pass(&root, OwnerLiveness::Dead);
    assert!(!key_dir(home.path()).exists());
    let next = root.acquire(CLASS, KEY, "after").unwrap();
    assert_eq!(next.generation(), (WORKERS * ROUNDS) as u64 + 1);
}

#[test]
fn a_key_is_one_name_beneath_its_class() {
    let (home, root) = scratch();
    let long = "k".repeat(MAX_KEY_BYTES + 1);
    for key in [
        "",
        ".",
        "..",
        "../escape",
        "a/b",
        "/abs",
        "Upper",
        "a b",
        "-flag",
        &long,
    ] {
        assert!(
            matches!(
                root.acquire(CLASS, key, "step"),
                Err(ScratchError::InvalidKey { .. })
            ),
            "{key:?}"
        );
    }
    assert!(!home.path().join(SCRATCH_DIR_NAME).join("source").exists());
    assert!(!home.path().join("escape").exists());
}

#[test]
fn nothing_is_created_or_removed_through_a_link() {
    let (home, root) = scratch();
    let outside = home.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("keep"), "keep").unwrap();
    let class_dir = home.path().join(SCRATCH_DIR_NAME).join("source");
    fs::create_dir_all(&class_dir).unwrap();
    std::os::unix::fs::symlink(&outside, class_dir.join("planted")).unwrap();

    let refused = root.acquire(CLASS, "planted", "step");
    assert!(
        matches!(refused, Err(ScratchError::Beneath(_))),
        "{refused:?}"
    );
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);

    let lease = root.acquire(CLASS, KEY, "step").unwrap();
    let tmp = lease.dir(ScratchPart::Tmp);
    assert!(matches!(
        tmp.write("../../../../../outside/escaped", b"out"),
        Err(BeneathError::Outside { .. })
    ));
    std::os::unix::fs::symlink(&outside, tmp.path().join("link")).unwrap();
    assert!(tmp.write("link/escaped", b"out").is_err());
    lease.release().unwrap();
    let removed = pass(&root, OwnerLiveness::Dead);
    assert_eq!(
        removed
            .iter()
            .map(|pass| (pass.key.as_str(), pass.disposition))
            .collect::<Vec<_>>(),
        [(KEY, Disposition::Remove)]
    );

    assert!(!key_dir(home.path()).exists());
    assert_eq!(fs::read_to_string(outside.join("keep")).unwrap(), "keep");
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);
}

#[test]
fn a_link_at_the_scratch_directory_or_its_lock_is_refused() {
    let outside = tempfile::tempdir().unwrap();

    let linked = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(outside.path(), linked.path().join(SCRATCH_DIR_NAME)).unwrap();
    let refused = ScratchRoot::open(linked.path());
    assert!(
        matches!(refused, Err(ScratchError::Beneath(_))),
        "{refused:?}"
    );

    let (home, root) = scratch();
    std::os::unix::fs::symlink(
        outside.path().join("lock"),
        home.path().join(SCRATCH_LOCK_FILE_NAME),
    )
    .unwrap();
    let refused = root.acquire(CLASS, KEY, "step");
    assert!(
        matches!(refused, Err(ScratchError::Beneath(_))),
        "{refused:?}"
    );

    assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
    assert!(!key_dir(home.path()).exists());
}

#[test]
fn a_registry_that_cannot_be_stored_fails_the_acquire_and_frees_the_lock() {
    let (home, root) = scratch();
    let staged = home.path().join(SCRATCH_DIR_NAME).join(format!(
        ".staging-{REGISTRY_FILE_NAME}-{}",
        std::process::id()
    ));
    fs::create_dir(&staged).unwrap();

    let refused = root.acquire(CLASS, KEY, "step");

    assert!(
        matches!(refused, Err(ScratchError::Beneath(_))),
        "{refused:?}"
    );
    let lock = fs::File::open(home.path().join(SCRATCH_LOCK_FILE_NAME)).unwrap();
    assert!(FileLock::try_exclusive(lock).is_ok());
    assert!(!key_dir(home.path()).exists());

    fs::remove_dir(&staged).unwrap();
    let lease = root.acquire(CLASS, KEY, "step").unwrap();
    assert_eq!(lease.generation(), 1);
}

#[test]
fn an_acquire_that_cannot_make_its_directories_withdraws_its_lease() {
    let (home, root) = scratch();
    fs::create_dir_all(key_dir(home.path())).unwrap();
    fs::write(
        key_dir(home.path()).join(ATTEMPTS_DIR_NAME),
        "not a directory",
    )
    .unwrap();

    let refused = root.acquire(CLASS, KEY, "step");

    assert!(
        matches!(refused, Err(ScratchError::Beneath(_))),
        "{refused:?}"
    );
    assert_eq!(root.release_exited(|_| true).unwrap(), 0);
    let removed = pass(&root, OwnerLiveness::Dead);
    assert_eq!(removed[0].disposition, Disposition::Remove);
    assert!(!key_dir(home.path()).exists());
    let lease = root.acquire(CLASS, KEY, "step").unwrap();
    assert_eq!(lease.generation(), 2);
}

#[test]
fn concurrent_first_users_of_a_home_all_take_the_lock() {
    const USERS: usize = 4;
    for _ in 0..200 {
        let (_home, root) = scratch();
        let together = std::sync::Barrier::new(USERS);
        std::thread::scope(|scope| {
            let users: Vec<_> = (0..USERS)
                .map(|_| {
                    scope.spawn(|| {
                        together.wait();
                        root.request_all()
                    })
                })
                .collect();
            for user in users {
                user.join().unwrap().unwrap();
            }
        });
    }
}

#[nuclei::test]
async fn a_pass_dropped_at_the_liveness_read_leaves_the_key_to_the_next_pass() {
    let (home, root) = scratch();
    root.acquire(CLASS, KEY, "step").unwrap().release().unwrap();
    let (entered, reached) = futures::channel::oneshot::channel();
    let entered = Mutex::new(Some(entered));
    {
        let dropped = root.sweep(async |_, _: &str| {
            let entered = entered.lock().unwrap().take();
            entered.unwrap().send(()).unwrap();
            futures::future::pending::<OwnerLiveness>().await
        });
        futures::pin_mut!(dropped);
        match futures::future::select(dropped, reached).await {
            futures::future::Either::Right((reached, _)) => reached.unwrap(),
            futures::future::Either::Left((ended, _)) => {
                panic!("the pass ended before its liveness read: {ended:?}")
            }
        }
    }
    assert!(key_dir(home.path()).is_dir());

    let next = root
        .sweep(async |_, _: &str| OwnerLiveness::Dead)
        .await
        .unwrap();

    assert_eq!(next.passes[0].disposition, Disposition::Remove);
    assert!(!key_dir(home.path()).exists());
}

#[test]
fn a_holder_is_asked_about_outside_the_lock_and_released_only_if_still_recorded() {
    let (_home, root) = scratch();
    let orphan = root.acquire(CLASS, KEY, "exited").unwrap();
    std::mem::forget(orphan);

    let released = root
        .release_exited(|holder| {
            root.acquire(CLASS, "another", "asking")
                .unwrap()
                .release()
                .unwrap();
            holder == "exited"
        })
        .unwrap();
    assert_eq!(released, 1);

    let running = Mutex::new(Some(root.acquire(CLASS, KEY, "step").unwrap()));
    let released = root
        .release_exited(|_| {
            drop(running.lock().unwrap().take());
            true
        })
        .unwrap();
    assert_eq!(released, 0);
}

#[nuclei::test]
async fn an_async_release_drops_the_attempt_and_requests_the_sweep() {
    let (home, root) = scratch();
    let lease = root.acquire(CLASS, KEY, "step").unwrap();
    let attempt = key_dir(home.path())
        .join(ATTEMPTS_DIR_NAME)
        .join(lease.generation().to_string());

    lease.release_async().await.unwrap();

    assert!(!attempt.exists());
    let swept = root
        .sweep(async |_, _: &str| OwnerLiveness::Dead)
        .await
        .unwrap();
    assert_eq!(swept.passes[0].disposition, Disposition::Remove);
    assert!(!key_dir(home.path()).exists());
}

fn recorded(generation: u64, leases: &[u64], request: SweepRequest) -> KeyRecord {
    KeyRecord {
        generation,
        leases: leases
            .iter()
            .map(|generation| LeaseRecord {
                generation: *generation,
                holder: "step".to_owned(),
            })
            .collect(),
        request,
    }
}

fn registry(last_generation: u64, key: &str, record: KeyRecord) -> Registry {
    Registry {
        last_generation,
        keys: BTreeMap::from([(CLASS, BTreeMap::from([(key.to_owned(), record)]))]),
    }
}

#[test]
fn a_registry_naming_what_it_never_issued_is_refused_before_it_names_a_path() {
    let (home, root) = scratch();
    let outside = home.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("keep"), "keep").unwrap();
    let due = SweepRequest {
        raised: 1,
        settled: 0,
    };

    root.store(&registry(1, "../../outside", recorded(1, &[], due)))
        .unwrap();
    assert!(matches!(
        root.observe(),
        Err(ScratchError::InvalidKey { .. })
    ));
    assert!(matches!(
        root.acquire(CLASS, KEY, "step"),
        Err(ScratchError::InvalidKey { .. })
    ));
    assert_eq!(fs::read_to_string(outside.join("keep")).unwrap(), "keep");

    let settled_ahead = SweepRequest {
        raised: 1,
        settled: 2,
    };
    for unissued in [
        recorded(2, &[], due),
        recorded(1, &[2], due),
        recorded(1, &[], settled_ahead),
    ] {
        root.store(&registry(1, KEY, unissued)).unwrap();
        let refused = root.acquire(CLASS, KEY, "step");
        assert!(
            matches!(refused, Err(ScratchError::Unissued { .. })),
            "{refused:?}"
        );
    }
    assert!(!key_dir(home.path()).exists());
}

#[test]
fn the_last_generation_and_the_last_request_are_refused_not_wrapped() {
    let (home, root) = scratch();
    root.store(&Registry {
        last_generation: u64::MAX,
        keys: BTreeMap::new(),
    })
    .unwrap();
    assert!(matches!(
        root.acquire(CLASS, KEY, "step"),
        Err(ScratchError::GenerationExhausted)
    ));
    assert!(!key_dir(home.path()).exists());

    let raised = SweepRequest {
        raised: u64::MAX,
        settled: 0,
    };
    root.store(&registry(1, KEY, recorded(1, &[], raised)))
        .unwrap();
    assert!(matches!(
        root.request(CLASS, KEY),
        Err(ScratchError::RequestExhausted)
    ));
    assert_eq!(root.observe().unwrap().len(), 1);
}
