//! Shared helpers for tests that emit or capture `tracing` events.
//!
//! `tracing-core` caches each callsite's interest process-wide. While exactly
//! one dispatcher is registered, a callsite that is first hit on a thread with
//! no scoped subscriber is cached as "never", using that thread's empty
//! default. A capture scoped on another thread then silently drops the event.
//! Every test that captures logs, and every test that can first-hit the same
//! callsites, takes `LOG_LOCK`, so a scoped subscriber never overlaps another
//! thread's first hit. See `tracing-core` `callsite::Callsites::rebuild_interest`
//! and its `JustOne` rebuilder.

use std::sync::{Mutex, MutexGuard, PoisonError};

static LOG_LOCK: Mutex<()> = Mutex::new(());

/// Serialises a test that emits `tracing` events outside a capture helper.
///
/// Hold the guard for the whole test. Do not call a capture helper while
/// holding it, because both take the same lock.
pub(crate) fn lock() -> MutexGuard<'static, ()> {
    LOG_LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Runs `f` with `subscriber` scoped to the current thread, under `LOG_LOCK`.
#[cfg(feature = "tracing")]
pub(crate) fn with_subscriber<S, T>(subscriber: S, f: impl FnOnce() -> T) -> T
where
    S: tracing::Subscriber + Send + Sync + 'static,
{
    let _guard = lock();
    tracing::subscriber::with_default(subscriber, f)
}

/// Runs `f` under a formatted subscriber and returns its result with the
/// captured output.
#[cfg(feature = "tracing")]
pub(crate) fn capture_fmt_output<T>(f: impl FnOnce() -> T) -> (T, String) {
    use std::io;
    use std::sync::Arc;

    #[derive(Clone, Default)]
    struct SharedBuf(Arc<Mutex<Vec<u8>>>);

    impl io::Write for SharedBuf {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let buf = SharedBuf::default();
    let writer_buf = buf.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer_buf.clone())
        .finish();

    let result = with_subscriber(subscriber, f);
    let logs = String::from_utf8(buf.0.lock().unwrap_or_else(PoisonError::into_inner).clone())
        .expect("captured logs should be UTF-8");
    (result, logs)
}
