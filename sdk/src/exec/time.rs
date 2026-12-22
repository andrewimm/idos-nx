use alloc::rc::Rc;
use core::cell::{Cell, RefCell};
use core::future::Future;
use core::pin::Pin;
use core::task::{Context, Poll};

use idos_api::syscall::time::get_monotonic_ms;

use super::reactor::Timer;
use super::runtime;

/// Resolve after at least `ms` milliseconds. The wake-up is rounded up to the
/// kernel's scheduler tick.
pub fn sleep(ms: u32) -> Sleep {
    let timer = Rc::new(Timer {
        deadline: get_monotonic_ms() + ms as u64,
        done: Cell::new(false),
        waker: RefCell::new(None),
    });
    runtime().reactor.add_timer(timer.clone());
    Sleep { timer }
}

pub struct Sleep {
    timer: Rc<Timer>,
}

impl Future for Sleep {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.timer.done.get() {
            return Poll::Ready(());
        }
        *self.timer.waker.borrow_mut() = Some(cx.waker().clone());
        Poll::Pending
    }
}

impl Drop for Sleep {
    fn drop(&mut self) {
        self.timer.done.set(true);
    }
}
