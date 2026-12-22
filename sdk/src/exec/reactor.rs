use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use core::sync::atomic::Ordering;
use core::task::Waker;

use idos_api::io::error::IoError;
use idos_api::io::{AsyncOp, Handle};
use idos_api::syscall::io::{append_io_op, create_wake_set, drain_wake_set};
use idos_api::syscall::time::get_monotonic_ms;
use idos_async::{Park, ParkMode};

pub(crate) trait Keep {}
impl<T> Keep for T {}

/// An op the kernel may still write to. The reactor holds a reference from
/// submission until the kernel's completion report has been drained, so the
/// op's address cannot be reused while a report naming it is outstanding.
pub(crate) struct OpSlot {
    pub(crate) op: AsyncOp,
    pub(crate) done: Cell<bool>,
    pub(crate) waker: RefCell<Option<Waker>>,
    /// The buffer of an op whose future was dropped before it completed.
    pub(crate) kept: RefCell<Option<Box<dyn Keep>>>,
}

pub(crate) struct Timer {
    pub(crate) deadline: u64,
    pub(crate) done: Cell<bool>,
    pub(crate) waker: RefCell<Option<Waker>>,
}

pub(crate) struct Reactor {
    wake_set: Handle,
    pending: RefCell<BTreeMap<u32, Rc<OpSlot>>>,
    timers: RefCell<Vec<Rc<Timer>>>,
}

impl Reactor {
    pub(crate) fn new() -> Self {
        Self {
            wake_set: create_wake_set(),
            pending: RefCell::new(BTreeMap::new()),
            timers: RefCell::new(Vec::new()),
        }
    }

    pub(crate) fn submit(&self, handle: Handle, op: AsyncOp) -> Rc<OpSlot> {
        self.submit_with(op, |op, wake_set| {
            append_io_op(handle, op, Some(wake_set)) & 0x8000_0000 == 0
        })
    }

    /// Hand an op to the kernel through `send`, which says whether the kernel
    /// accepted it and will report its completion to the wake set.
    pub(crate) fn submit_with(
        &self,
        op: AsyncOp,
        send: impl FnOnce(&AsyncOp, Handle) -> bool,
    ) -> Rc<OpSlot> {
        let slot = Rc::new(OpSlot {
            op,
            done: Cell::new(false),
            waker: RefCell::new(None),
            kept: RefCell::new(None),
        });
        let accepted = send(&slot.op, self.wake_set);
        if accepted {
            let address = &slot.op as *const AsyncOp as u32;
            self.pending.borrow_mut().insert(address, slot.clone());
        } else {
            // The kernel refused the op, so it will never report on it.
            let error: u32 = IoError::FileHandleInvalid.into();
            slot.op
                .return_value
                .store(error | 0x8000_0000, Ordering::SeqCst);
            slot.done.set(true);
        }
        slot
    }

    pub(crate) fn add_timer(&self, timer: Rc<Timer>) {
        self.timers.borrow_mut().push(timer);
    }

    fn complete(&self, address: u32) {
        let slot = self.pending.borrow_mut().remove(&address);
        if let Some(slot) = slot {
            slot.done.set(true);
            let waker = slot.waker.borrow_mut().take();
            if let Some(waker) = waker {
                waker.wake();
            }
        }
    }

    fn fire_timers(&self) {
        if self.timers.borrow().is_empty() {
            return;
        }
        let now = get_monotonic_ms();
        let mut expired = Vec::new();
        self.timers.borrow_mut().retain(|timer| {
            if timer.done.get() {
                return false;
            }
            if timer.deadline <= now {
                expired.push(timer.clone());
                return false;
            }
            true
        });
        for timer in expired {
            timer.done.set(true);
            let waker = timer.waker.borrow_mut().take();
            if let Some(waker) = waker {
                waker.wake();
            }
        }
    }

    fn time_until_next_timer(&self) -> Option<u32> {
        let timers = self.timers.borrow();
        let next = timers
            .iter()
            .filter(|timer| !timer.done.get())
            .map(|timer| timer.deadline)
            .min()?;
        let now = get_monotonic_ms();
        // Zero would turn the wait into a poll and spin until the deadline.
        Some(next.saturating_sub(now).clamp(1, 0xffff_fffe) as u32)
    }
}

impl Drop for Reactor {
    fn drop(&mut self) {
        // The kernel can still write to ops that have not completed.
        core::mem::forget(core::mem::take(&mut *self.pending.borrow_mut()));
    }
}

///          .-[o][o][o]-.
///         /|  |  |  |  |\                 .-"""-.
///        / |  |  |  |  | \              .'       '.
///       /  |  |  |  |  |  \            /           \         .---.
///      /|  |  |  |  |  |  |\          |  CORE LOOP  |       /|   |\
///     / |  |  |  |  |  |  | \          \           /       / |   | \
///    /  |  |  |  |  |  |  |  \          '.       .'       /  |   |  \
///   /|  |  |  |  |  |  |  |  |\           '-. .-'        /|  |   |  |\
/// _/_|__|__|__|__|__|__|__|__|_\____________'X'_________/_|__|___|__|_\_
///
///     ( ~ )   ( ~ )      .==========================.
///      ) (     ) (       |  ~*~  REACTOR PARK  ~*~  |           |>
///     _____   _____      |You must be async to ride!|          /|\
///     \   /   \   /      '=||====================||='        / / \ \
///     )   (   )   (        ||   o    \o/    o    ||        /__/___\__\
///    /     \ /     \       ||  /|\    |    /|\   ||        |   | |   |
///    |_____| |_____|       ||  / \   / \   / \   ||        |___| |___|
/// ======================================================================
/// Welcome to ReactorPark!
/// Guests are asked not to block the line. If the queue is empty, please park
/// until woken.
pub(crate) struct ReactorPark<'a>(pub(crate) &'a Reactor);

impl Park for ReactorPark<'_> {
    fn park(&mut self, mode: ParkMode) {
        let reactor = self.0;
        let mut timeout = match mode {
            ParkMode::Poll => Some(0),
            ParkMode::Wait => reactor.time_until_next_timer(),
        };
        let mut completed = [0u32; 32];
        loop {
            if timeout == Some(0) && reactor.pending.borrow().is_empty() {
                break;
            }
            let count = drain_wake_set(reactor.wake_set, timeout, &mut completed) as usize;
            for address in &completed[..count] {
                reactor.complete(*address);
            }
            if count < completed.len() {
                break;
            }
            timeout = Some(0);
        }
        reactor.fire_timers();
    }
}
