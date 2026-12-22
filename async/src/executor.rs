use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::rc::{Rc, Weak};
use core::cell::{Cell, RefCell};
use core::future::Future;
use core::pin::{pin, Pin};
use core::task::{Context, Poll};

use crate::join::{self, JoinHandle};
use crate::waker::{waker_for, Wakeable};

/// How long [`Park::park`] may take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParkMode {
    /// Tasks are ready to run: collect events that have already arrived and
    /// return without blocking.
    Poll,
    /// Nothing can run until an event arrives: block until one does.
    Wait,
}

/// The executor's connection to the outside world. `park` collects events
/// and wakes the tasks that were waiting for them.
pub trait Park {
    fn park(&mut self, mode: ParkMode);
}

struct Shared {
    run_queue: RefCell<VecDeque<Rc<Task>>>,
}

/// A spawned future. It is kept alive by the run queue while it is ready and
/// by its wakers while it waits, so a task nothing can wake is freed.
struct Task {
    future: RefCell<Option<Pin<Box<dyn Future<Output = ()>>>>>,
    queued: Cell<bool>,
    shared: Weak<Shared>,
}

impl Wakeable for Task {
    fn wake(this: &Rc<Self>) {
        if this.queued.replace(true) {
            return;
        }
        if let Some(shared) = this.shared.upgrade() {
            shared.run_queue.borrow_mut().push_back(this.clone());
        }
    }
}

struct MainFlag(Cell<bool>);

impl Wakeable for MainFlag {
    fn wake(this: &Rc<Self>) {
        this.0.set(true);
    }
}

pub struct Executor {
    shared: Rc<Shared>,
}

impl Executor {
    pub fn new() -> Self {
        Self {
            shared: Rc::new(Shared {
                run_queue: RefCell::new(VecDeque::new()),
            }),
        }
    }

    pub fn spawner(&self) -> Spawner {
        Spawner {
            shared: Rc::downgrade(&self.shared),
        }
    }

    pub fn spawn<F>(&self, future: F) -> JoinHandle<F::Output>
    where
        F: Future + 'static,
    {
        self.spawner().spawn(future)
    }

    pub fn has_ready(&self) -> bool {
        !self.shared.run_queue.borrow().is_empty()
    }

    /// Poll every task that was ready when this was called, once. Tasks woken
    /// while it runs wait for the next call, so the caller gets a chance to
    /// park in between.
    pub fn run_ready(&self) {
        let batch = core::mem::take(&mut *self.shared.run_queue.borrow_mut());
        for task in batch {
            task.queued.set(false);
            let waker = waker_for(task.clone());
            let mut cx = Context::from_waker(&waker);
            let mut slot = task.future.borrow_mut();
            let finished = match slot.as_mut() {
                Some(future) => future.as_mut().poll(&mut cx).is_ready(),
                None => false,
            };
            if finished {
                *slot = None;
            }
        }
    }

    /// Run `future` to completion, polling spawned tasks alongside it. Tasks
    /// still pending when it completes stay on the executor.
    pub fn block_on<F, P>(&self, future: F, park: &mut P) -> F::Output
    where
        F: Future,
        P: Park,
    {
        let mut future = pin!(future);
        let woken = Rc::new(MainFlag(Cell::new(true)));
        let waker = waker_for(woken.clone());
        let mut cx = Context::from_waker(&waker);
        loop {
            if woken.0.replace(false) {
                if let Poll::Ready(output) = future.as_mut().poll(&mut cx) {
                    return output;
                }
            }
            self.run_ready();
            let busy = woken.0.get() || self.has_ready();
            park.park(if busy { ParkMode::Poll } else { ParkMode::Wait });
        }
    }
}

impl Default for Executor {
    fn default() -> Self {
        Self::new()
    }
}

/// A handle for spawning onto an executor from inside its tasks.
#[derive(Clone)]
pub struct Spawner {
    shared: Weak<Shared>,
}

impl Spawner {
    /// Spawn a task. It first runs on the executor's next turn. If the
    /// executor is gone, the future is dropped and the handle never resolves.
    pub fn spawn<F>(&self, future: F) -> JoinHandle<F::Output>
    where
        F: Future + 'static,
    {
        let (handle, completion) = join::channel();
        let Some(shared) = self.shared.upgrade() else {
            return handle;
        };
        let task = Rc::new(Task {
            future: RefCell::new(Some(Box::pin(async move {
                completion.complete(future.await);
            }))),
            queued: Cell::new(true),
            shared: self.shared.clone(),
        });
        shared.run_queue.borrow_mut().push_back(task);
        handle
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use core::task::Waker;
    use std::rc::Rc;
    use std::vec::Vec;

    /// A value that tasks can wait on and tests can set from "outside".
    #[derive(Clone, Default)]
    pub(crate) struct Signal(Rc<SignalState>);

    #[derive(Default)]
    struct SignalState {
        set: Cell<bool>,
        waker: RefCell<Option<Waker>>,
        polls: Cell<usize>,
    }

    impl Signal {
        pub(crate) fn set(&self) {
            self.0.set.set(true);
            if let Some(waker) = self.0.waker.borrow_mut().take() {
                waker.wake();
            }
        }

        pub(crate) fn polls(&self) -> usize {
            self.0.polls.get()
        }

        pub(crate) fn wait(&self) -> SignalWait {
            SignalWait(self.clone())
        }
    }

    pub(crate) struct SignalWait(Signal);

    impl Future for SignalWait {
        type Output = ();

        fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
            let state = &self.0 .0;
            state.polls.set(state.polls.get() + 1);
            if state.set.get() {
                Poll::Ready(())
            } else {
                *state.waker.borrow_mut() = Some(cx.waker().clone());
                Poll::Pending
            }
        }
    }

    /// Runs a script of outside events, one per blocking park.
    #[derive(Default)]
    pub(crate) struct ScriptedPark {
        pub(crate) on_wait: VecDeque<Box<dyn FnOnce()>>,
        pub(crate) modes: Vec<ParkMode>,
    }

    impl ScriptedPark {
        pub(crate) fn then(mut self, event: impl FnOnce() + 'static) -> Self {
            self.on_wait.push_back(Box::new(event));
            self
        }
    }

    impl Park for ScriptedPark {
        fn park(&mut self, mode: ParkMode) {
            self.modes.push(mode);
            if mode == ParkMode::Wait {
                let event = self
                    .on_wait
                    .pop_front()
                    .expect("executor would block forever");
                event();
            }
        }
    }

    #[test]
    fn block_on_returns_the_output() {
        let executor = Executor::new();
        let mut park = ScriptedPark::default();
        assert_eq!(executor.block_on(async { 7 }, &mut park), 7);
    }

    #[test]
    fn spawned_tasks_run_and_join() {
        let executor = Executor::new();
        let mut park = ScriptedPark::default();
        let handle = executor.spawn(async { 40 + 2 });
        assert_eq!(executor.block_on(handle, &mut park), 42);
    }

    #[test]
    fn tasks_are_only_polled_when_woken() {
        let executor = Executor::new();
        let signal = Signal::default();
        let other = Signal::default();
        let handle = executor.spawn({
            let signal = signal.clone();
            async move { signal.wait().await }
        });
        let mut park = ScriptedPark::default()
            .then({
                let other = other.clone();
                move || other.set()
            })
            .then({
                let signal = signal.clone();
                move || signal.set()
            });
        let waiter = other.clone();
        executor.block_on(
            async move {
                waiter.wait().await;
                handle.await
            },
            &mut park,
        );
        assert_eq!(signal.polls(), 2);
    }

    #[test]
    fn a_wake_before_parking_is_not_lost() {
        let executor = Executor::new();
        let signal = Signal::default();
        let handle = executor.spawn({
            let signal = signal.clone();
            async move { signal.wait().await }
        });
        let setter = signal.clone();
        let mut park = ScriptedPark::default();
        executor.block_on(
            async move {
                crate::yield_now().await;
                setter.set();
                handle.await
            },
            &mut park,
        );
        assert!(park.modes.iter().all(|mode| *mode == ParkMode::Poll));
    }

    #[test]
    fn parks_in_wait_mode_only_when_idle() {
        let executor = Executor::new();
        let signal = Signal::default();
        let mut park = ScriptedPark::default().then({
            let signal = signal.clone();
            move || signal.set()
        });
        executor.block_on(signal.wait(), &mut park);
        assert_eq!(park.modes, [ParkMode::Wait]);
    }

    #[test]
    fn a_task_nothing_can_wake_is_freed() {
        struct Never;
        impl Future for Never {
            type Output = ();
            fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
                Poll::Pending
            }
        }

        let executor = Executor::new();
        let marker = Rc::new(());
        let held = marker.clone();
        drop(executor.spawn(async move {
            let _held = held;
            Never.await
        }));
        assert_eq!(Rc::strong_count(&marker), 2);
        executor.run_ready();
        assert_eq!(Rc::strong_count(&marker), 1);
    }

    #[test]
    fn spawning_after_the_executor_is_gone_drops_the_future() {
        let executor = Executor::new();
        let spawner = executor.spawner();
        drop(executor);
        let marker = Rc::new(());
        let held = marker.clone();
        let _handle = spawner.spawn(async move { drop(held) });
        assert_eq!(Rc::strong_count(&marker), 1);
    }
}
