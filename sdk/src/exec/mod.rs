//! Async runtime for IDOS programs: `async fn`s over the kernel's AsyncOp
//! and wake set API.
//!
//! ```ignore
//! exec::block_on(async {
//!     let (result, buf) = exec::read(handle, vec![0u8; 512], 0).await;
//! });
//! ```
//!
//! A driver is usually one loop that owns its state and waits on several
//! event sources at once:
//!
//! ```ignore
//! let mut interrupts = exec::irqs(irq_handle);
//! let mut requests = exec::messages(queue_handle);
//! loop {
//!     match exec::select(interrupts.next(), requests.next()).await {
//!         Either::Left(_) => { device.handle_interrupt(); interrupts.ack(); }
//!         Either::Right(Ok((_, message))) => device.handle_request(message),
//!         Either::Right(Err(_)) => break,
//!     }
//! }
//! ```
//!
//! Everything here must be called from inside [`block_on`], which is not
//! reentrant. Dropping an op's future before it resolves is safe: the op and
//! its buffer stay allocated until the kernel reports completion, and the
//! result is discarded.

mod buf;
mod io;
mod reactor;
mod source;
mod time;

use core::future::Future;

use idos_async::Executor;
use reactor::{Reactor, ReactorPark};

pub use buf::{IoBuf, IoBufMut};
pub use idos_async::{join, select, yield_now, Either, JoinHandle};
pub use io::{close, map_file, open, raw_op, read, share, write, Op};
pub use source::{irqs, messages, Irqs, Messages};
pub use time::{sleep, Sleep};

pub(crate) struct Runtime {
    executor: Executor,
    reactor: Reactor,
}

const NO_RUNTIME: usize = usize::MAX;

// Initialised to a non-zero value on purpose: the loader does not guarantee a
// zeroed BSS.
static mut CURRENT: usize = NO_RUNTIME;

pub(crate) fn runtime() -> &'static Runtime {
    let current = unsafe { CURRENT };
    if current == NO_RUNTIME {
        panic!("exec used outside of exec::block_on");
    }
    unsafe { &*(current as *const Runtime) }
}

/// Run a future to completion on this task, along with anything it spawns.
pub fn block_on<F: Future>(future: F) -> F::Output {
    let runtime = Runtime {
        executor: Executor::new(),
        reactor: Reactor::new(),
    };
    unsafe { CURRENT = &runtime as *const Runtime as usize };
    let output = runtime
        .executor
        .block_on(future, &mut ReactorPark(&runtime.reactor));
    unsafe { CURRENT = NO_RUNTIME };
    output
}

/// Start a future running alongside the current one.
pub fn spawn<F>(future: F) -> JoinHandle<F::Output>
where
    F: Future + 'static,
{
    runtime().executor.spawn(future)
}
