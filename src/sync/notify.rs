use tokio::sync::Notify as TokioNotify;

pub struct Notify {
    inner: TokioNotify,
}

impl Default for Notify {
    fn default() -> Self {
        Self::new()
    }
}

impl Notify {
    pub fn new() -> Self {
        Self {
            inner: TokioNotify::new(),
        }
    }
    /// Wakes the tasks currently waiting in [`notified`](Self::notified).
    ///
    /// A `notified()` future that has not been polled yet is not woken, and nothing is stored
    /// for later calls: like [`tokio::sync::Notify::notify_waiters`], unlike `notify_one`.
    pub fn notify_waiters(&self) {
        self.inner.notify_waiters();
    }

    pub async fn notified(&self) {
        self.inner.notified().await
    }
}
