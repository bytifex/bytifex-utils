use std::sync::{Arc, Weak};

#[derive(Clone)]
pub struct UsageCounter(Arc<()>);

#[derive(Clone)]
pub struct UsageCounterWatcher(Weak<()>);

impl Default for UsageCounter {
    fn default() -> Self {
        Self::new()
    }
}

impl UsageCounter {
    pub fn new() -> Self {
        Self(Arc::new(()))
    }

    pub fn is_this_the_last(&self) -> bool {
        Arc::strong_count(&self.0) == 1
    }

    pub fn number_of_usages(&self) -> usize {
        Arc::strong_count(&self.0)
    }

    /// Drops this counter and returns whether it was the last one.
    ///
    /// When the last counters are released on several threads at once, exactly one of them
    /// returns `true`.
    pub fn release(self) -> bool {
        Arc::into_inner(self.0).is_some()
    }

    pub fn watcher(&self) -> UsageCounterWatcher {
        UsageCounterWatcher(Arc::downgrade(&self.0))
    }
}

impl UsageCounterWatcher {
    pub fn is_observed_the_last(&self) -> bool {
        Weak::strong_count(&self.0) == 1
    }

    pub fn is_observed_dropped(&self) -> bool {
        Weak::strong_count(&self.0) == 0
    }

    pub fn number_of_usages(&self) -> usize {
        Weak::strong_count(&self.0)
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
