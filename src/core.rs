//! What every domain module shares: how a read is cached and kept through
//! an outage, how a failure is told apart, and how a module reports its
//! health.
//!
//! The contract follows Home Assistant's integrations: each domain owns
//! one coordinator per upstream that fetches on demand at most once per
//! freshness window, keeps the last good answer through an outage, and
//! reports whether it is current (HA's DataUpdateCoordinator and its
//! entities' "unavailable"). Two departures: a domain returns typed data
//! rather than entities in a shared state machine, and a fetch happens when
//! a client asks rather than on a timer, so a house with no screen open
//! costs its upstreams nothing. The entity model arrives with the first
//! domain whose devices change on their own (Z-Wave); it slots in beside
//! these without changing them.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;

/// Why a request failed: something that is not here, a request that makes
/// no sense, or an upstream that did not answer.
#[derive(Debug)]
pub enum Fault {
    Unknown(String),
    Invalid(String),
    Unavailable(String),
}

impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Fault::Unknown(s) | Fault::Invalid(s) | Fault::Unavailable(s) => f.write_str(s),
        }
    }
}

/// One module's state, as `/api/v1/health` and MCP report it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Health {
    pub module: &'static str,
    /// The last call upstream answered.
    pub ok: bool,
    /// Unix seconds of the last answer upstream gave, if any.
    pub last_good: Option<u64>,
    /// The last failure, while it is the latest word.
    pub error: Option<String>,
}

/// The record of one module's calls upstream, for its health.
#[derive(Default)]
pub struct Tracker {
    state: Mutex<(Option<u64>, Option<String>)>,
}

impl Tracker {
    /// Notes how a call upstream went and passes its result on.
    pub fn record<T>(&self, r: Result<T, String>) -> Result<T, String> {
        let mut s = self.state.lock().expect("tracker");
        match &r {
            Ok(_) => *s = (Some(unix()), None),
            Err(e) => s.1 = Some(e.clone()),
        }
        r
    }

    pub fn health(&self, module: &'static str) -> Health {
        let s = self.state.lock().expect("tracker");
        Health {
            module,
            ok: s.0.is_some() && s.1.is_none(),
            last_good: s.0,
            error: s.1.clone(),
        }
    }
}

/// One upstream read, fetched at most once per `fresh` and kept through
/// failures, with singleflight coalescing and optional stale-while-revalidate.
pub struct Cached<T> {
    fresh: Duration,
    held: Mutex<Option<(Instant, Arc<T>)>>,
    fetch_lock: Mutex<()>,
    refreshing: AtomicBool,
    pub tracker: Tracker,
}

impl<T> Cached<T> {
    pub fn new(fresh: Duration) -> Self {
        Self {
            fresh,
            held: Mutex::new(None),
            fetch_lock: Mutex::new(()),
            refreshing: AtomicBool::new(false),
            tracker: Tracker::default(),
        }
    }

    /// The held answer while fresh, else a new one (singleflight-coalesced);
    /// when the fetch fails, the last good answer however old, or the failure
    /// if there is none. Does not hold the cache mutex across network I/O.
    pub fn get_arc(&self, fetch: impl FnOnce() -> Result<T, String>) -> Result<Arc<T>, Fault> {
        if let Some((at, v)) = self.held.lock().expect("cache").as_ref()
            && at.elapsed() < self.fresh
        {
            return Ok(Arc::clone(v));
        }
        let _guard = self.fetch_lock.lock().expect("fetch");
        // Re-check after acquiring singleflight lock in case another thread just refreshed.
        if let Some((at, v)) = self.held.lock().expect("cache").as_ref()
            && at.elapsed() < self.fresh
        {
            return Ok(Arc::clone(v));
        }
        match self.tracker.record(fetch()) {
            Ok(v) => {
                let arc = Arc::new(v);
                *self.held.lock().expect("cache") = Some((Instant::now(), Arc::clone(&arc)));
                Ok(arc)
            }
            Err(e) => {
                eprintln!("{e}");
                self.held
                    .lock()
                    .expect("cache")
                    .as_ref()
                    .map(|(_, v)| Arc::clone(v))
                    .ok_or(Fault::Unavailable(e))
            }
        }
    }

    /// Stale-while-revalidate: returns the cached value immediately if present
    /// (triggering at most one background refresh via `spawn_refresh` when stale),
    /// and only blocks on a cold cache.
    pub fn get_swr(
        &self,
        fetch: impl FnOnce() -> Result<T, String>,
        spawn_refresh: impl FnOnce(),
    ) -> Result<Arc<T>, Fault> {
        let cached = {
            let guard = self.held.lock().expect("cache");
            guard
                .as_ref()
                .map(|(at, v)| (at.elapsed() >= self.fresh, Arc::clone(v)))
        };
        if let Some((stale, v)) = cached {
            if stale && !self.refreshing.swap(true, Ordering::AcqRel) {
                spawn_refresh();
            }
            return Ok(v);
        }
        self.get_arc(fetch)
    }

    /// Runs a background refresh started by `get_swr` and clears the in-flight flag.
    pub fn finish_refresh(&self, fetch: impl FnOnce() -> Result<T, String>) {
        struct Reset<'a>(&'a AtomicBool);
        impl Drop for Reset<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::Release);
            }
        }
        let _reset = Reset(&self.refreshing);
        let _guard = self.fetch_lock.lock().expect("fetch");
        if let Some((at, _)) = self.held.lock().expect("cache").as_ref()
            && at.elapsed() < self.fresh
        {
            return;
        }
        match self.tracker.record(fetch()) {
            Ok(v) => {
                *self.held.lock().expect("cache") = Some((Instant::now(), Arc::new(v)));
            }
            Err(e) => eprintln!("{e}"),
        }
    }
}

impl<T: Clone> Cached<T> {
    pub fn get(&self, fetch: impl FnOnce() -> Result<T, String>) -> Result<T, Fault> {
        self.get_arc(fetch).map(|v| (*v).clone())
    }
}

pub fn unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fresh_answer_is_not_fetched_again() {
        let c = Cached::new(Duration::from_secs(60));
        assert_eq!(c.get(|| Ok(1)).unwrap(), 1);
        assert_eq!(c.get(|| Ok(2)).unwrap(), 1);
    }

    #[test]
    fn a_failure_keeps_the_last_good_answer_and_shows_in_health() {
        let c = Cached::new(Duration::ZERO);
        assert!(matches!(
            c.get(|| Err::<u8, _>("down".into())),
            Err(Fault::Unavailable(_))
        ));
        assert_eq!(c.get(|| Ok(7)).unwrap(), 7);
        assert!(c.tracker.health("t").ok);
        assert_eq!(c.get(|| Err("down".into())).unwrap(), 7);
        let h = c.tracker.health("t");
        assert!(!h.ok);
        assert_eq!(h.error.as_deref(), Some("down"));
        assert!(h.last_good.is_some());
    }

    #[test]
    fn swr_returns_stale_value_immediately_and_refreshes_once() {
        use std::sync::atomic::AtomicUsize;
        let c = Arc::new(Cached::new(Duration::ZERO));
        assert_eq!(*c.get_arc(|| Ok(10)).unwrap(), 10);
        let spawns = Arc::new(AtomicUsize::new(0));
        let s1 = Arc::clone(&spawns);
        let c1 = Arc::clone(&c);
        // Stale read returns 10 immediately and schedules one background refresh.
        let v = c
            .get_swr(
                || Ok(99),
                move || {
                    s1.fetch_add(1, Ordering::SeqCst);
                    c1.finish_refresh(|| Ok(20));
                },
            )
            .unwrap();
        assert_eq!(*v, 10);
        assert_eq!(spawns.load(Ordering::SeqCst), 1);
        // Next read sees refreshed value 20.
        let v2 = c.get_swr(|| Ok(99), || {}).unwrap();
        assert_eq!(*v2, 20);
    }
}
