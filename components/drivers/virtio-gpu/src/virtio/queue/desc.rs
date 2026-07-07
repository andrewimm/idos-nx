#[derive(Copy, Clone, PartialEq, Eq)]
#[repr(transparent)]
pub struct DescIndex(pub u16);

impl DescIndex {
    pub fn inc(self) -> Self {
        Self(self.0.wrapping_add(1))
    }
}

impl core::ops::Deref for DescIndex {
    type Target = u16;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// Descriptor is stored in a ringbuffer and chained together like a linked list
/// These are used for sending commands or response destinations to the device.
#[repr(C)]
pub struct VirtqDesc {
    pub addr: u64,       // Physical address of the buffer
    pub len: u32,        // Length of the buffer
    pub flags: u16,      // 1 = NEXT, 2 = WRITE, 4 = INDIRECT
    pub next: DescIndex, // Index of the next descriptor, if NEXT flag set
}

impl VirtqDesc {}

/// Avail ring sends descriptors to the device.
/// The driver is responsible for incrementing idx, which points to the next
/// unused descriptor.
#[repr(C)]
pub struct VirtqAvail<const N: usize> {
    pub flags: u16,
    pub idx: DescIndex,
    pub ring: [DescIndex; N],
}

/// Used ring allows data to be written back by the device / host
/// The device is responsible for incrementing idx: if it's greater than the
/// driver's internal tracking, it means there are responses to read.
#[repr(C)]
pub struct VirtqUsed<const N: usize> {
    pub flags: u16,
    pub idx: DescIndex,
    pub ring: [VirtqUsedElement; N],
}

#[derive(Copy, Clone)]
#[repr(C)]
pub struct VirtqUsedElement {
    /// Index of the start of the descriptor chain
    pub id: u32,
    /// Length of the descriptor chain
    pub len: u32,
}

/// In order to track which descriptors are not in use, we use their `.next`
/// fields to maintain a free list. By tracking the head of the list, we can
/// easily allocate or free descriptors as needed.
pub struct FreeList {
    size: usize,
    head: Option<DescIndex>,
    desc_ptr: *mut VirtqDesc,
    free_count: usize,
}

impl FreeList {
    /// create a new FreeList, mutating the desc pointers in place to form a
    /// linked list of free descriptors
    pub fn new(desc_ptr: *mut VirtqDesc, size: usize) -> Self {
        unsafe {
            for i in 0..size {
                (*desc_ptr.add(i)).next = DescIndex(((i + 1) % size) as u16);
            }
        }

        Self {
            size,
            head: Some(DescIndex(0)),
            desc_ptr,
            free_count: size,
        }
    }

    pub fn free_count(&self) -> usize {
        self.free_count
    }

    pub fn try_alloc(&mut self) -> Option<DescIndex> {
        let Some(idx) = self.head else {
            return None;
        };
        self.free_count = self.free_count.saturating_sub(1);
        self.head = if self.free_count > 0 {
            unsafe { Some((*self.desc_ptr.add(*idx as usize)).next) }
        } else {
            None
        };

        Some(idx)
    }

    pub fn free_desc(&mut self, idx: DescIndex) {
        let next: DescIndex = match self.head {
            Some(i) => i,
            None => idx,
        };
        unsafe {
            (*self.desc_ptr.add(*idx as usize)).next = next;
        }
        self.head = Some(idx);
        self.free_count += 1;
    }
}
