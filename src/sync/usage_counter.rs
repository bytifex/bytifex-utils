use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

/// Counts its live clones. [`UsageCounterWatcher`]s observe the count without being counted.
pub struct UsageCounter {
    /// The number of live `UsageCounter`s sharing it. `None` only while `release` or `drop`
    /// consumes this counter.
    count: Option<Arc<AtomicUsize>>,
}

#[derive(Clone)]
pub struct UsageCounterWatcher(Arc<AtomicUsize>);

impl Default for UsageCounter {
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for UsageCounter {
    /// # Panics
    ///
    /// Panics if more than `isize::MAX` counters are alive (only possible by leaking them).
    fn clone(&self) -> Self {
        let count = self.count();
        let previous = count.fetch_add(1, Ordering::Relaxed);
        assert!(previous <= isize::MAX as usize, "UsageCounter overflow");
        Self {
            count: Some(count.clone()),
        }
    }
}

impl Drop for UsageCounter {
    fn drop(&mut self) {
        if let Some(count) = self.count.take() {
            count.fetch_sub(1, Ordering::Release);
        }
    }
}

impl UsageCounter {
    pub fn new() -> Self {
        Self {
            count: Some(Arc::new(AtomicUsize::new(1))),
        }
    }

    fn count(&self) -> &Arc<AtomicUsize> {
        self.count
            .as_ref()
            .expect("a live UsageCounter always has its count")
    }

    pub fn is_this_the_last(&self) -> bool {
        self.number_of_usages() == 1
    }

    pub fn number_of_usages(&self) -> usize {
        self.count().load(Ordering::Acquire)
    }

    /// Drops this counter and returns whether it was the last one.
    ///
    /// When the last counters are released on several threads at once, exactly one of them
    /// returns `true`.
    pub fn release(mut self) -> bool {
        let count = self
            .count
            .take()
            .expect("a live UsageCounter always has its count");
        count.fetch_sub(1, Ordering::AcqRel) == 1
    }

    pub fn watcher(&self) -> UsageCounterWatcher {
        UsageCounterWatcher(self.count().clone())
    }
}

impl UsageCounterWatcher {
    pub fn is_observed_the_last(&self) -> bool {
        self.number_of_usages() == 1
    }

    pub fn is_observed_dropped(&self) -> bool {
        self.number_of_usages() == 0
    }

    pub fn number_of_usages(&self) -> usize {
        self.0.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    use super::UsageCounter;

    #[test]
    fn usage_counter() {
        let usage_counter = UsageCounter::new();

        let watcher0 = usage_counter.watcher();
        let watcher1 = usage_counter.watcher();

        assert_eq!(usage_counter.number_of_usages(), 1);
        assert!(usage_counter.is_this_the_last());

        assert_eq!(watcher0.number_of_usages(), 1);
        assert!(watcher0.is_observed_the_last());
        assert!(!watcher0.is_observed_dropped());

        assert_eq!(watcher1.number_of_usages(), 1);
        assert!(watcher1.is_observed_the_last());
        assert!(!watcher1.is_observed_dropped());

        {
            let usage_counter = usage_counter.clone();

            assert_eq!(usage_counter.number_of_usages(), 2);
            assert!(!usage_counter.is_this_the_last());

            assert_eq!(watcher0.number_of_usages(), 2);
            assert!(!watcher0.is_observed_the_last());
            assert!(!watcher0.is_observed_dropped());

            assert_eq!(watcher1.number_of_usages(), 2);
            assert!(!watcher1.is_observed_the_last());
            assert!(!watcher1.is_observed_dropped());
        }

        assert_eq!(usage_counter.number_of_usages(), 1);
        assert!(usage_counter.is_this_the_last());

        assert_eq!(watcher0.number_of_usages(), 1);
        assert!(watcher0.is_observed_the_last());
        assert!(!watcher0.is_observed_dropped());

        assert_eq!(watcher1.number_of_usages(), 1);
        assert!(watcher1.is_observed_the_last());
        assert!(!watcher1.is_observed_dropped());

        drop(usage_counter);

        assert_eq!(watcher0.number_of_usages(), 0);
        assert!(!watcher0.is_observed_the_last());
        assert!(watcher0.is_observed_dropped());

        assert_eq!(watcher1.number_of_usages(), 0);
        assert!(!watcher1.is_observed_the_last());
        assert!(watcher1.is_observed_dropped());
    }

    #[test]
    fn release_reports_the_last_counter() {
        let usage_counter = UsageCounter::new();
        let watcher = usage_counter.watcher();
        let clone = usage_counter.clone();

        assert!(!clone.release());
        assert!(!watcher.is_observed_dropped());
        assert!(usage_counter.release());
        assert!(watcher.is_observed_dropped());
    }

    #[test]
    fn release_on_several_threads_at_once_reports_exactly_one_last() {
        use std::sync::{Arc, Barrier};

        for _ in 0..500 {
            // only the four threads hold counters, so one of them must be the last
            let usage_counter = UsageCounter::new();
            let counters: Vec<_> = (0..4).map(|_| usage_counter.clone()).collect();
            drop(usage_counter);

            let barrier = Arc::new(Barrier::new(4));
            let threads: Vec<_> = counters
                .into_iter()
                .map(|usage_counter| {
                    let barrier = barrier.clone();
                    std::thread::spawn(move || {
                        barrier.wait();
                        usage_counter.release()
                    })
                })
                .collect();

            let lasts = threads
                .into_iter()
                .map(|thread| thread.join().unwrap())
                .filter(|&was_last| was_last)
                .count();
            assert_eq!(lasts, 1);
        }
    }
}
