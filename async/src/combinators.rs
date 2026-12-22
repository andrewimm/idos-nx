use core::future::Future;
use core::pin::Pin;
use core::task::{Context, Poll};

/// Give other ready tasks, and the executor's event source, a turn.
pub fn yield_now() -> YieldNow {
    YieldNow { yielded: false }
}

pub struct YieldNow {
    yielded: bool,
}

impl Future for YieldNow {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.yielded {
            return Poll::Ready(());
        }
        self.yielded = true;
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Either<A, B> {
    Left(A),
    Right(B),
}

/// Resolve with whichever future finishes first; the other is dropped, which
/// cancels it. If both are ready at once, the left one wins.
pub fn select<A: Future, B: Future>(left: A, right: B) -> Select<A, B> {
    Select { left, right }
}

pub struct Select<A, B> {
    left: A,
    right: B,
}

impl<A: Future, B: Future> Future for Select<A, B> {
    type Output = Either<A::Output, B::Output>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        // Safety: the fields are never moved out of the pinned struct.
        let this = unsafe { self.get_unchecked_mut() };
        let left = unsafe { Pin::new_unchecked(&mut this.left) };
        if let Poll::Ready(output) = left.poll(cx) {
            return Poll::Ready(Either::Left(output));
        }
        let right = unsafe { Pin::new_unchecked(&mut this.right) };
        if let Poll::Ready(output) = right.poll(cx) {
            return Poll::Ready(Either::Right(output));
        }
        Poll::Pending
    }
}

/// Run two futures to completion concurrently.
pub fn join<A: Future, B: Future>(left: A, right: B) -> Join<A, B> {
    Join {
        left: MaybeDone::Running(left),
        right: MaybeDone::Running(right),
    }
}

pub struct Join<A: Future, B: Future> {
    left: MaybeDone<A>,
    right: MaybeDone<B>,
}

enum MaybeDone<F: Future> {
    Running(F),
    Done(F::Output),
    Taken,
}

impl<F: Future> MaybeDone<F> {
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> bool {
        // Safety: the future is polled in place and then dropped in place;
        // it is never moved.
        let this = unsafe { self.get_unchecked_mut() };
        let output = match this {
            Self::Running(future) => match unsafe { Pin::new_unchecked(future) }.poll(cx) {
                Poll::Ready(output) => output,
                Poll::Pending => return false,
            },
            Self::Done(_) => return true,
            Self::Taken => panic!("Join polled after completion"),
        };
        *this = Self::Done(output);
        true
    }

    fn take(self: Pin<&mut Self>) -> F::Output {
        // Safety: only called once the future has been replaced by its
        // output, which is not pinned.
        let this = unsafe { self.get_unchecked_mut() };
        match core::mem::replace(this, Self::Taken) {
            Self::Done(output) => output,
            _ => unreachable!(),
        }
    }
}

impl<A: Future, B: Future> Future for Join<A, B> {
    type Output = (A::Output, B::Output);

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        // Safety: the fields are only reached through pinned references.
        let this = unsafe { self.get_unchecked_mut() };
        let mut left = unsafe { Pin::new_unchecked(&mut this.left) };
        let mut right = unsafe { Pin::new_unchecked(&mut this.right) };
        let left_done = left.as_mut().poll(cx);
        let right_done = right.as_mut().poll(cx);
        if left_done && right_done {
            Poll::Ready((left.take(), right.take()))
        } else {
            Poll::Pending
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::executor::tests::{ScriptedPark, Signal};
    use crate::Executor;
    use std::rc::Rc;

    #[test]
    fn yield_lets_other_tasks_run() {
        let executor = Executor::new();
        let signal = Signal::default();
        executor.spawn({
            let signal = signal.clone();
            async move { signal.set() }
        });
        let mut park = ScriptedPark::default();
        let waiter = signal.clone();
        executor.block_on(
            async move {
                yield_now().await;
                waiter.wait().await;
            },
            &mut park,
        );
        assert_eq!(signal.polls(), 1);
    }

    #[test]
    fn select_resolves_with_the_first_and_drops_the_other() {
        let executor = Executor::new();
        let fast = Signal::default();
        let slow = Signal::default();
        let marker = Rc::new(());
        let held = marker.clone();
        let slow_wait = slow.wait();
        let loser = async move {
            let _held = held;
            slow_wait.await;
            1
        };
        let fast_wait = fast.wait();
        let winner = async move {
            fast_wait.await;
            2
        };
        let mut park = ScriptedPark::default().then({
            let fast = fast.clone();
            move || fast.set()
        });
        let result = executor.block_on(select(loser, winner), &mut park);
        assert_eq!(result, Either::Right(2));
        assert_eq!(Rc::strong_count(&marker), 1);
    }

    #[test]
    fn join_waits_for_both() {
        let executor = Executor::new();
        let first = Signal::default();
        let second = Signal::default();
        let mut park = ScriptedPark::default()
            .then({
                let second = second.clone();
                move || second.set()
            })
            .then({
                let first = first.clone();
                move || first.set()
            });
        let (a, b) = (first.wait(), second.wait());
        let result = executor.block_on(
            join(
                async move {
                    a.await;
                    "a"
                },
                async move {
                    b.await;
                    "b"
                },
            ),
            &mut park,
        );
        assert_eq!(result, ("a", "b"));
    }
}
