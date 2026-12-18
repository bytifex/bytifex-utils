#![allow(clippy::type_complexity)]

use std::{
    collections::VecDeque,
    future::poll_fn,
    mem,
    sync::Arc,
    task::{Poll, Waker},
};

use crate::containers::{dense_slot_map::DenseSlotMap, sbo_vec::SboVec};

use super::{
    types::{ArcMutex, arc_mutex_new},
    usage_counter::{ReleaseOutcome, UsageCounter, UsageCounterWatcher},
};

pub trait FilterMapFn<T, TargetType>: Send + Sync {
    fn filter_map(&self, item: &T) -> Option<TargetType>;
}

impl<T, TargetType, F> FilterMapFn<T, TargetType> for F
where
    F: Fn(&T) -> Option<TargetType> + Send + Sync,
{
    fn filter_map(&self, item: &T) -> Option<TargetType> {
        (self)(item)
    }
}

/// The tasks waiting in [`Receiver::pop`] of one receiver.
type Wakers = ArcMutex<Vec<Waker>>;

fn wake_all(wakers: &Wakers) {
    // taken in its own statement, so the lock is released before waking
    let to_wake = mem::take(&mut *wakers.lock());
    for waker in to_wake {
        waker.wake();
    }
}

struct ReceiverQueue<T> {
    queue: ArcMutex<VecDeque<T>>,
    is_stopped: ArcMutex<bool>,
    wakers: Wakers,
}

impl<T> Clone for ReceiverQueue<T> {
    fn clone(&self) -> Self {
        Self {
            queue: self.queue.clone(),
            is_stopped: self.is_stopped.clone(),
            wakers: self.wakers.clone(),
        }
    }
}

struct ReceiverSubscription<T> {
    deliver: Arc<dyn Fn(&T) + Send + Sync>,
    wakers: Wakers,
}

impl<T> Clone for ReceiverSubscription<T> {
    fn clone(&self) -> Self {
        Self {
            deliver: self.deliver.clone(),
            wakers: self.wakers.clone(),
        }
    }
}

crate::dense_slot_map_index!(struct ReceiverSubscriptionIndex);

struct ReceiverSubscriptionList<T> {
    subscriptions: ArcMutex<DenseSlotMap<ReceiverSubscription<T>, ReceiverSubscriptionIndex>>,
    to_be_removed: ArcMutex<Vec<ReceiverSubscriptionIndex>>,
}

impl<T> Clone for ReceiverSubscriptionList<T> {
    fn clone(&self) -> Self {
        Self {
            subscriptions: self.subscriptions.clone(),
            to_be_removed: self.to_be_removed.clone(),
        }
    }
}

pub struct Sender<T> {
    receiver_subscriptions: ReceiverSubscriptionList<T>,
    usage_counter: UsageCounter,
    receivers_cache: Vec<ReceiverSubscription<T>>,
}

impl<T> Clone for Sender<T> {
    fn clone(&self) -> Self {
        Self {
            receiver_subscriptions: self.receiver_subscriptions.clone(),
            usage_counter: self.usage_counter.clone(),
            receivers_cache: Default::default(),
        }
    }
}

pub struct Source<T: 'static> {
    receiver: Receiver<T, ()>,
}

impl<T> Clone for Source<T> {
    fn clone(&self) -> Self {
        Self {
            receiver: self.receiver.clone(),
        }
    }
}

pub struct Receiver<T, TargetType>
where
    T: 'static,
    TargetType: 'static,
{
    receiver_subscriptions: ReceiverSubscriptionList<T>,
    queue_id: ReceiverSubscriptionIndex,
    queue: ReceiverQueue<TargetType>,
    filter_map_fn: Arc<dyn FilterMapFn<T, TargetType>>,
    usage_counter_watcher: UsageCounterWatcher,
}

impl<T> ReceiverQueue<T> {
    fn new() -> Self {
        Self {
            queue: arc_mutex_new(VecDeque::new()),
            is_stopped: arc_mutex_new(false),
            wakers: arc_mutex_new(Vec::new()),
        }
    }

    fn add_object_if_not_stopped(&self, object: T) {
        let mut queue_guard = self.queue.lock();
        if *self.is_stopped.lock() {
            return;
        }
        queue_guard.push_back(object);
        // unlocked before waking, because `Receiver::pop` locks the wakers before the queue
        drop(queue_guard);
        wake_all(&self.wakers);
    }
}

impl<T> ReceiverSubscriptionList<T> {
    fn new() -> Self {
        Self {
            subscriptions: arc_mutex_new(DenseSlotMap::new()),
            to_be_removed: arc_mutex_new(Vec::new()),
        }
    }

    fn create_mapped_receiver<TargetType>(
        &self,
        usage_counter_watcher: UsageCounterWatcher,
        filter_map_fn: Arc<dyn FilterMapFn<T, TargetType>>,
    ) -> Receiver<T, TargetType>
    where
        T: 'static,
        TargetType: Send + 'static,
    {
        let target_queue = ReceiverQueue::<TargetType>::new();
        let delivery_queue = target_queue.clone();
        let delivery_filter_map_fn = filter_map_fn.clone();
        let wakers = target_queue.wakers.clone();
        let queue_id = self.subscriptions.lock().insert(ReceiverSubscription {
            deliver: Arc::new(move |object| {
                if let Some(target) = delivery_filter_map_fn.filter_map(object) {
                    delivery_queue.add_object_if_not_stopped(target);
                }
            }),
            wakers,
        });
        Receiver {
            receiver_subscriptions: self.clone(),
            queue_id,
            queue: target_queue,
            filter_map_fn,
            usage_counter_watcher,
        }
    }

    fn handle_to_be_removed(&self) {
        // dropped after the locks are released, because a subscription may own the last
        // reference to a user filter function, whose captures can drop a sender or receiver
        let mut removed = Vec::new();

        let mut receiver_subscriptions_guard = self.subscriptions.lock();
        let mut to_be_removed_guard = self.to_be_removed.lock();
        while let Some(id) = to_be_removed_guard.pop() {
            removed.extend(receiver_subscriptions_guard.remove(id));
        }
        drop(to_be_removed_guard);
        drop(receiver_subscriptions_guard);
        drop(removed);
    }
}

impl<T> Drop for Sender<T> {
    fn drop(&mut self) {
        // releases the counter before waking, so woken receivers observe the drop; deciding
        // "last" from the release itself means senders dropped at once can't all skip the wake
        if self.usage_counter.release() != ReleaseOutcome::LastReleased {
            return;
        }

        // collected first, so the subscriptions lock is released before waking
        let all_wakers: SboVec<Wakers, 16> = self
            .receiver_subscriptions
            .subscriptions
            .lock()
            .iter()
            .map(|subscription| subscription.wakers.clone())
            .collect();
        for wakers in &all_wakers {
            wake_all(wakers);
        }
    }
}

impl<T> Default for Sender<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Sender<T> {
    pub fn new() -> Self {
        Self {
            receiver_subscriptions: ReceiverSubscriptionList::new(),
            usage_counter: UsageCounter::new(),
            receivers_cache: Default::default(),
        }
    }

    pub fn send(&mut self, object: T) {
        self.receiver_subscriptions.handle_to_be_removed();

        {
            let subscriptions = self.receiver_subscriptions.subscriptions.lock();
            self.receivers_cache.extend(subscriptions.iter().cloned());
        }

        for receiver in self.receivers_cache.drain(..) {
            (receiver.deliver)(&object);
        }
    }

    pub fn send_directly<TargetType>(&self, object: T, receiver: &Receiver<T, TargetType>)
    where
        TargetType: 'static,
    {
        self.receiver_subscriptions.handle_to_be_removed();

        if let Some(target) = receiver.filter_map_fn.filter_map(&object) {
            receiver.queue.add_object_if_not_stopped(target);
        }
    }

    pub fn create_mapped_receiver<TargetType>(
        &self,
        filter_map_fn: impl FilterMapFn<T, TargetType> + 'static,
    ) -> Receiver<T, TargetType>
    where
        T: 'static,
        TargetType: Send + 'static,
    {
        self.receiver_subscriptions
            .create_mapped_receiver(self.usage_counter.watcher(), Arc::new(filter_map_fn))
    }

    pub fn create_source(&self) -> Source<T> {
        let mut receiver = self.create_mapped_receiver(|_: &T| None);
        receiver.stop();
        Source { receiver }
    }
}

impl<T: Send> Sender<T>
where
    T: Clone + 'static,
{
    pub fn create_receiver(&self) -> Receiver<T, T> {
        self.create_mapped_receiver(|object: &T| Some(object.clone()))
    }
}

impl<T: Send> Source<T> {
    pub fn create_mapped_receiver<TargetType: Send>(
        &self,
        filter_map_fn: impl FilterMapFn<T, TargetType> + 'static,
    ) -> Receiver<T, TargetType> {
        self.receiver.receiver_subscriptions.create_mapped_receiver(
            self.receiver.usage_counter_watcher.clone(),
            Arc::new(filter_map_fn),
        )
    }
}

impl<T> Source<T>
where
    T: Clone + Send + 'static,
{
    pub fn create_receiver(&self) -> Receiver<T, T> {
        self.create_mapped_receiver(|object: &T| Some(object.clone()))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct SenderDropped;

impl<T, TargetType> Receiver<T, TargetType>
where
    T: 'static,
    TargetType: 'static,
{
    pub fn stop(&mut self) {
        *self.queue.is_stopped.lock() = true;
    }

    pub fn resume(&mut self) {
        *self.queue.is_stopped.lock() = false;
    }

    pub fn try_pop(&self) -> Result<Option<TargetType>, SenderDropped> {
        if let Some(object) = self.queue.queue.lock().pop_front() {
            Ok(Some(object))
        } else if !self.usage_counter_watcher.is_observed_in_use() {
            Err(SenderDropped)
        } else {
            Ok(None)
        }
    }

    pub async fn pop(&self) -> Result<TargetType, SenderDropped> {
        poll_fn(|context| {
            // checking and registering while holding the wakers' lock, which a send or a sender
            // drop takes after its change, means neither can slip in between unnoticed
            let mut wakers = self.queue.wakers.lock();
            match self.try_pop() {
                Ok(Some(object)) => Poll::Ready(Ok(object)),
                Err(sender_dropped) => Poll::Ready(Err(sender_dropped)),
                Ok(None) => {
                    if !wakers.iter().any(|waker| waker.will_wake(context.waker())) {
                        wakers.push(context.waker().clone());
                    }
                    Poll::Pending
                }
            }
        })
        .await
    }
}

impl<T, TargetType> Clone for Receiver<T, TargetType>
where
    T: 'static,
    TargetType: Send + 'static,
{
    fn clone(&self) -> Self {
        self.receiver_subscriptions.create_mapped_receiver(
            self.usage_counter_watcher.clone(),
            self.filter_map_fn.clone(),
        )
    }
}

impl<T, TargetType> Drop for Receiver<T, TargetType>
where
    T: 'static,
    TargetType: 'static,
{
    fn drop(&mut self) {
        self.receiver_subscriptions
            .to_be_removed
            .lock()
            .push(self.queue_id);
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[tokio::test]
    async fn send() {
        let mut sender = Sender::<String>::new();

        let receiver0 = sender.create_receiver();
        let receiver1 = sender.create_receiver();

        sender.send("0".to_string());
        sender.send("1".to_string());
        {
            let mut sender = sender.clone();
            sender.send("2".to_string());
            sender.send("3".to_string());
            sender.send("4".to_string());
        }

        assert_eq!(receiver0.try_pop().unwrap(), Some("0".to_string()));
        assert_eq!(receiver0.try_pop().unwrap(), Some("1".to_string()));
        assert_eq!(receiver0.try_pop().unwrap(), Some("2".to_string()));
        assert_eq!(receiver0.try_pop().unwrap(), Some("3".to_string()));
        assert_eq!(receiver0.try_pop().unwrap(), Some("4".to_string()));
        assert_eq!(receiver0.try_pop().unwrap(), None);

        assert_eq!(receiver1.pop().await.unwrap(), "0".to_string());
        assert_eq!(receiver1.pop().await.unwrap(), "1".to_string());
        assert_eq!(receiver1.pop().await.unwrap(), "2".to_string());
        assert_eq!(receiver1.pop().await.unwrap(), "3".to_string());
        assert_eq!(receiver1.pop().await.unwrap(), "4".to_string());
        assert_eq!(receiver1.try_pop().unwrap(), None);
    }

    #[test]
    fn send_directly() {
        let sender = Sender::<String>::new();

        let receiver0 = sender.create_receiver();
        let receiver1 = sender.create_receiver();

        sender.send_directly("0".to_string(), &receiver0);
        sender.send_directly("1".to_string(), &receiver0);
        sender.send_directly("2".to_string(), &receiver0);
        sender.send_directly("3".to_string(), &receiver0);
        sender.send_directly("4".to_string(), &receiver0);

        assert_eq!(receiver0.try_pop().unwrap(), Some("0".to_string()));
        assert_eq!(receiver0.try_pop().unwrap(), Some("1".to_string()));
        assert_eq!(receiver0.try_pop().unwrap(), Some("2".to_string()));
        assert_eq!(receiver0.try_pop().unwrap(), Some("3".to_string()));
        assert_eq!(receiver0.try_pop().unwrap(), Some("4".to_string()));

        assert_eq!(receiver1.try_pop().unwrap(), None);
    }

    #[test]
    fn send_to_mapped_receiver() {
        let mut sender = Sender::<String>::new();
        let receiver = sender.create_mapped_receiver(|object: &String| {
            object.parse::<usize>().ok().filter(|value| value % 2 == 0)
        });

        sender.send("1".to_string());
        sender.send("2".to_string());
        sender.send_directly("3".to_string(), &receiver);
        sender.send_directly("4".to_string(), &receiver);

        assert_eq!(receiver.try_pop().unwrap(), Some(2));
        assert_eq!(receiver.try_pop().unwrap(), Some(4));
        assert_eq!(receiver.try_pop().unwrap(), None);
    }

    #[test]
    fn cloned_mapped_receiver_preserves_filter_map() {
        let mut sender = Sender::<String>::new();
        let receiver0 = sender.create_mapped_receiver(|object: &String| {
            object.strip_prefix("id:").map(str::to_uppercase)
        });
        let receiver1 = receiver0.clone();

        sender.send("id:one".to_string());
        sender.send("ignored".to_string());

        assert_eq!(receiver0.try_pop().unwrap(), Some("ONE".to_string()));
        assert_eq!(receiver1.try_pop().unwrap(), Some("ONE".to_string()));
        assert_eq!(receiver0.try_pop().unwrap(), None);
        assert_eq!(receiver1.try_pop().unwrap(), None);
    }

    #[test]
    fn mapped_receiver_stop_and_resume() {
        let mut sender = Sender::<usize>::new();
        let mut receiver = sender.create_mapped_receiver(|value: &usize| value.checked_mul(2));

        sender.send(1);
        receiver.stop();
        sender.send(2);
        receiver.resume();
        sender.send(3);

        assert_eq!(receiver.try_pop().unwrap(), Some(2));
        assert_eq!(receiver.try_pop().unwrap(), Some(6));
        assert_eq!(receiver.try_pop().unwrap(), None);
    }

    #[test]
    fn mapped_receiver_supports_non_clone_target() {
        struct NonCloneTarget(usize);

        let mut sender = Sender::<usize>::new();
        let receiver = sender.create_mapped_receiver(|value: &usize| Some(NonCloneTarget(*value)));

        sender.send(7);

        assert_eq!(receiver.try_pop().unwrap().unwrap().0, 7);
    }

    #[test]
    fn send_stop_send_resume_send() {
        let mut sender = Sender::<String>::new();

        let mut receiver = sender.create_receiver();

        sender.send("0".to_string());
        sender.send("1".to_string());

        receiver.stop();

        sender.send("2".to_string());
        sender.send("3".to_string());

        receiver.resume();

        sender.send("4".to_string());

        assert_eq!(receiver.try_pop().unwrap(), Some("0".to_string()));
        assert_eq!(receiver.try_pop().unwrap(), Some("1".to_string()));
        assert_eq!(receiver.try_pop().unwrap(), Some("4".to_string()));
    }

    #[test]
    fn drop_receiver() {
        let mut sender = Sender::<String>::new();

        {
            let _receiver = sender.create_receiver();

            sender.send("0".to_string());
            sender.send("1".to_string());
        }

        sender.send("0".to_string());

        assert_eq!(sender.receiver_subscriptions.subscriptions.lock().len(), 0);
    }

    #[test]
    fn drop_receiver_whose_filter_owns_a_receiver() {
        let mut sender = Sender::<usize>::new();
        let inner = sender.create_receiver();
        let outer = sender.create_mapped_receiver(move |object: &usize| {
            let _inner = &inner;
            Some(*object)
        });
        drop(outer);

        // dropping the filter drops `inner`, which must not deadlock on the subscription locks
        sender.send(0);
        sender.send(1);

        assert_eq!(sender.receiver_subscriptions.subscriptions.lock().len(), 0);
    }

    #[test]
    fn stopped_receiver_rejects_an_object_whose_drop_uses_the_receiver() {
        struct PopsOnDrop(Arc<parking_lot::Mutex<Option<Receiver<usize, PopsOnDrop>>>>);

        impl Drop for PopsOnDrop {
            fn drop(&mut self) {
                if let Some(receiver) = &*self.0.lock() {
                    assert!(receiver.try_pop().unwrap().is_none());
                }
            }
        }

        let mut sender = Sender::<usize>::new();
        let slot = Arc::new(parking_lot::Mutex::new(None));
        let filter_slot = slot.clone();
        let mut receiver =
            sender.create_mapped_receiver(move |_: &usize| Some(PopsOnDrop(filter_slot.clone())));
        receiver.stop();
        *slot.lock() = Some(receiver);

        // the rejected object's drop pops, which must not deadlock on the receiver's queue lock
        sender.send(0);

        let receiver = slot.lock().take().unwrap();
        assert!(receiver.try_pop().unwrap().is_none());
    }

    #[tokio::test]
    async fn drop_sender() {
        let (mut receiver0, receiver1, source) = {
            let mut sender = Sender::<usize>::new();
            let source = sender.create_source();
            let ret = (sender.create_receiver(), source.create_receiver(), source);

            sender.send(7);

            let receiver = sender.create_receiver();
            let receiver_handle = tokio::spawn(async move {
                assert!(receiver.pop().await.is_err());
            });

            tokio::time::sleep(Duration::from_millis(100)).await;

            drop(sender);

            receiver_handle.await.unwrap();

            ret
        };

        let receiver2 = source.create_receiver();

        assert_eq!(receiver0.try_pop().unwrap(), Some(7));
        assert_eq!(receiver1.try_pop().unwrap(), Some(7));

        receiver0.stop();
        assert_eq!(receiver0.try_pop(), Err(SenderDropped));
        assert_eq!(receiver0.pop().await, Err(SenderDropped));

        assert_eq!(receiver1.try_pop(), Err(SenderDropped));
        assert_eq!(receiver1.pop().await, Err(SenderDropped));

        assert_eq!(receiver2.try_pop(), Err(SenderDropped));
        assert_eq!(receiver2.pop().await, Err(SenderDropped));
    }

    /// Runs `future` to completion on the current thread, parking it while the future is pending.
    fn block_on<F: Future>(future: F) -> F::Output {
        struct ThreadWaker(std::thread::Thread);

        impl std::task::Wake for ThreadWaker {
            fn wake(self: Arc<Self>) {
                self.0.unpark();
            }
        }

        let waker = Arc::new(ThreadWaker(std::thread::current())).into();
        let mut context = std::task::Context::from_waker(&waker);
        let mut future = std::pin::pin!(future);
        loop {
            match future.as_mut().poll(&mut context) {
                std::task::Poll::Ready(output) => return output,
                std::task::Poll::Pending => std::thread::park(),
            }
        }
    }

    /// Starts `receiver.pop()` on a new thread; its result arrives on the returned channel.
    fn pop_on_another_thread(
        receiver: Receiver<u32, u32>,
    ) -> std::sync::mpsc::Receiver<Result<u32, SenderDropped>> {
        let (result_sender, result_receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = result_sender.send(block_on(receiver.pop()));
        });
        result_receiver
    }

    // `pop` checks the queue and then waits; a send or sender drop from another thread must wake
    // it whenever it happens. The window between the check and the wait is too short for these
    // tests to hit reliably, so they only catch wakeups that are lost every time.
    const RACE_ROUNDS: usize = 2000;

    #[test]
    fn pop_does_not_miss_a_send_from_another_thread() {
        for _ in 0..RACE_ROUNDS {
            let mut sender = Sender::<u32>::new();
            let result = pop_on_another_thread(sender.create_receiver());

            sender.send(7);
            assert_eq!(result.recv_timeout(Duration::from_secs(1)), Ok(Ok(7)));
        }
    }

    #[test]
    fn pop_does_not_miss_a_sender_drop_from_another_thread() {
        for _ in 0..RACE_ROUNDS {
            let sender = Sender::<u32>::new();
            let result = pop_on_another_thread(sender.create_receiver());

            drop(sender);
            assert_eq!(
                result.recv_timeout(Duration::from_secs(1)),
                Ok(Err(SenderDropped))
            );
        }
    }

    #[test]
    fn pop_wakes_when_the_last_two_senders_are_dropped_at_once() {
        for _ in 0..RACE_ROUNDS {
            let sender = Sender::<u32>::new();
            let result = pop_on_another_thread(sender.create_receiver());

            // drops two clones on two threads at the same moment
            let barrier = Arc::new(std::sync::Barrier::new(2));
            let droppers: Vec<_> = [sender.clone(), sender]
                .into_iter()
                .map(|sender| {
                    let barrier = barrier.clone();
                    std::thread::spawn(move || {
                        barrier.wait();
                        drop(sender);
                    })
                })
                .collect();
            for dropper in droppers {
                dropper.join().unwrap();
            }

            assert_eq!(
                result.recv_timeout(Duration::from_secs(1)),
                Ok(Err(SenderDropped))
            );
        }
    }
}
