//! A small single-threaded async executor shared by IDOS userspace and,
//! eventually, the kernel. It has no allocator, panic handler or syscalls of
//! its own: whoever embeds it supplies a [`Park`] implementation that turns
//! outside events (I/O completions, timers) into calls to `Waker::wake`.
//!
//! An executor and everything spawned on it belong to one IDOS task, and a
//! task only ever runs on one core at a time. Futures are therefore not
//! required to be `Send`, and wakers are reference counted without atomics.
//! Wakers must not be handed to another task.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

mod combinators;
mod executor;
mod join;
mod waker;

pub use combinators::{join, select, yield_now, Either, Join, Select, YieldNow};
pub use executor::{Executor, Park, ParkMode, Spawner};
pub use join::JoinHandle;
