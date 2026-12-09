//! Nonblocking capability discovery. A failed probe leaves the previous answer
//! intact and is retryable at the next read; only successful probes age the cache.
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub type Locales = Vec<(String, bool)>;
#[derive(Default)]
struct State {
    locales: Locales,
    updated: Option<Instant>,
    running: bool,
    generation: u64,
}
#[derive(Default)]
pub struct LocaleCache(Mutex<State>);
impl LocaleCache {
    pub fn read(&self) -> Locales {
        self.0.lock().unwrap().locales.clone()
    }
    pub fn invalidate(&self) {
        let mut state = self.0.lock().unwrap();
        state.updated = None;
        state.generation = state.generation.wrapping_add(1);
    }
    pub fn refresh(
        self: &Arc<Self>,
        probe: impl FnOnce() -> Option<Locales> + Send + 'static,
    ) -> Option<std::thread::JoinHandle<()>> {
        let mut state = self.0.lock().unwrap();
        if state.running
            || state
                .updated
                .is_some_and(|at| at.elapsed() < Duration::from_secs(30))
        {
            return None;
        }
        state.running = true;
        let generation = state.generation;
        let cache = self.clone();
        Some(std::thread::spawn(move || {
            let answer = std::panic::catch_unwind(std::panic::AssertUnwindSafe(probe))
                .ok()
                .flatten();
            let mut state = cache.0.lock().unwrap();
            state.running = false;
            if let Some(locales) = answer.filter(|_| state.generation == generation) {
                state.locales = locales;
                state.updated = Some(Instant::now());
            }
        }))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refreshed_capabilities_replace_the_previous_answer() {
        let cache = Arc::new(LocaleCache::default());
        cache
            .refresh(|| Some(vec![("zh-CN".into(), false)]))
            .unwrap()
            .join()
            .unwrap();
        assert!(!cache.read()[0].1);
        cache.invalidate();
        cache
            .refresh(|| Some(vec![("zh-CN".into(), true)]))
            .unwrap()
            .join()
            .unwrap();
        assert!(cache.read()[0].1);
    }
    #[test]
    fn an_initial_probe_timeout_can_be_retried() {
        let cache = Arc::new(LocaleCache::default());
        cache.refresh(|| None).unwrap().join().unwrap();
        assert!(cache.read().is_empty());
        cache
            .refresh(|| Some(vec![("en-US".into(), true)]))
            .unwrap()
            .join()
            .unwrap();
        assert!(cache.read()[0].1);
    }
}

#[test]
fn invalidation_during_a_probe_does_not_publish_a_stale_answer() {
    use std::sync::mpsc;
    let cache = Arc::new(LocaleCache::default());
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let worker = cache
        .refresh(move || {
            started_tx.send(()).unwrap();
            release_rx.recv_timeout(Duration::from_secs(2)).ok()?;
            Some(vec![("zh-CN".into(), false)])
        })
        .unwrap();
    started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    cache.invalidate();
    release_tx.send(()).unwrap();
    worker.join().unwrap();
    assert!(cache.read().is_empty());
    cache
        .refresh(|| Some(vec![("zh-CN".into(), true)]))
        .unwrap()
        .join()
        .unwrap();
    assert!(cache.read()[0].1);
}
