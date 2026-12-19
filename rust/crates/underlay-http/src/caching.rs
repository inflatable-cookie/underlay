use std::{
    collections::HashMap,
    future::Future,
    sync::{Mutex, MutexGuard},
    time::{Duration, Instant},
};

use axum::http::{HeaderMap, HeaderValue};
use sha2::{Digest, Sha256};
use tokio::sync::oneshot;

pub const CACHE_CONTROL_ADMIN_REVALIDATE: &str = "private, no-cache, must-revalidate";
pub const CACHE_CONTROL_NO_STORE: &str = "no-store";

#[derive(Clone)]
struct CacheEntry<V> {
    value: V,
    expires_at: Instant,
}

/// Small in-process TTL cache for hot read paths.
///
/// This is intentionally simple and should be used as an opt-in microcache,
/// not as a general distributed cache replacement.
pub struct MicroCache<V> {
    ttl: Duration,
    max_entries: usize,
    entries: Mutex<HashMap<String, CacheEntry<V>>>,
}

impl<V: Clone> MicroCache<V> {
    pub fn new(ttl: Duration, max_entries: usize) -> Self {
        Self {
            ttl,
            max_entries: max_entries.max(1),
            entries: Mutex::new(HashMap::new()),
        }
    }

    pub fn get(&self, key: &str) -> Option<V> {
        let now = Instant::now();
        let mut guard = self.lock_entries();

        match guard.get(key) {
            Some(entry) if entry.expires_at > now => Some(entry.value.clone()),
            Some(_) => {
                guard.remove(key);
                None
            }
            None => None,
        }
    }

    pub fn insert(&self, key: impl Into<String>, value: V) {
        let now = Instant::now();
        let mut guard = self.lock_entries();

        // Opportunistic cleanup before insertion.
        guard.retain(|_, entry| entry.expires_at > now);

        if guard.len() >= self.max_entries {
            // Simple bounded behavior: evict an arbitrary key.
            if let Some(first_key) = guard.keys().next().cloned() {
                guard.remove(&first_key);
            }
        }

        guard.insert(
            key.into(),
            CacheEntry {
                value,
                expires_at: now + self.ttl,
            },
        );
    }

    pub fn invalidate(&self, key: &str) {
        let mut guard = self.lock_entries();
        guard.remove(key);
    }

    pub fn invalidate_prefix(&self, prefix: &str) {
        let mut guard = self.lock_entries();
        guard.retain(|k, _| !k.starts_with(prefix));
    }

    pub fn clear(&self) {
        let mut guard = self.lock_entries();
        guard.clear();
    }

    fn lock_entries(&self) -> MutexGuard<'_, HashMap<String, CacheEntry<V>>> {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    #[cfg(test)]
    pub(crate) fn test_poison_entries_lock(&self) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = self
                .entries
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            panic!("poison microcache lock");
        }));
    }
}

/// In-process keyed single-flight coordinator for async read paths.
///
/// For a given key, only one caller executes the loader; concurrent callers
/// await the same result from the leader.
pub struct SingleFlight<V> {
    inflight: Mutex<HashMap<String, Vec<oneshot::Sender<V>>>>,
}

struct InflightGuard<'a, V> {
    inflight: &'a Mutex<HashMap<String, Vec<oneshot::Sender<V>>>>,
    key: String,
    active: bool,
}

impl<V> Drop for InflightGuard<'_, V> {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let mut guard = self
            .inflight
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Dropping the removed Vec<oneshot::Sender<V>> wakes any waiters with
        // RecvError so they can recompute instead of hanging indefinitely.
        guard.remove(&self.key);
    }
}

impl<V: Clone> Default for SingleFlight<V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<V: Clone> SingleFlight<V> {
    pub fn new() -> Self {
        Self {
            inflight: Mutex::new(HashMap::new()),
        }
    }

    fn lock_inflight(&self) -> MutexGuard<'_, HashMap<String, Vec<oneshot::Sender<V>>>> {
        self.inflight
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub async fn run<F, Fut>(&self, key: impl Into<String>, loader: F) -> V
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = V>,
    {
        let key = key.into();
        let mut loader = Some(loader);

        loop {
            let waiter = {
                let mut guard = self.lock_inflight();
                if let Some(waiters) = guard.get_mut(&key) {
                    let (tx, rx) = oneshot::channel();
                    waiters.push(tx);
                    Some(rx)
                } else {
                    guard.insert(key.clone(), Vec::new());
                    None
                }
            };

            if let Some(rx) = waiter {
                if let Ok(value) = rx.await {
                    return value;
                }
                // Leader was cancelled or panicked; re-enter the loop so
                // exactly one woken waiter becomes the new leader and the rest
                // re-attach instead of thundering-herding or clobbering state.
                continue;
            }

            let mut cleanup = InflightGuard {
                inflight: &self.inflight,
                key: key.clone(),
                active: true,
            };
            let value = loader
                .take()
                .expect("singleflight loader should only be consumed once")(
            )
            .await;
            cleanup.active = false;
            let waiters = {
                let mut guard = self.lock_inflight();
                guard.remove(&key).unwrap_or_default()
            };
            for tx in waiters {
                let _ = tx.send(value.clone());
            }
            return value;
        }
    }

    #[cfg(test)]
    pub(crate) async fn test_insert_inflight_key(&self, key: &str) {
        let mut guard = self.lock_inflight();
        guard.insert(key.to_string(), Vec::new());
    }

    #[cfg(test)]
    pub(crate) async fn test_remove_inflight_key(&self, key: &str) {
        let mut guard = self.lock_inflight();
        guard.remove(key);
    }
}

fn strip_weak_prefix(etag: &str) -> &str {
    etag.strip_prefix("W/").unwrap_or(etag)
}

fn is_weak_etag(etag: &str) -> bool {
    etag.starts_with("W/")
}

fn update_len_prefixed(hasher: &mut Sha256, part: &[u8]) {
    hasher.update((part.len() as u64).to_be_bytes());
    hasher.update(part);
}

/// Builds a weak ETag from raw payload bytes.
///
/// Use weak ETags for cached `GET` revalidation (`If-None-Match` -> `304`).
/// For optimistic concurrency preconditions on writes (`If-Match` -> `412`),
/// use [`strong_etag_for_version`].
pub fn weak_etag_for_bytes(payload: &[u8]) -> String {
    let digest = Sha256::digest(payload);
    // Truncate for compact header values; still stable enough for validators.
    let short = &digest[..16];
    format!("W/\"{}\"", hex::encode(short))
}

/// Builds a strong ETag for a versioned resource (for `If-Match` write
/// preconditions and optimistic concurrency).
///
/// Each part (`resource_type`, `id`, `version`) is length-prefixed before
/// hashing so distinct tuples cannot produce the same payload even when values
/// contain delimiters.
pub fn strong_etag_for_version(
    resource_type: &str,
    id: impl std::fmt::Display,
    version: impl std::fmt::Display,
) -> String {
    let id = id.to_string();
    let version = version.to_string();

    let mut hasher = Sha256::new();
    hasher.update(b"underlay-strong-etag-v1\0");
    update_len_prefixed(&mut hasher, resource_type.as_bytes());
    update_len_prefixed(&mut hasher, id.as_bytes());
    update_len_prefixed(&mut hasher, version.as_bytes());
    let digest = hasher.finalize();
    let short = &digest[..16];
    format!("\"{}\"", hex::encode(short))
}

/// Matches `If-None-Match` header values against a current ETag using RFC 9110
/// weak comparison.
pub fn if_none_match_matches(headers: &HeaderMap, current_etag: &str) -> bool {
    let current_opaque = strip_weak_prefix(current_etag.trim());

    headers
        .get_all(axum::http::header::IF_NONE_MATCH)
        .iter()
        .filter_map(|raw| raw.to_str().ok())
        .flat_map(|raw_str| raw_str.split(','))
        .map(str::trim)
        .any(|candidate| candidate == "*" || strip_weak_prefix(candidate) == current_opaque)
}

#[cfg(all(test, not(feature = "tracing")))]
pub(crate) mod test_weak_etag_warnings {
    use std::cell::RefCell;

    thread_local! {
        static MESSAGES: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    pub(crate) fn record(message: &str) {
        MESSAGES.with(|messages| messages.borrow_mut().push(message.to_string()));
    }

    pub(crate) fn take() -> Vec<String> {
        MESSAGES.with(|messages| std::mem::take(&mut *messages.borrow_mut()))
    }
}

fn emit_weak_current_etag_warning(current: &str) {
    let message = format!(
        "if_match_matches called with a weak current ETag {current:?}; RFC 9110 strong comparison can never match a non-wildcard If-Match header — use strong_etag_for_version for write preconditions"
    );
    #[cfg(feature = "tracing")]
    tracing::warn!(current_etag = current, "{message}");

    #[cfg(not(feature = "tracing"))]
    {
        eprintln!("WARN [underlay-http::caching]: {message}");
        #[cfg(test)]
        test_weak_etag_warnings::record(&message);
    }
}

/// Matches `If-Match` header values against a current ETag using RFC 9110
/// strong comparison (weak ETags never match).
///
/// Emits a warning diagnostic (via `tracing::warn!` when the `tracing` feature
/// is enabled, or `stderr` in default builds) if `current_etag` itself is weak,
/// because a non-wildcard `If-Match` check can never pass against a weak server
/// tag.
pub fn if_match_matches(headers: &HeaderMap, current_etag: &str) -> bool {
    let current = current_etag.trim();

    if is_weak_etag(current) {
        emit_weak_current_etag_warning(current);
    }

    headers
        .get_all(axum::http::header::IF_MATCH)
        .iter()
        .filter_map(|raw| raw.to_str().ok())
        .flat_map(|raw_str| raw_str.split(','))
        .map(str::trim)
        .any(|candidate| {
            if candidate == "*" {
                return true;
            }
            !is_weak_etag(candidate) && !is_weak_etag(current) && candidate == current
        })
}

pub fn etag_header_value(etag: &str) -> Option<HeaderValue> {
    HeaderValue::from_str(etag).ok()
}
