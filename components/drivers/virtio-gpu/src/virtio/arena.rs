use idos_api::syscall::memory::map_dma_memory;

/// A DMA-contiguous region split into virtio request/response buffers.
/// It's implemented as a bump allocator, and is reset between independent
/// command groups.
/// It ensures proper alignment and size for each of the packets.
pub struct VirtioArena {
    vaddr: *mut u8,
    paddr: u32,
    size: u32,
    bump_cursor: u32,
}

impl VirtioArena {
    pub fn new(size: u32) -> Self {
        let (vaddr, paddr) = map_dma_memory(size).unwrap();
        Self {
            vaddr: vaddr as *mut u8,
            paddr,
            size,
            bump_cursor: 0,
        }
    }

    /// Allocate `size` bytes, aligned to `align` bytes, from the arena. Returns a tuple of (virtual pointer, physical address).
    pub unsafe fn alloc(&mut self, size: u32, align: u32) -> (*mut u8, u32) {
        let align_mask = align - 1;
        let aligned_cursor = (self.bump_cursor + align_mask) & !align_mask;
        if aligned_cursor + size > self.size {
            panic!("VirtioArena out of memory");
        }
        let vaddr = self.vaddr.add(aligned_cursor as usize);
        let paddr = self.paddr + aligned_cursor;
        // zero out the allocated memory
        core::ptr::write_bytes(vaddr, 0, size as usize);
        self.bump_cursor = aligned_cursor + size;
        (vaddr, paddr)
    }

    /// Helper for allocating a specific type T
    pub unsafe fn alloc_type<T>(&mut self) -> (*mut T, u32) {
        let size = core::mem::size_of::<T>() as u32;
        // virtio needs alignment >= 4
        let align = core::mem::align_of::<T>().max(4) as u32;
        let (vaddr, paddr) = self.alloc(size, align);
        (vaddr as *mut T, paddr)
    }

    pub fn reset(&mut self) {
        self.bump_cursor = 0;
    }
}
