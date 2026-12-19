use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

use axum::http::{
    header::{IF_MATCH, IF_NONE_MATCH},
    HeaderMap, HeaderValue,
};

use crate::caching::{
    etag_header_value, if_match_matches, if_none_match_matches, strong_etag_for_version,
    weak_etag_for_bytes, MicroCache, SingleFlight,
};

#[test]
fn weak_etag_is_stable_for_same_bytes() {
    let a = weak_etag_for_bytes(br#"{"a":1}"#);
    let b = weak_etag_for_bytes(br#"{"a":1}"#);
    let c = weak_etag_for_bytes(br#"{"a":2}"#);

    assert_eq!(a, b);
    assert_ne!(a, c);
    assert!(a.starts_with("W/\""));
    assert!(a.ends_with('"'));
}

#[test]
fn strong_etag_for_version_is_strong_stable_and_collision_free() {
    let a = strong_etag_for_version("project", "proj-1", 1);
    let b = strong_etag_for_version("project", "proj-1", 1);
    let c = strong_etag_for_version("project", "proj-1", 2);

    assert_eq!(a, b);
    assert_ne!(a, c);
    assert!(a.starts_with('"'));
    assert!(a.ends_with('"'));
    assert!(!a.starts_with("W/"));
    assert!(etag_header_value(&a).is_some());

    // Distinct tuples with delimiter collisions must produce distinct tags.
    assert_ne!(
        strong_etag_for_version("a:b", "c", "1"),
        strong_etag_for_version("a", "b:c", "1")
    );
    assert_ne!(
        strong_etag_for_version("a", "b:c", "1"),
        strong_etag_for_version("a", "b", "c:1")
    );
    assert_ne!(
        strong_etag_for_version("a\0b", "c", "1"),
        strong_etag_for_version("a", "b\0c", "1")
    );
    assert_ne!(
        strong_etag_for_version("", "ab", "c"),
        strong_etag_for_version("a", "b", "c")
    );
}

#[test]
fn get_strong_etag_round_trips_through_if_match_and_fails_after_version_change() {
    let resource_id = uuid::Uuid::now_v7();
    let etag_v1 = strong_etag_for_version("project", resource_id, "2026-12-19T12:00:00Z");

    // Client caches ETag from GET and sends it back on PUT/PATCH via If-Match.
    let mut headers = HeaderMap::new();
    headers.insert(
        IF_MATCH,
        etag_header_value(&etag_v1).expect("strong etag is a valid header value"),
    );

    // Matches while resource is still at version 1.
    assert!(if_match_matches(&headers, &etag_v1));

    // Also works for conditional GET revalidation with If-None-Match.
    let mut get_headers = HeaderMap::new();
    get_headers.insert(
        IF_NONE_MATCH,
        etag_header_value(&etag_v1).expect("strong etag is a valid header value"),
    );
    assert!(if_none_match_matches(&get_headers, &etag_v1));

    // After another write bumps the version, the stale If-Match precondition fails (412).
    let etag_v2 = strong_etag_for_version("project", resource_id, "2026-12-19T12:05:00Z");
    assert_ne!(etag_v1, etag_v2);
    assert!(!if_match_matches(&headers, &etag_v2));
}

#[cfg(feature = "tracing")]
#[test]
fn if_match_matches_logs_diagnostic_when_server_current_etag_is_weak() {
    use std::io;
    use std::sync::Mutex;

    #[derive(Clone, Default)]
    struct SharedBuf(Arc<Mutex<Vec<u8>>>);

    impl io::Write for SharedBuf {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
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

    let weak_current = weak_etag_for_bytes(br#"{"id":1}"#);
    let mut headers = HeaderMap::new();
    headers.insert(IF_MATCH, etag_header_value(&weak_current).unwrap());

    let matched =
        tracing::subscriber::with_default(subscriber, || if_match_matches(&headers, &weak_current));
    assert!(!matched, "RFC 9110 strong comparison must remain strict");

    let logs = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
    assert!(
        logs.contains("weak current ETag") && logs.contains("strong_etag_for_version"),
        "expected weak-tag diagnostic in logs, got: {logs}"
    );
}

#[cfg(not(feature = "tracing"))]
#[test]
fn default_build_if_match_matches_emits_diagnostic_when_server_current_etag_is_weak() {
    let _ = crate::caching::test_weak_etag_warnings::take();

    let weak_current = weak_etag_for_bytes(br#"{"id":1}"#);
    let mut headers = HeaderMap::new();
    headers.insert(IF_MATCH, etag_header_value(&weak_current).unwrap());

    assert!(
        !if_match_matches(&headers, &weak_current),
        "RFC 9110 strong comparison must remain strict"
    );

    let warnings = crate::caching::test_weak_etag_warnings::take();
    assert!(
        warnings
            .iter()
            .any(|msg| msg.contains("weak current ETag") && msg.contains("strong_etag_for_version")),
        "expected default-build weak-tag diagnostic, got: {warnings:?}"
    );
}

#[test]
fn if_none_match_matches_exact_or_wildcard() {
    let current = "W/\"abc\"";

    let mut headers = HeaderMap::new();
    headers.insert(IF_NONE_MATCH, HeaderValue::from_static("W/\"abc\""));
    assert!(if_none_match_matches(&headers, current));

    let mut headers = HeaderMap::new();
    headers.insert(
        IF_NONE_MATCH,
        HeaderValue::from_static("W/\"zzz\", W/\"abc\""),
    );
    assert!(if_none_match_matches(&headers, current));

    let mut headers = HeaderMap::new();
    headers.insert(IF_NONE_MATCH, HeaderValue::from_static("*"));
    assert!(if_none_match_matches(&headers, current));

    let mut headers = HeaderMap::new();
    headers.insert(IF_NONE_MATCH, HeaderValue::from_static("W/\"nope\""));
    assert!(!if_none_match_matches(&headers, current));
}

#[test]
fn if_match_matches_exact_or_wildcard() {
    let current = "W/\"abc\"";

    let mut headers = HeaderMap::new();
    headers.insert(IF_MATCH, HeaderValue::from_static("W/\"abc\""));
    let strong = "\"abc\"";
    let mut headers = HeaderMap::new();
    headers.insert(IF_MATCH, HeaderValue::from_static("\"abc\""));
    assert!(if_match_matches(&headers, strong));

    // RFC 9110 strong comparison: weak ETags never match If-Match.
    let mut headers = HeaderMap::new();
    headers.insert(IF_MATCH, HeaderValue::from_static("W/\"zzz\", W/\"abc\""));
    assert!(!if_match_matches(&headers, current));
    assert!(!if_match_matches(&headers, strong));

    let mut headers = HeaderMap::new();
    headers.insert(IF_MATCH, HeaderValue::from_static("*"));
    assert!(if_match_matches(&headers, current));

    let mut headers = HeaderMap::new();
    headers.insert(IF_MATCH, HeaderValue::from_static("W/\"nope\""));
    assert!(!if_match_matches(&headers, current));
}

#[test]
fn etag_matchers_inspect_all_header_values() {
    let mut headers = HeaderMap::new();
    headers.append(IF_NONE_MATCH, HeaderValue::from_static("W/\"first\""));
    headers.append(IF_NONE_MATCH, HeaderValue::from_static("W/\"second\""));
    assert!(if_none_match_matches(&headers, "W/\"second\""));

    let mut headers = HeaderMap::new();
    headers.append(IF_MATCH, HeaderValue::from_static("\"first\""));
    headers.append(IF_MATCH, HeaderValue::from_static("\"second\""));
    assert!(if_match_matches(&headers, "\"second\""));
}

#[tokio::test]
async fn singleflight_leader_cancellation_does_not_deadlock_waiters() {
    let sf = Arc::new(SingleFlight::<usize>::new());
    let sf_leader = Arc::clone(&sf);
    let leader = tokio::spawn(async move {
        sf_leader
            .run("cancel-key", || async {
                tokio::time::sleep(Duration::from_secs(60)).await;
                1
            })
            .await
    });

    tokio::time::sleep(Duration::from_millis(10)).await;
    let sf_waiter = Arc::clone(&sf);
    let waiter = tokio::spawn(async move { sf_waiter.run("cancel-key", || async { 42 }).await });

    tokio::time::sleep(Duration::from_millis(10)).await;
    leader.abort();

    let result = tokio::time::timeout(Duration::from_secs(2), waiter)
        .await
        .expect("waiter should not deadlock after leader cancellation")
        .expect("waiter task should join");
    assert_eq!(result, 42);
}

#[test]
fn microcache_expires_entries() {
    let cache = MicroCache::new(Duration::from_millis(50), 10);
    cache.insert("k", 42);
    assert_eq!(cache.get("k"), Some(42));

    std::thread::sleep(Duration::from_millis(80));
    assert_eq!(cache.get("k"), None);
}

#[test]
fn microcache_recovers_from_poisoned_entries_lock() {
    let cache = MicroCache::new(Duration::from_secs(1), 10);
    cache.test_poison_entries_lock();

    cache.insert("k", 42);
    assert_eq!(cache.get("k"), Some(42));

    cache.invalidate("k");
    assert_eq!(cache.get("k"), None);
}

#[tokio::test]
async fn singleflight_coalesces_same_key() {
    let sf = Arc::new(SingleFlight::<usize>::new());
    let executions = Arc::new(AtomicUsize::new(0));

    let mut tasks = Vec::new();
    for _ in 0..12 {
        let sf = Arc::clone(&sf);
        let executions = Arc::clone(&executions);
        tasks.push(tokio::spawn(async move {
            sf.run("same-key", || async move {
                executions.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(20)).await;
                7
            })
            .await
        }));
    }

    for task in tasks {
        let value = task.await.expect("singleflight task should join");
        assert_eq!(value, 7);
    }
    assert_eq!(executions.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn singleflight_allows_distinct_keys() {
    let sf = Arc::new(SingleFlight::<usize>::new());
    let executions = Arc::new(AtomicUsize::new(0));

    let (a, b) = tokio::join!(
        {
            let sf = Arc::clone(&sf);
            let executions = Arc::clone(&executions);
            async move {
                sf.run("k1", || async move {
                    executions.fetch_add(1, Ordering::SeqCst);
                    1
                })
                .await
            }
        },
        {
            let sf = Arc::clone(&sf);
            let executions = Arc::clone(&executions);
            async move {
                sf.run("k2", || async move {
                    executions.fetch_add(1, Ordering::SeqCst);
                    2
                })
                .await
            }
        }
    );

    assert_eq!(a, 1);
    assert_eq!(b, 2);
    assert_eq!(executions.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn singleflight_waiter_falls_back_if_sender_drops() {
    let sf = Arc::new(SingleFlight::<usize>::new());
    sf.test_insert_inflight_key("drop-key").await;

    let sf_for_cleanup = Arc::clone(&sf);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(5)).await;
        sf_for_cleanup.test_remove_inflight_key("drop-key").await;
    });

    let value = sf
        .run("drop-key", || async move {
            tokio::time::sleep(Duration::from_millis(1)).await;
            99
        })
        .await;

    assert_eq!(value, 99);
}
