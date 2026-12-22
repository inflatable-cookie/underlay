use std::sync::Mutex;
use std::time::Duration;

use tokio::time::Instant;

use crate::{JobRunnerShutdownError, ShutdownController};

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
            // The 1s shutdown reserves 200ms for interruption disposition, so
            // the drain deadline is 800ms after the signal.
            tokio::time::sleep(Duration::from_millis(700)).await;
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
        elapsed >= Duration::from_millis(700) && elapsed < Duration::from_secs(1),
        "job finishing before the drain deadline should return before the full timeout, elapsed={elapsed:?}"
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
        elapsed < Duration::from_secs(1),
        "interruption should reserve part of the shutdown window, elapsed={elapsed:?}"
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
        elapsed >= Duration::from_secs(4) && elapsed < Duration::from_secs(5),
        "second signal must not extend the original deadline (4s drain + completed work), elapsed={elapsed:?}"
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
