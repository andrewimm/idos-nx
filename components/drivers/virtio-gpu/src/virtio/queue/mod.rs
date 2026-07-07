use core::ptr::NonNull;

pub mod chain;
pub mod desc;

use self::chain::{ChainElement, ChainToken, Completion};
use self::desc::{DescIndex, FreeList, VirtqAvail, VirtqDesc, VirtqUsed};

pub struct Virtq<const N: usize> {
    /// Track the available size of the desc ring.
    /// Even though the backing size is determined at compile time, it's
    /// possible that the device reports a smaller queue size and we need to
    /// limit the usable area.
    size: u16,
    queue_index: u16,

    desc: NonNull<VirtqDesc>,
    avail: NonNull<VirtqAvail<N>>,
    used: NonNull<VirtqUsed<N>>,

    notify_addr: *mut u16,

    free_list: FreeList,
    last_used_idx: DescIndex,

    /// Every time we submit a chain, we return a unique chain token.
    /// We associate an optional chain token with each descriptor -- if the
    /// chain at that descriptor completes, we know which chain token to
    /// resolve.
    next_token: u32,
    pending_tokens: [Option<u32>; N],
}

const MAX_CHAIN: usize = 8;

impl<const N: usize> Virtq<N> {
    pub fn new(
        size: u16,
        queue_index: u16,
        desc: *mut VirtqDesc,
        avail: *mut VirtqAvail<N>,
        used: *mut VirtqUsed<N>,
    ) -> Self {
        Self {
            size,
            queue_index,
            desc: NonNull::new(desc).unwrap(),
            avail: NonNull::new(avail).unwrap(),
            used: NonNull::new(used).unwrap(),
            notify_addr: core::ptr::null_mut(),
            free_list: FreeList::new(desc, size as usize),
            last_used_idx: DescIndex(0),
            next_token: 0,
            pending_tokens: [None; N],
        }
    }

    pub fn set_notify_addr(&mut self, notify_addr: *mut u16) {
        self.notify_addr = notify_addr;
    }

    pub fn set_avail_flags(&mut self, flags: u16) {
        unsafe {
            let avail = self.avail.as_mut();
            core::ptr::write_volatile(&mut avail.flags as *mut u16, flags);
        }
    }

    pub fn try_submit(&mut self, chain: &[ChainElement]) -> Result<ChainToken, QueueError> {
        let total = chain.len();
        if self.free_list.free_count() < total {
            return Err(QueueError::NotEnoughDescriptors);
        }

        let mut idx = [DescIndex(0); MAX_CHAIN];
        for i in 0..total {
            idx[i] = self
                .free_list
                .try_alloc()
                .ok_or(QueueError::NotEnoughDescriptors)?;
        }
        let head_index = idx[0];

        for i in 0..total {
            let is_last = i == total - 1;
            let flags = if is_last { 0 } else { 1 }; // VIRTQ_DESC_F_NEXT
            let next = if is_last { DescIndex(0) } else { idx[i + 1] };
            let desc = match chain[i] {
                ChainElement::Read { paddr, len } => VirtqDesc {
                    addr: paddr as u64,
                    len,
                    flags,
                    next,
                },
                ChainElement::Write { paddr, len } => VirtqDesc {
                    addr: paddr as u64,
                    len,
                    flags: flags | 2, // VIRTQ_DESC_F_WRITE
                    next,
                },
            };

            unsafe {
                let d = self.desc.add(*idx[i] as usize);
                core::ptr::write_volatile(d.as_ptr(), desc);
            }
        }

        // now that the descriptor chain is set up, create an entry in the avail
        // queue and notify the device
        let avail = unsafe { self.avail.as_mut() };
        let idx = avail.idx;
        avail.ring[(*idx % self.size) as usize] = head_index;
        avail.idx = avail.idx.inc();

        // allocate a new token ID, create a token, associate it with the head
        // of the chain, and return the token so it can be used by the caller
        let token_id = self.next_token;
        self.next_token = self.next_token.wrapping_add(1);

        let token = ChainToken {
            id: token_id,
            head_desc: head_index,
        };
        self.pending_tokens[*head_index as usize] = Some(token_id);

        Ok(token)
    }

    /// Check the used queue for new entries
    /// If the device / host updated any descriptors, it would bump the idx field
    pub fn check_used(&mut self) -> Option<Completion> {
        unsafe {
            let idx = self.used.as_ref().idx;
            if self.last_used_idx == idx {
                return None;
            }
            mem_barrier(); // don't read ring before we've read idx
            let elem = self.used.as_ref().ring[(*self.last_used_idx % self.size) as usize];
            let head_idx = core::ptr::read_volatile(&elem.id as *const u32) as u16;
            let written_len = core::ptr::read_volatile(&elem.len as *const u32);
            self.last_used_idx = self.last_used_idx.inc();

            let head_desc = DescIndex(head_idx);
            self.free_chain(head_desc);

            let pending_token = self.pending_tokens[head_idx as usize].take()?;

            Some(Completion {
                token: ChainToken {
                    id: pending_token,
                    head_desc,
                },
                written_len,
            })
        }
    }

    pub fn notify(&self) -> bool {
        if !self.notify_addr.is_null() {
            // ring the doorbell register
            unsafe {
                core::ptr::write_volatile(self.notify_addr, self.queue_index);
            }
            true
        } else {
            false
        }
    }

    pub fn free_chain(&mut self, head_idx: DescIndex) {
        let mut idx = head_idx;
        loop {
            let desc = unsafe { self.desc.add(*idx as usize).as_ref() };
            let next_idx = desc.next;
            self.free_list.free_desc(idx);
            if *next_idx == 0 {
                break;
            }
            idx = next_idx;
        }
    }
}

#[derive(Debug)]
pub enum QueueError {
    NotEnoughDescriptors,
}

fn mem_barrier() {
    core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
}
