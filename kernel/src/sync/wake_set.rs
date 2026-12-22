use alloc::collections::VecDeque;
use core::sync::atomic::{AtomicU32, Ordering};
use spin::Mutex;

use crate::memory::address::VirtualAddress;

use super::futex::{futex_wait, futex_wake};

pub struct WakeSet {
    wake_signal: AtomicU32,
    ready_queue: Mutex<VecDeque<u32>>,
}

impl WakeSet {
    pub fn new() -> Self {
        Self {
            wake_signal: AtomicU32::new(0),
            ready_queue: Mutex::new(VecDeque::new()),
        }
    }

    /// `op_address` is the address of the completed AsyncOp in the owning
    /// task's address space, or 0xffff_ffff for a wake that is not tied to
    /// an op.
    pub fn wake(&self, op_address: u32) {
        self.ready_queue.lock().push_back(op_address);
        let _ = self.wake_signal.fetch_add(1, Ordering::SeqCst);
        futex_wake(VirtualAddress::new(self.wake_signal.as_ptr() as u32), 1);
    }

    /// A timeout of zero polls: it takes what is already queued and never
    /// blocks.
    fn wait_for_signal(&self, timeout: Option<u32>) {
        if timeout == Some(0) {
            return;
        }
        // block while the signal is still zero
        futex_wait(
            VirtualAddress::new(self.wake_signal.as_ptr() as u32),
            0,
            timeout,
        );
    }

    // Warning: Don't call this if you're holding the current task lock
    pub fn wait(&self, timeout: Option<u32>) -> u32 {
        self.wait_for_signal(timeout);
        let mut queue = self.ready_queue.lock();
        let result = queue.pop_front().unwrap_or(0xffff_ffff);
        // Reset the signal to match the remaining queue length so that
        // the next futex_wait blocks if there's nothing left.
        self.wake_signal.store(queue.len() as u32, Ordering::SeqCst);
        result
    }

    // Warning: Don't call this if you're holding the current task lock
    pub fn wait_batch(&self, timeout: Option<u32>, buffer: &mut [u32]) -> usize {
        self.wait_for_signal(timeout);
        let mut queue = self.ready_queue.lock();
        let count = queue.len().min(buffer.len());
        for i in 0..count {
            buffer[i] = queue.pop_front().unwrap();
        }
        self.wake_signal.store(queue.len() as u32, Ordering::SeqCst);
        count
    }
}
