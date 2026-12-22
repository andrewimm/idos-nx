use alloc::rc::Rc;
use core::cell::{Cell, RefCell};
use core::future::Future;
use core::pin::Pin;
use core::task::{Context, Poll, Waker};

struct State<T> {
    output: Cell<Option<T>>,
    waiter: RefCell<Option<Waker>>,
}

/// Resolves to a spawned task's output. Dropping it detaches the task, which
/// keeps running.
pub struct JoinHandle<T> {
    state: Rc<State<T>>,
}

pub(crate) struct Completion<T> {
    state: Rc<State<T>>,
}

pub(crate) fn channel<T>() -> (JoinHandle<T>, Completion<T>) {
    let state = Rc::new(State {
        output: Cell::new(None),
        waiter: RefCell::new(None),
    });
    (
        JoinHandle {
            state: state.clone(),
        },
        Completion { state },
    )
}

impl<T> Completion<T> {
    pub(crate) fn complete(self, output: T) {
        self.state.output.set(Some(output));
        let waiter = self.state.waiter.borrow_mut().take();
        if let Some(waker) = waiter {
            waker.wake();
        }
    }
}

impl<T> Future for JoinHandle<T> {
    type Output = T;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<T> {
        match self.state.output.take() {
            Some(output) => Poll::Ready(output),
            None => {
                *self.state.waiter.borrow_mut() = Some(cx.waker().clone());
                Poll::Pending
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::executor::tests::{ScriptedPark, Signal};
    use crate::Executor;

    #[test]
    fn a_dropped_handle_detaches_the_task() {
        let executor = Executor::new();
        let start = Signal::default();
        let done = Signal::default();
        drop(executor.spawn({
            let (start, done) = (start.clone(), done.clone());
            async move {
                start.wait().await;
                done.set();
            }
        }));
        let mut park = ScriptedPark::default().then({
            let start = start.clone();
            move || start.set()
        });
        executor.block_on(done.wait(), &mut park);
    }
}
