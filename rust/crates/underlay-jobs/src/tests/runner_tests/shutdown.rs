use std::sync::Mutex;
use std::time::Duration;

use tokio::time::Instant;

use crate::{JobRunnerShutdownError, ShutdownController, ShutdownTiming};

use super::*;

fn hanging_handler(started_tx: tokio::sync::oneshot::Sender<()>) -> impl JobHandler {
    struct HangingHandler {
        started_tx: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    }

    #[async_trait]
    impl JobHandler for HangingHandler {
        fn job_type(&self) -> &'static str {
            "test.hanging"
        }

        async fn handle(&self, _job: Job) -> Result<(), JobHandlerError> {
            if let Some(tx) = self.started_tx.lock().unwrap().take() {
                let _ = tx.send(());
            }
            tokio::time::sleep(Duration::from_secs(60)).await;
            Ok(())
        }
    }

    HangingHandler {
        started_tx: Mutex::new(Some(started_tx)),
    }
}

#[tokio::test(start_paused = true)]
async fn job_finishing_before_drain_deadline_succeeds_and_stops_claims() {
    struct SlowFinisher {
        started_tx: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    }

    #[async_trait]
    impl JobHandler for SlowFinisher {
        fn job_type(&self) -> &'static str {
            "test.slow_finish"
        }

        async fn handle(&self, _job: Job) -> Result<(), JobHandlerError> {
            if let Some(tx) = self.started_tx.lock().unwrap().take() {
                let _ = tx.send(());
            }
            // Finishes immediately before the full 1s drain deadline.
            tokio::time::sleep(Duration::from_millis(990)).await;
            Ok(())
        }
    }

    let store = Arc::new(MemStore::default());
    let first = make_test_job("test.slow_finish");
    let first_id = first.id;
    let second = make_test_job("test.slow_finish");
    let second_id = second.id;
    store.queue.lock().unwrap().extend([first, second]);

    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let mut registry = JobRegistry::new();
    registry.register(SlowFinisher {
        started_tx: Mutex::new(Some(started_tx)),
    });
    let runner = JobRunner::new(store.clone(), registry);

    let controller = ShutdownController::new();
    let receiver = controller.receiver();
    let signal_controller = controller.clone();
    tokio::spawn(async move {
        started_rx.await.expect("handler should start");
        signal_controller.signal();
    });

    let started = Instant::now();
    runner
        .run_until_shutdown_with_timeout(&receiver, Duration::from_secs(1))
        .await
        .expect("finishing job should complete normally");
    let elapsed = started.elapsed();

    assert_eq!(store.successes.lock().unwrap().as_slice(), &[first_id]);
    assert!(store.interruptions.lock().unwrap().is_empty());
    assert!(store.failures.lock().unwrap().is_empty());
    assert_eq!(store.dead_letters.lock().unwrap().len(), 0);
    assert_eq!(
        store
            .queue
            .lock()
            .unwrap()
            .iter()
            .map(|j| j.id)
            .collect::<Vec<_>>(),
        vec![second_id],
        "shutdown must stop claiming after the in-flight job settles"
    );
    assert!(
        elapsed >= Duration::from_millis(990) && elapsed <= Duration::from_secs(1),
        "job finishing immediately before the drain deadline must succeed, elapsed={elapsed:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn unfinished_job_is_interrupted_and_retried_without_claiming_next() {
    let store = Arc::new(MemStore::default());
    let first = make_test_job("test.hanging");
    let first_id = first.id;
    let second = make_test_job("test.hanging");
    let second_id = second.id;
    store.queue.lock().unwrap().extend([first, second]);

    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let mut registry = JobRegistry::new();
    registry.register(hanging_handler(started_tx));
    let runner = JobRunner::new(store.clone(), registry);

    let controller = ShutdownController::new();
    let receiver = controller.receiver();
    let signal_controller = controller.clone();
    tokio::spawn(async move {
        started_rx.await.expect("handler should start");
        signal_controller.signal();
    });

    let started = Instant::now();
    runner
        .run_until_shutdown_with_timeout(&receiver, Duration::from_secs(1))
        .await
        .expect("unfinished job interruption should be recorded durably");
    let elapsed = started.elapsed();

    assert!(store.successes.lock().unwrap().is_empty());
    assert!(store.failures.lock().unwrap().is_empty());
    assert!(store.dead_letters.lock().unwrap().is_empty());
    let interruptions = store.interruptions.lock().unwrap();
    assert_eq!(interruptions.len(), 1);
    assert_eq!(interruptions[0].job_id, first_id);
    assert!(
        interruptions[0]
            .reason
            .contains("interrupted during graceful drain"),
        "reason should explain the interruption, got {:?}",
        interruptions[0].reason
    );
    assert_eq!(
        store
            .queue
            .lock()
            .unwrap()
            .iter()
            .map(|j| j.id)
            .collect::<Vec<_>>(),
        vec![second_id],
        "the shutdown must not claim another job after interrupting"
    );
    assert!(
        elapsed >= Duration::from_secs(1) && elapsed < Duration::from_secs(2),
        "unfinished work gets the full drain window before interruption, elapsed={elapsed:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn second_shutdown_signal_does_not_reset_deadline_or_duplicate_disposition() {
    let store = Arc::new(MemStore::default());
    let job = make_test_job("test.hanging");
    let job_id = job.id;
    store.queue.lock().unwrap().push(job);

    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let mut registry = JobRegistry::new();
    registry.register(hanging_handler(started_tx));
    let runner = JobRunner::new(store.clone(), registry);

    let controller = ShutdownController::new();
    let receiver = controller.receiver();
    let first_signal = controller.clone();
    let second_signal = controller.clone();
    tokio::spawn(async move {
        started_rx.await.expect("handler should start");
        first_signal.signal();
    });
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(1)).await;
        second_signal.signal();
    });

    let started = Instant::now();
    runner
        .run_until_shutdown_with_timeout(&receiver, Duration::from_secs(5))
        .await
        .expect("interruption should complete");
    let elapsed = started.elapsed();

    let interruptions = store.interruptions.lock().unwrap();
    assert_eq!(interruptions.len(), 1);
    assert_eq!(interruptions[0].job_id, job_id);
    assert!(
        elapsed >= Duration::from_secs(5) && elapsed < Duration::from_secs(6),
        "second signal must not extend the original deadline (5s drain + immediate disposition), elapsed={elapsed:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn panicking_job_during_shutdown_records_failure_not_interruption() {
    struct PanicsDuringDrain {
        started_tx: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    }

    #[async_trait]
    impl JobHandler for PanicsDuringDrain {
        fn job_type(&self) -> &'static str {
            "test.panic_during_shutdown"
        }

        async fn handle(&self, _job: Job) -> Result<(), JobHandlerError> {
            if let Some(tx) = self.started_tx.lock().unwrap().take() {
                let _ = tx.send(());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            panic!("handler crashed during shutdown drain");
        }
    }

    let store = Arc::new(MemStore::default());
    let job = make_test_job("test.panic_during_shutdown");
    let job_id = job.id;
    store.queue.lock().unwrap().push(job);

    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let mut registry = JobRegistry::new();
    registry.register(PanicsDuringDrain {
        started_tx: Mutex::new(Some(started_tx)),
    });
    let runner = JobRunner::new(store.clone(), registry);

    let controller = ShutdownController::new();
    let receiver = controller.receiver();
    let signal_controller = controller.clone();
    tokio::spawn(async move {
        started_rx.await.expect("handler should start");
        signal_controller.signal();
    });

    runner
        .run_until_shutdown_with_timeout(&receiver, Duration::from_secs(1))
        .await
        .expect("panicking handler must be isolated and recorded");

    assert_eq!(store.failures.lock().unwrap().as_slice(), &[job_id]);
    assert!(store.successes.lock().unwrap().is_empty());
    assert!(store.interruptions.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn interruption_write_failure_is_reported_during_shutdown() {
    let store = Arc::new(MemStore::default());
    *store.interrupt_errors.lock().unwrap() = true;
    store
        .queue
        .lock()
        .unwrap()
        .push(make_test_job("test.hanging"));

    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let mut registry = JobRegistry::new();
    registry.register(hanging_handler(started_tx));
    let runner = JobRunner::new(store.clone(), registry);

    let controller = ShutdownController::new();
    let receiver = controller.receiver();
    let signal_controller = controller.clone();
    tokio::spawn(async move {
        started_rx.await.expect("handler should start");
        signal_controller.signal();
    });

    let result = runner
        .run_until_shutdown_with_timeout(&receiver, Duration::from_secs(1))
        .await;

    assert!(
        matches!(result, Err(JobRunnerShutdownError::Store(_))),
        "failed interruption persistence must surface, got {result:?}"
    );
    assert!(store.successes.lock().unwrap().is_empty());
    assert!(store.failures.lock().unwrap().is_empty());
    assert!(store.interruptions.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn completed_handler_with_delayed_outcome_write_succeeds_without_duplicate_retry() {
    struct FinishesNearDeadline {
        started_tx: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    }

    #[async_trait]
    impl JobHandler for FinishesNearDeadline {
        fn job_type(&self) -> &'static str {
            "test.delayed_outcome_write"
        }

        async fn handle(&self, _job: Job) -> Result<(), JobHandlerError> {
            if let Some(tx) = self.started_tx.lock().unwrap().take() {
                let _ = tx.send(());
            }
            tokio::time::sleep(Duration::from_millis(900)).await;
            Ok(())
        }
    }

    let store = Arc::new(MemStore {
        mark_success_delay: Mutex::new(Some(Duration::from_millis(50))),
        ..Default::default()
    });
    let job = make_test_job("test.delayed_outcome_write");
    let job_id = job.id;
    store.queue.lock().unwrap().push(job);

    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let mut registry = JobRegistry::new();
    registry.register(FinishesNearDeadline {
        started_tx: Mutex::new(Some(started_tx)),
    });
    let runner = JobRunner::new(store.clone(), registry);

    let controller = ShutdownController::new();
    let receiver = controller.receiver();
    let signal_controller = controller.clone();
    tokio::spawn(async move {
        started_rx.await.expect("handler should start");
        signal_controller.signal();
    });

    let started = Instant::now();
    runner
        .run_until_shutdown_with_timing(
            &receiver,
            ShutdownTiming::new(Duration::from_secs(1))
                .with_settlement_timeout(Duration::from_secs(1)),
        )
        .await
        .expect("completed handler outcome write must settle even past the drain deadline");

    assert_eq!(store.successes.lock().unwrap().as_slice(), &[job_id]);
    assert!(store.interruptions.lock().unwrap().is_empty());
    assert!(store.failures.lock().unwrap().is_empty());
    assert!(
        started.elapsed() >= Duration::from_millis(950),
        "delayed outcome write should be awaited, elapsed={:?}",
        started.elapsed()
    );
}

#[tokio::test(start_paused = true)]
async fn permanently_stalled_outcome_write_is_bounded_and_records_resolution() {
    struct FinishesBeforeDeadline {
        started_tx: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    }

    #[async_trait]
    impl JobHandler for FinishesBeforeDeadline {
        fn job_type(&self) -> &'static str {
            "test.stalled_outcome_write"
        }

        async fn handle(&self, _job: Job) -> Result<(), JobHandlerError> {
            if let Some(tx) = self.started_tx.lock().unwrap().take() {
                let _ = tx.send(());
            }
            tokio::time::sleep(Duration::from_millis(900)).await;
            Ok(())
        }
    }

    let store = Arc::new(MemStore {
        mark_success_delay: Mutex::new(Some(Duration::from_secs(60))),
        ..Default::default()
    });
    let job = make_test_job("test.stalled_outcome_write");
    let job_id = job.id;
    store.queue.lock().unwrap().push(job);

    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let mut registry = JobRegistry::new();
    registry.register(FinishesBeforeDeadline {
        started_tx: Mutex::new(Some(started_tx)),
    });
    let runner = JobRunner::new(store.clone(), registry);

    let controller = ShutdownController::new();
    let receiver = controller.receiver();
    let signal_controller = controller.clone();
    tokio::spawn(async move {
        started_rx.await.expect("handler should start");
        signal_controller.signal();
    });

    let started = Instant::now();
    runner
        .run_until_shutdown_with_timing(
            &receiver,
            ShutdownTiming::new(Duration::from_secs(1))
                .with_settlement_timeout(Duration::from_millis(300)),
        )
        .await
        .expect("stalled outcome write must fall back to durable resolution");

    // signal + 1s drain, then durable fallback resolution inside settlement.
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_secs(1) && elapsed < Duration::from_secs(2),
        "shutdown must stay bounded rather than wait for the 60s write, elapsed={elapsed:?}"
    );
    assert!(store.successes.lock().unwrap().is_empty());
    let resolutions = store.outcome_resolutions.lock().unwrap();
    assert_eq!(resolutions.len(), 1);
    assert_eq!(resolutions[0].0, job_id);
    assert_eq!(resolutions[0].1, crate::JobOutcomeResolution::Succeeded);
    assert!(store.interruptions.lock().unwrap().is_empty());
    assert!(store.failures.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn failed_shutdown_marker_continues_drain_and_records_disposition() {
    let store = Arc::new(MemStore {
        marker_fails: true,
        ..Default::default()
    });
    let job = make_test_job("test.hanging");
    let job_id = job.id;
    store.queue.lock().unwrap().push(job);
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let mut registry = JobRegistry::new();
    registry.register(hanging_handler(started_tx));
    let runner = JobRunner::new(store.clone(), registry);
    let controller = ShutdownController::new();
    let receiver = controller.receiver();
    let signal = controller.clone();
    tokio::spawn(async move {
        started_rx.await.expect("handler should start");
        signal.signal();
    });
    runner
        .run_until_shutdown_with_timing(&receiver, ShutdownTiming::new(Duration::from_secs(1)))
        .await
        .expect("marker failure must still dispose unfinished work");
    let interruptions = store.interruptions.lock().unwrap();
    assert_eq!(interruptions.len(), 1);
    assert_eq!(interruptions[0].job_id, job_id);
}

#[tokio::test(start_paused = true)]
async fn slow_shutdown_marker_does_not_stall_handler_finishing_before_limit() {
    struct FinishesNearDeadline {
        started_tx: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    }

    #[async_trait]
    impl JobHandler for FinishesNearDeadline {
        fn job_type(&self) -> &'static str {
            "test.slow_marker_finish"
        }

        async fn handle(&self, _job: Job) -> Result<(), JobHandlerError> {
            if let Some(tx) = self.started_tx.lock().unwrap().take() {
                let _ = tx.send(());
            }
            tokio::time::sleep(Duration::from_millis(990)).await;
            Ok(())
        }
    }

    let store = Arc::new(MemStore {
        marker_delay: Mutex::new(Some(Duration::from_secs(30))),
        ..Default::default()
    });
    let job = make_test_job("test.slow_marker_finish");
    let job_id = job.id;
    store.queue.lock().unwrap().push(job);
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let mut registry = JobRegistry::new();
    registry.register(FinishesNearDeadline {
        started_tx: Mutex::new(Some(started_tx)),
    });
    let runner = JobRunner::new(store.clone(), registry);
    let controller = ShutdownController::new();
    let receiver = controller.receiver();
    let signal = controller.clone();
    tokio::spawn(async move {
        started_rx.await.expect("handler should start");
        signal.signal();
    });
    runner
        .run_until_shutdown_with_timing(&receiver, ShutdownTiming::new(Duration::from_secs(1)))
        .await
        .expect("slow marker must not block a handler finishing near the limit");
    assert_eq!(store.successes.lock().unwrap().as_slice(), &[job_id]);
    assert!(store.interruptions.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn hanging_fetch_is_bounded_and_reconciled_at_drain_deadline() {
    let store = Arc::new(MemStore {
        hang_fetch: true,
        ..Default::default()
    });
    let mut registry = JobRegistry::new();
    registry.register(TestHandler);
    let runner = JobRunner::new(store.clone(), registry);

    let controller = ShutdownController::new();
    let receiver = controller.receiver();
    let signal = controller.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        signal.signal();
    });

    let started = Instant::now();
    runner
        .run_until_shutdown_with_timing(
            &receiver,
            ShutdownTiming::new(Duration::from_millis(100))
                .with_settlement_timeout(Duration::from_millis(100)),
        )
        .await
        .expect("hanging fetch should reconcile and stop at the deadline");
    assert_eq!(started.elapsed(), Duration::from_millis(120));
    let calls = store.reconcile_calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].contains("ambiguous claim preserved for retry"));
}

#[tokio::test(start_paused = true)]
async fn unsupported_claim_reconciliation_fails_bounded_without_fetching() {
    let store = Arc::new(MemStore {
        hang_fetch: true,
        unsupported_claim_fetch: true,
        ..Default::default()
    });
    let job = make_test_job("test");
    let job_id = job.id;
    store.queue.lock().unwrap().push(job);
    let mut registry = JobRegistry::new();
    registry.register(TestHandler);
    let runner = JobRunner::new(store.clone(), registry);

    let controller = ShutdownController::new();
    let receiver = controller.receiver();
    let started = Instant::now();
    let result = runner
        .run_until_shutdown_with_timing(&receiver, ShutdownTiming::new(Duration::from_secs(30)))
        .await;
    assert!(
        matches!(
            result,
            Err(JobRunnerShutdownError::ClaimReconciliationUnsupported { .. })
        ),
        "unsupported reconciliation must fail explicitly, got {result:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(store.queue.lock().unwrap()[0].id, job_id);
    assert!(store.reconcile_calls.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn already_signaled_receiver_stops_before_claiming() {
    let store = Arc::new(MemStore::default());
    let job = make_test_job("test");
    let job_id = job.id;
    store.queue.lock().unwrap().push(job);

    let mut registry = JobRegistry::new();
    registry.register(TestHandler);
    let runner = JobRunner::new(store.clone(), registry);

    let controller = ShutdownController::new();
    controller.signal();
    let receiver = controller.receiver();

    let result = runner
        .run_until_shutdown_with_timeout(&receiver, Duration::from_secs(1))
        .await;
    assert!(result.is_ok());
    assert!(store.successes.lock().unwrap().is_empty());
    assert_eq!(store.queue.lock().unwrap()[0].id, job_id);
}

#[tokio::test(start_paused = true)]
async fn stalled_heartbeat_does_not_block_shutdown_or_ready_handler() {
    struct FinishesAfterOneSecond {
        started_tx: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    }

    #[async_trait]
    impl JobHandler for FinishesAfterOneSecond {
        fn job_type(&self) -> &'static str {
            "test.stalled_heartbeat"
        }

        async fn handle(&self, _job: Job) -> Result<(), JobHandlerError> {
            if let Some(tx) = self.started_tx.lock().unwrap().take() {
                let _ = tx.send(());
            }
            tokio::time::sleep(Duration::from_millis(1100)).await;
            Ok(())
        }
    }

    let store = Arc::new(MemStore {
        heartbeat_stalled: true,
        ..Default::default()
    });
    let job = make_test_job("test.stalled_heartbeat");
    let job_id = job.id;
    store.queue.lock().unwrap().push(job);
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let mut registry = JobRegistry::new();
    registry.register(FinishesAfterOneSecond {
        started_tx: Mutex::new(Some(started_tx)),
    });
    let runner = JobRunner::new(store.clone(), registry);
    let controller = ShutdownController::new();
    let receiver = controller.receiver();
    let signal = controller.clone();
    tokio::spawn(async move {
        started_rx.await.expect("handler should start");
        tokio::time::sleep(Duration::from_millis(50)).await;
        signal.signal();
    });
    tokio::time::timeout(
        Duration::from_secs(3),
        runner
            .run_until_shutdown_with_timing(&receiver, ShutdownTiming::new(Duration::from_secs(2))),
    )
    .await
    .expect("stalled heartbeat must not hang shutdown or handler")
    .expect("runner should finish");
    assert_eq!(store.successes.lock().unwrap().as_slice(), &[job_id]);
    assert!(store.interruptions.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn lost_claim_heartbeat_aborts_handler_and_reports_lost_ownership() {
    struct HangingHandler;

    #[async_trait]
    impl JobHandler for HangingHandler {
        fn job_type(&self) -> &'static str {
            "test.lost_heartbeat"
        }

        async fn handle(&self, _job: Job) -> Result<(), JobHandlerError> {
            std::future::pending::<()>().await;
            Ok(())
        }
    }

    let store = Arc::new(MemStore {
        heartbeat_lost: true,
        ..Default::default()
    });
    let job = make_test_job("test.lost_heartbeat");
    let job_id = job.id;
    let mut registry = JobRegistry::new();
    registry.register(HangingHandler);
    let runner = JobRunner::new(store.clone(), registry);
    let controller = ShutdownController::new();
    let receiver = controller.receiver();
    let outcome = tokio::time::timeout(
        Duration::from_secs(2),
        runner.process_claimed_job_until_shutdown(
            &job,
            &receiver,
            ShutdownTiming::new(Duration::from_secs(5)),
        ),
    )
    .await
    .expect("heartbeat loss must be observed")
    .expect("heartbeat loss should abort without a handler error");
    assert_eq!(
        outcome,
        crate::runner::ClaimedShutdownOutcome::LostOwnership
    );
    assert!(store.successes.lock().unwrap().is_empty());
    assert!(store.failures.lock().unwrap().is_empty());
    assert!(store.interruptions.lock().unwrap().is_empty());
    let _ = job_id;
}

#[tokio::test(start_paused = true)]
async fn unavailable_heartbeat_interrupts_handler_before_stale_recovery() {
    struct HangingHandler;

    #[async_trait]
    impl JobHandler for HangingHandler {
        fn job_type(&self) -> &'static str {
            "test.heartbeat_unavailable"
        }

        async fn handle(&self, _job: Job) -> Result<(), JobHandlerError> {
            std::future::pending::<()>().await;
            Ok(())
        }
    }

    let store = Arc::new(MemStore {
        heartbeat_stalled: true,
        ..Default::default()
    });
    let job = make_test_job("test.heartbeat_unavailable");
    let job_id = job.id;
    let mut registry = JobRegistry::new();
    registry.register(HangingHandler);
    let runner = JobRunner::new(store.clone(), registry);
    let controller = ShutdownController::new();
    let receiver = controller.receiver();
    let outcome = tokio::time::timeout(
        Duration::from_secs(5),
        runner.process_claimed_job_until_shutdown(
            &job,
            &receiver,
            ShutdownTiming::new(Duration::from_secs(10)),
        ),
    )
    .await
    .expect("unavailable heartbeat must be bounded")
    .expect("unavailable heartbeat should interrupt without a store error");
    assert_eq!(outcome, crate::runner::ClaimedShutdownOutcome::Interrupted);
    let interruptions = store.interruptions.lock().unwrap();
    assert_eq!(interruptions.len(), 1);
    assert_eq!(interruptions[0].job_id, job_id);
    assert!(interruptions[0].reason.contains("heartbeat"));
}

#[tokio::test(start_paused = true)]
async fn failing_heartbeat_interrupts_handler_before_stale_recovery() {
    struct HangingHandler;

    #[async_trait]
    impl JobHandler for HangingHandler {
        fn job_type(&self) -> &'static str {
            "test.heartbeat_failing"
        }

        async fn handle(&self, _job: Job) -> Result<(), JobHandlerError> {
            std::future::pending::<()>().await;
            Ok(())
        }
    }

    let store = Arc::new(MemStore {
        heartbeat_errors: true,
        ..Default::default()
    });
    let job = make_test_job("test.heartbeat_failing");
    let job_id = job.id;
    let mut registry = JobRegistry::new();
    registry.register(HangingHandler);
    let runner = JobRunner::new(store.clone(), registry);
    let controller = ShutdownController::new();
    let receiver = controller.receiver();
    let outcome = tokio::time::timeout(
        Duration::from_secs(5),
        runner.process_claimed_job_until_shutdown(
            &job,
            &receiver,
            ShutdownTiming::new(Duration::from_secs(10)),
        ),
    )
    .await
    .expect("failing heartbeat must be bounded")
    .expect("failing heartbeat should interrupt without a store error");
    assert_eq!(outcome, crate::runner::ClaimedShutdownOutcome::Interrupted);
    let interruptions = store.interruptions.lock().unwrap();
    assert_eq!(interruptions.len(), 1);
    assert_eq!(interruptions[0].job_id, job_id);
    assert!(interruptions[0].reason.contains("heartbeat"));
}
