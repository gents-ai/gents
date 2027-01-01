use super::*;
use crate::test_support::doubles::BudgetExecutor;

#[nuclei::test]
async fn shared_trial_budget_reuses_capacity_across_runs_without_exceeding_ceiling() {
    let (launching, pack) = launching("captured_rows_count").await;
    let mut a = request(&launching, &pack, "budget-a");
    one_slot(&mut a);
    a.trials_per_case = 2;
    let mut b = a.clone();
    b.run_id = "budget-b".into();
    let a = prepare_run(&launching.access, &a, Isolation::Embedded)
        .await
        .unwrap();
    let b = prepare_run(&launching.access, &b, Isolation::Embedded)
        .await
        .unwrap();
    let (started, mut starts) = nuclei::sync::mpsc::unbounded_channel();
    let executor = BudgetExecutor {
        started,
        active: 0.into(),
        peak: 0.into(),
    };
    let recorder = DocumentRecorder::new(&launching.access);
    let registry = CheckRegistry::builtin();
    let mut opts = options();
    opts.trial_budget = Some(TrialBudget::new(2).unwrap());
    let observe = async {
        let first = starts.recv().await.unwrap();
        let second = starts.recv().await.unwrap();
        assert_eq!(executor.active.load(Ordering::SeqCst), 2);
        first.1.send(()).unwrap();
        let third = starts.recv().await.unwrap();
        assert_eq!(
            executor.active.load(Ordering::SeqCst),
            2,
            "freed capacity is used while another run remains active"
        );
        third.1.send(()).unwrap();
        second.1.send(()).unwrap();
        starts.recv().await.unwrap().1.send(()).unwrap();
    };
    let (a_result, b_result, ()) = nuclei::join!(
        execute_frozen(
            &a,
            &recorder,
            &executor,
            &registry,
            CancellationToken::new(),
            &opts
        ),
        execute_frozen(
            &b,
            &recorder,
            &executor,
            &registry,
            CancellationToken::new(),
            &opts
        ),
        observe,
    );
    assert_eq!(a_result.unwrap().completed, 2);
    assert_eq!(b_result.unwrap().completed, 2);
    assert_eq!(executor.peak.load(Ordering::SeqCst), 2);
    assert_eq!(opts.trial_budget.as_ref().unwrap().available_permits(), 2);
}

#[nuclei::test]
async fn cancelled_budget_wait_creates_no_attempt_and_does_not_leak_capacity() {
    assert!(TrialBudget::new(0).is_err());
    let (launching, pack) = launching("captured_rows_count").await;
    let mut request = request(&launching, &pack, "budget-cancelled");
    one_slot(&mut request);
    let frozen = prepare_run(&launching.access, &request, Isolation::Embedded)
        .await
        .unwrap();
    let budget = TrialBudget::new(1).unwrap();
    let held = budget.acquire_many(1).await.unwrap();
    let cancel = CancellationToken::new();
    let executor = ScriptedExecutor::new().with_default(passed());
    let recorder = DocumentRecorder::new(&launching.access);
    let registry = CheckRegistry::builtin();
    let progress = ProgressWriter::new(&frozen.run_dir);
    let views = ViewWriter::default();
    let stop = AtomicBool::new(false);
    let admission_stopped = CancellationToken::new();
    let planned = plan(
        &frozen.record.origin,
        &request.run_id,
        &[],
        request.max_infra_retries,
    );
    let provider = crate::runner::outage::ProviderGate::new(&options());
    let context = TrialContext {
        provider: &provider,
        frozen: &frozen,
        recorder: &recorder,
        executor: &executor,
        registry: &registry,
        cancel: &cancel,
        trial_budget: Some(&budget),
        budget_priority: BudgetPriority::Normal,
        trial_timeout: None,
        progress: &progress,
        views: &views,
    };
    let trial = execute_trial(
        &context,
        &planned[0],
        &stop,
        &admission_stopped,
        None,
        |_| {},
    );
    let mut trial = std::pin::pin!(trial);
    assert!(futures::poll!(&mut trial).is_pending());
    cancel.cancel();
    assert!(matches!(trial.await.unwrap(), Slot::Skipped));
    assert!(recorder
        .load_trials(launching.owner(), &request.run_id)
        .await
        .unwrap()
        .is_empty());
    drop(held);
    assert_eq!(budget.available_permits(), 1);
    let mut opts = options();
    opts.trial_budget = Some(budget.clone());
    let outcome = execute_frozen(
        &frozen,
        &recorder,
        &executor,
        &registry,
        CancellationToken::new(),
        &opts,
    )
    .await
    .unwrap();
    assert_eq!(outcome.completed, 1);
    assert_eq!(outcome.abandoned, 0);
    assert_eq!(budget.available_permits(), 1);
}

#[nuclei::test]
async fn stopped_budget_wait_finishes_without_waiting_for_unrelated_capacity() {
    assert!(TrialBudget::new(0).is_err());
    let (launching, pack) = launching("captured_rows_count").await;
    let mut request = request(&launching, &pack, "budget-cancelled");
    one_slot(&mut request);
    let frozen = prepare_run(&launching.access, &request, Isolation::Embedded)
        .await
        .unwrap();
    let budget = TrialBudget::new(1).unwrap();
    let held = budget.acquire_many(1).await.unwrap();
    let cancel = CancellationToken::new();
    let executor = ScriptedExecutor::new().with_default(passed());
    let recorder = DocumentRecorder::new(&launching.access);
    let registry = CheckRegistry::builtin();
    let progress = ProgressWriter::new(&frozen.run_dir);
    let views = ViewWriter::default();
    let stop = AtomicBool::new(false);
    let admission_stopped = CancellationToken::new();
    let planned = plan(
        &frozen.record.origin,
        &request.run_id,
        &[],
        request.max_infra_retries,
    );
    let provider = crate::runner::outage::ProviderGate::new(&options());
    let context = TrialContext {
        provider: &provider,
        frozen: &frozen,
        recorder: &recorder,
        executor: &executor,
        registry: &registry,
        cancel: &cancel,
        trial_budget: Some(&budget),
        budget_priority: BudgetPriority::Normal,
        trial_timeout: None,
        progress: &progress,
        views: &views,
    };
    let trial = execute_trial(
        &context,
        &planned[0],
        &stop,
        &admission_stopped,
        None,
        |_| {},
    );
    let mut trial = std::pin::pin!(trial);
    assert!(futures::poll!(&mut trial).is_pending());
    stop.store(true, Ordering::Relaxed);
    admission_stopped.cancel();
    assert!(matches!(
        futures::poll!(&mut trial),
        std::task::Poll::Ready(Ok(Slot::Skipped))
    ));
    assert!(recorder
        .load_trials(launching.owner(), &request.run_id)
        .await
        .unwrap()
        .is_empty());
    drop(held);
    assert_eq!(budget.available_permits(), 1);
    let mut opts = options();
    opts.trial_budget = Some(budget.clone());
    let outcome = execute_frozen(
        &frozen,
        &recorder,
        &executor,
        &registry,
        CancellationToken::new(),
        &opts,
    )
    .await
    .unwrap();
    assert_eq!(outcome.completed, 1);
    assert_eq!(outcome.abandoned, 0);
    assert_eq!(budget.available_permits(), 1);
}

#[nuclei::test]
async fn embedded_run_holds_trials_to_the_process_ceiling() {
    let (launching, pack) = launching("captured_rows_count").await;
    let mut request = request(&launching, &pack, "embedded-ceiling");
    one_slot(&mut request);
    let trials = EMBEDDED_TRIAL_CEILING + 2;
    request.trials_per_case = trials as u32;
    request.concurrency = (EMBEDDED_TRIAL_CEILING * 4) as u32;
    let frozen = prepare_run(&launching.access, &request, Isolation::Embedded)
        .await
        .unwrap();
    let (started, mut starts) = nuclei::sync::mpsc::unbounded_channel();
    let executor = BudgetExecutor {
        started,
        active: 0.into(),
        peak: 0.into(),
    };
    let recorder = DocumentRecorder::new(&launching.access);
    let registry = CheckRegistry::builtin();
    let opts = options();
    let observe = async {
        let mut held = Vec::new();
        for _ in 0..EMBEDDED_TRIAL_CEILING {
            held.push(starts.recv().await.unwrap());
        }
        for _ in 0..64 {
            nuclei::task::yield_now().await;
        }
        assert_eq!(
            executor.active.load(Ordering::SeqCst),
            EMBEDDED_TRIAL_CEILING,
            "no embedded trial starts beyond the ceiling while the others run"
        );
        for (_, release) in held {
            release.send(()).unwrap();
        }
        for _ in EMBEDDED_TRIAL_CEILING..trials {
            starts.recv().await.unwrap().1.send(()).unwrap();
        }
    };
    let (outcome, ()) = nuclei::join!(
        execute_frozen(
            &frozen,
            &recorder,
            &executor,
            &registry,
            CancellationToken::new(),
            &opts
        ),
        observe,
    );
    assert_eq!(outcome.unwrap().completed, trials as u32);
    assert_eq!(executor.peak.load(Ordering::SeqCst), EMBEDDED_TRIAL_CEILING);
}

#[test]
fn trial_ceiling_holds_only_embedded_trials() {
    assert_eq!(
        trial_ceiling(16, Isolation::Embedded),
        EMBEDDED_TRIAL_CEILING
    );
    assert_eq!(trial_ceiling(2, Isolation::Embedded), 2);
    assert_eq!(trial_ceiling(0, Isolation::Embedded), 1);
    assert_eq!(
        trial_ceiling(16, Isolation::Contained),
        EMBEDDED_TRIAL_CEILING,
        "contained trials are embedded trials"
    );
    assert_eq!(trial_ceiling(16, Isolation::Process), 16);
}

#[nuclei::test]
async fn pooled_budget_priority_overtakes_queued_normal_waiters_and_drops_cancelled_cleanly() {
    let budget = TrialBudget::new(1).unwrap();
    let held = budget.acquire_many(1).await.unwrap();

    let mut normal_1 = std::pin::pin!(budget.acquire_with_priority(1, BudgetPriority::Normal));
    let mut normal_2 = std::pin::pin!(budget.acquire_with_priority(1, BudgetPriority::Normal));
    assert!(futures::poll!(&mut normal_1).is_pending());
    assert!(futures::poll!(&mut normal_2).is_pending());

    {
        let mut cancelled_pooled =
            std::pin::pin!(budget.acquire_with_priority(1, BudgetPriority::Pooled));
        assert!(futures::poll!(&mut cancelled_pooled).is_pending());
    }
    let mut pooled = std::pin::pin!(budget.acquire_with_priority(1, BudgetPriority::Pooled));
    assert!(futures::poll!(&mut pooled).is_pending());

    drop(held);
    let std::task::Poll::Ready(Ok(pooled_permit)) = futures::poll!(&mut pooled) else {
        panic!("pooled waiter must receive freed permit ahead of queued normal waiters");
    };
    assert!(futures::poll!(&mut normal_1).is_pending());
    assert!(futures::poll!(&mut normal_2).is_pending());

    drop(pooled_permit);
    let std::task::Poll::Ready(Ok(normal_1_permit)) = futures::poll!(&mut normal_1) else {
        panic!("first normal waiter must receive permit once pooled queue drains");
    };
    assert!(futures::poll!(&mut normal_2).is_pending());

    drop(normal_1_permit);
    let std::task::Poll::Ready(Ok(normal_2_permit)) = futures::poll!(&mut normal_2) else {
        panic!("second normal waiter must receive permit in FIFO order");
    };
    drop(normal_2_permit);
    assert_eq!(budget.available_permits(), 1);
}

#[nuclei::test]
async fn cancelling_multi_permit_head_waiter_unblocks_smaller_waiter_behind_it() {
    let budget = TrialBudget::new(2).unwrap();
    let held = budget.acquire_many(1).await.unwrap();
    assert_eq!(budget.available_permits(), 1);

    let mut small = std::pin::pin!(budget.acquire_many(1));
    {
        let mut large_head = std::pin::pin!(budget.acquire_many(2));
        assert!(futures::poll!(&mut large_head).is_pending());
        assert!(futures::poll!(&mut small).is_pending());
    }

    let std::task::Poll::Ready(Ok(small_permit)) = futures::poll!(&mut small) else {
        panic!(
            "cancelling needed=2 head waiter must immediately unblock needed=1 waiter behind it"
        );
    };
    assert_eq!(budget.available_permits(), 0);
    drop(small_permit);
    drop(held);
    assert_eq!(budget.available_permits(), 2);
}

#[nuclei::test]
async fn dropping_notified_waiter_returns_permit_to_next_waiter() {
    let budget = TrialBudget::new(1).unwrap();
    let held = budget.acquire_many(1).await.unwrap();

    let mut second = std::pin::pin!(budget.acquire_many(1));
    {
        let mut first = std::pin::pin!(budget.acquire_many(1));
        assert!(futures::poll!(&mut first).is_pending());
        assert!(futures::poll!(&mut second).is_pending());
        drop(held);
    }

    let std::task::Poll::Ready(Ok(second_permit)) = futures::poll!(&mut second) else {
        panic!("permit handed to dropped waiter must return immediately to the next waiter");
    };
    drop(second_permit);
    assert_eq!(budget.available_permits(), 1);
}
