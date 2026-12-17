use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

/// Counts its live clones. [`UsageCounterWatcher`]s observe the count without being counted.
pub struct UsageCounter {
    /// The number of live, not yet released `UsageCounter`s sharing it; `None` once this
    /// counter is released.
    count: Option<Arc<AtomicUsize>>,
}

/// Observes the number of live [`UsageCounter`]s it was created from, without being counted.
#[derive(Clone)]
pub struct UsageCounterWatcher {
    /// The count it observes; `None` if it was created from a released counter.
    count: Option<Arc<AtomicUsize>>,
}

/// What [`UsageCounter::release`] did.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum ReleaseOutcome {
    /// The counter was released, and other counters are still live.
    StillInUse,
    /// The counter was released, and it was the last live one.
    LastReleased,
    /// The counter had been released before; nothing changed.
    AlreadyReleased,
}

impl Default for UsageCounter {
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for UsageCounter {
    /// A clone of a released counter is released too, so cloning never makes a usage that has
    /// ended live again.
    ///
    /// # Panics
    ///
    /// Panics if more than `isize::MAX` counters are live (only possible by leaking them).
    fn clone(&self) -> Self {
        if let Some(count) = &self.count {
            let previous = count.fetch_add(1, Ordering::Relaxed);
            assert!(previous <= isize::MAX as usize, "UsageCounter overflow");
        }
        Self {
            count: self.count.clone(),
        }
    }
}

impl Drop for UsageCounter {
    fn drop(&mut self) {
        self.release();
    }
}

impl UsageCounter {
    pub fn new() -> Self {
        Self {
            count: Some(Arc::new(AtomicUsize::new(1))),
        }
    }

    /// Whether this counter is not released yet. A live counter counts itself, so its usage is
    /// in use as long as this returns `true`.
    pub fn is_in_use(&self) -> bool {
        self.count.is_some()
    }

    /// Releases this counter, so it is no longer counted, and reports whether it was the last
    /// live one.
    ///
    /// When the last counters are released on several threads at once, exactly one of them
    /// gets [`ReleaseOutcome::LastReleased`].
    pub fn release(&mut self) -> ReleaseOutcome {
        let Some(count) = self.count.take() else {
            return ReleaseOutcome::AlreadyReleased;
        };
        if count.fetch_sub(1, Ordering::AcqRel) == 1 {
            ReleaseOutcome::LastReleased
        } else {
            ReleaseOutcome::StillInUse
        }
    }

    /// A watcher of this counter and its live clones. The watcher of a released counter
    /// observes nothing, so it reports that it is not in use.
    pub fn watcher(&self) -> UsageCounterWatcher {
        UsageCounterWatcher {
            count: self.count.clone(),
        }
    }
}

impl UsageCounterWatcher {
    /// Whether any of the observed counters is still live.
    ///
    /// `false` is final: once no observed counter is live, none can become live again, so this
    /// never returns `true` afterwards. `true` may already be outdated when it returns.
    pub fn is_observed_in_use(&self) -> bool {
        self.count
            .as_ref()
            .map_or(0, |count| count.load(Ordering::Acquire))
            > 0
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use super::{ReleaseOutcome, UsageCounter, UsageCounterWatcher};

    /// The number of live counters `watcher` observes.
    fn observed_count(watcher: &UsageCounterWatcher) -> usize {
        watcher
            .count
            .as_ref()
            .map_or(0, |count| count.load(Ordering::Acquire))
    }

    #[test]
    fn watchers_observe_live_counters() {
        let usage_counter = UsageCounter::new();
        let watcher0 = usage_counter.watcher();
        let watcher1 = usage_counter.watcher();

        assert!(usage_counter.is_in_use());
        assert_eq!(observed_count(&watcher0), 1);
        assert_eq!(observed_count(&watcher1), 1);
        assert!(watcher0.is_observed_in_use());

        {
            let _clone = usage_counter.clone();
            assert_eq!(observed_count(&watcher0), 2);
            assert_eq!(observed_count(&watcher1), 2);
        }
        assert_eq!(observed_count(&watcher0), 1);

        drop(usage_counter);
        assert_eq!(observed_count(&watcher0), 0);
        assert!(!watcher0.is_observed_in_use());
        assert!(!watcher1.is_observed_in_use());
    }

    #[test]
    fn release_reports_its_outcome() {
        let mut usage_counter = UsageCounter::new();
        let watcher = usage_counter.watcher();
        let mut clone = usage_counter.clone();

        assert_eq!(clone.release(), ReleaseOutcome::StillInUse);
        assert!(!clone.is_in_use());
        assert!(usage_counter.is_in_use());
        assert!(watcher.is_observed_in_use());
        assert_eq!(observed_count(&watcher), 1);
        assert_eq!(clone.release(), ReleaseOutcome::AlreadyReleased);
        assert_eq!(observed_count(&watcher), 1);

        assert_eq!(usage_counter.release(), ReleaseOutcome::LastReleased);
        assert!(!watcher.is_observed_in_use());
        assert_eq!(usage_counter.release(), ReleaseOutcome::AlreadyReleased);
    }

    #[test]
    fn released_counters_stay_released() {
        let mut usage_counter = UsageCounter::new();
        let watcher = usage_counter.watcher();
        let live = usage_counter.clone();
        usage_counter.release();
        assert_eq!(observed_count(&watcher), 1);
        assert!(!usage_counter.is_in_use());
        let released_watcher = usage_counter.watcher();
        assert!(!released_watcher.is_observed_in_use());
        assert_eq!(observed_count(&released_watcher), 0);

        // dropping a released counter does not count it again
        let mut released_clone = usage_counter.clone();
        drop(usage_counter);
        assert_eq!(observed_count(&watcher), 1);

        // a clone of a released counter is released too
        assert!(!released_clone.is_in_use());
        assert!(!released_clone.watcher().is_observed_in_use());
        assert_eq!(released_clone.release(), ReleaseOutcome::AlreadyReleased);
        drop(released_clone);
        assert_eq!(observed_count(&watcher), 1);

        drop(live);
        assert!(!watcher.is_observed_in_use());
    }

    #[test]
    fn release_on_several_threads_at_once_reports_exactly_one_last() {
        use std::sync::{Arc, Barrier};

        for _ in 0..500 {
            // only the four threads hold live counters, so one of them must be the last
            let usage_counter = UsageCounter::new();
            let counters: Vec<_> = (0..4).map(|_| usage_counter.clone()).collect();
            drop(usage_counter);

            let barrier = Arc::new(Barrier::new(4));
            let threads: Vec<_> = counters
                .into_iter()
                .map(|mut usage_counter| {
                    let barrier = barrier.clone();
                    std::thread::spawn(move || {
                        barrier.wait();
                        usage_counter.release()
                    })
                })
                .collect();

            let outcomes: Vec<_> = threads
                .into_iter()
                .map(|thread| thread.join().unwrap())
                .collect();
            let lasts = outcomes
                .iter()
                .filter(|&&outcome| outcome == ReleaseOutcome::LastReleased)
                .count();
            assert_eq!(lasts, 1);
            assert!(!outcomes.contains(&ReleaseOutcome::AlreadyReleased));
        }
    }
}
