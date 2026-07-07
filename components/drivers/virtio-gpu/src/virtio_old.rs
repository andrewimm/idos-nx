use idos_api::syscall::memory::map_dma_memory;

use crate::pci::MmioRegion;

pub struct MmioRegionConfig {
    pub bar: u8,
    pub offset: u32,
    pub length: u32,
}

impl MmioRegionConfig {
    pub fn map_to_region(&self, bars: &[u32; 6]) -> Option<MmioRegion> {
        let bar_value = bars.get(self.bar as usize)?;
        if *bar_value == 0 || *bar_value == 0xffffffff {
            return None;
        }
        let base_address = if bar_value & 1 == 1 {
            // I/O space
            //bar_value & 0xfffffffc
            return None;
        } else {
            // Memory space
            bar_value & 0xfffffff0
        };

        let region = MmioRegion::new(base_address + self.offset, self.length);
        Some(region)
    }
}

pub struct VirtioConfigBuilder {
    pub common_config: Option<MmioRegionConfig>,
    pub notify_config: Option<MmioRegionConfig>,
    pub notify_off_multiplier: u32,
    pub isr_config: Option<MmioRegionConfig>,
    pub device_config: Option<MmioRegionConfig>,
}

impl VirtioConfigBuilder {
    pub fn new() -> Self {
        Self {
            common_config: None,
            notify_config: None,
            notify_off_multiplier: 0,
            isr_config: None,
            device_config: None,
        }
    }
}

pub struct VirtioConfig {
    pub common_config: MmioRegion,
    pub notify_config: MmioRegion,
    pub notify_off_multiplier: u32,
    pub isr_config: MmioRegion,
    pub device_config: MmioRegion,
}

impl VirtioConfig {
    pub fn from_builder(builder: VirtioConfigBuilder, bars: &[u32; 6]) -> Option<Self> {
        Some(Self {
            common_config: builder.common_config.and_then(|c| c.map_to_region(bars))?,
            notify_config: builder.notify_config.and_then(|c| c.map_to_region(bars))?,
            notify_off_multiplier: builder.notify_off_multiplier,
            isr_config: builder.isr_config.and_then(|c| c.map_to_region(bars))?,
            device_config: builder.device_config.and_then(|c| c.map_to_region(bars))?,
        })
    }
}

/// Common config exists in BAR0 and is used to configure the device and its
/// queues. This is generic to all virtio devices.
#[repr(C)]
pub struct VirtioPciCommonConfig {
    pub device_feature_select: u32, // RW - Which 32-bit window of features to access
    pub device_feature: u32, // RO - Device's features (32 bits per window, selected by device_feature_select)
    pub driver_feature_select: u32, // RW - Which 32-bit window of features to access
    pub driver_feature: u32, // RW - Driver's features (32 bits per window, selected by driver_feature_select)
    pub msix_config: u16,    // RW - Config vector for MSI-X, if enabled
    pub num_queues: u16,     // RO - Number of virtual queues
    pub device_status: u8,   // RW - Device status register
    pub config_generation: u8, // RO - Config generation counter
    // per-queue window:
    pub queue_select: u16, // RW - Selects which queue to configure (0-based)
    pub queue_size: u16, // RW - Number of entries in the selected queue (0 if the queue is unavailable)
    pub queue_msix_vector: u16, // RW - Config vector for MSI-X, if enabled
    pub queue_enable: u16, // RW - Enable the selected queue (0=disabled, 1=enabled)
    pub queue_notify_off: u16, // RO - Offset for the queue's notification structure, in multiples of notify_off_multiplier
    pub queue_desc: u64,       // RW - Physical address of the descriptor table
    pub queue_driver: u64,     // RW - Physical address of the driver area
    pub queue_device: u64,     // RW - Physical address of the device area
}

impl VirtioPciCommonConfig {
    pub const STATUS_ACKNOWLEDGE: u8 = 1;
    pub const STATUS_DRIVER: u8 = 2;
    pub const STATUS_DRIVER_OK: u8 = 4;
    pub const STATUS_FEATURES_OK: u8 = 8;

    /// The virtio handshake requires a series of bit-writes to the status
    /// register. This volatile write method ensures that the compiler does not
    /// optimize and merge the writes.
    pub fn set_status(&mut self, status: u8) {
        let status_ptr = &mut self.device_status as *mut u8;
        unsafe {
            core::ptr::write_volatile(status_ptr, status);
        }
    }

    pub fn get_status(&self) -> u8 {
        let status_ptr = &self.device_status as *const u8;
        unsafe { core::ptr::read_volatile(status_ptr) }
    }

    pub fn read_features(&mut self, page: u32) -> u32 {
        let feature_select_ptr = &mut self.device_feature_select as *mut u32;
        let device_feature_ptr = &self.device_feature as *const u32;
        unsafe {
            core::ptr::write_volatile(feature_select_ptr, page);
            core::ptr::read_volatile(device_feature_ptr)
        }
    }

    pub fn set_queue(&mut self, queue: u16) {
        let queue_select_ptr = &mut self.queue_select as *mut u16;
        unsafe {
            core::ptr::write_volatile(queue_select_ptr, queue);
        }
    }

    pub fn read_queue_size(&mut self) -> u16 {
        let queue_size_ptr = &self.queue_size as *const u16;
        unsafe { core::ptr::read_volatile(queue_size_ptr) }
    }

    pub fn write_queue_size(&mut self, size: u16) {
        let queue_size_ptr = &mut self.queue_size as *mut u16;
        unsafe {
            core::ptr::write_volatile(queue_size_ptr, size);
        }
    }

    pub fn enable_queue(&mut self) {
        let queue_enable_ptr = &mut self.queue_enable as *mut u16;
        unsafe {
            core::ptr::write_volatile(queue_enable_ptr, 1);
        }
    }

    pub fn handshake(&mut self, requested_features: &[u32]) -> Virtq {
        // Clear the status register
        self.set_status(0);
        // Acknowledge the device
        self.set_status(Self::STATUS_ACKNOWLEDGE);
        // Tell the device that we are a driver
        self.set_status(Self::STATUS_ACKNOWLEDGE | Self::STATUS_DRIVER);
        // Read device features, negotiate the supported ones, and write them back
        for (page, &requested) in requested_features.iter().enumerate() {
            let driver_feature_select_ptr = &mut self.driver_feature_select as *mut u32;
            let driver_feature_ptr = &mut self.driver_feature as *mut u32;
            unsafe {
                core::ptr::write_volatile(driver_feature_select_ptr, page as u32);
                core::ptr::write_volatile(driver_feature_ptr, requested);
            }
        }
        // Add the FEATURES_OK bit
        self.set_status(Self::STATUS_ACKNOWLEDGE | Self::STATUS_DRIVER | Self::STATUS_FEATURES_OK);
        // Read status back and check that the features bit is still set. If the
        // device cleared it, it didn't like the selection. We cannot proceed.
        let status = self.get_status();
        if status & Self::STATUS_FEATURES_OK == 0 {
            panic!("Device did not accept features");
        }
        // Set up queues
        self.set_queue(0);
        let max = self.read_queue_size();
        let queue_size = max.min(QSIZE as u16);

        // allocate space for the queues
        // The avail queue will always be 16-bit aligned (required), and as long
        // as the queue size is a power of 2, greater than 1, the used queue
        // will be 32-bit aligned.
        let min_alloc_size = (queue_size as usize) * core::mem::size_of::<VirtqDesc>()
            + (4 + queue_size as usize * core::mem::size_of::<u16>())
            + (4 + queue_size as usize * core::mem::size_of::<VirtqUsedElement>());
        let alloc_size = (min_alloc_size + 0xfff) & !0xfff; // round up to page size
        let (queue_area_vaddr, queue_area_paddr) = map_dma_memory(alloc_size as u32).unwrap();
        let avail_offset = (queue_size as u32) * core::mem::size_of::<VirtqDesc>() as u32;
        let used_offset =
            avail_offset + 4 + (queue_size as u32) * core::mem::size_of::<u16>() as u32;

        let avail_paddr = queue_area_paddr + avail_offset;
        let avail_vaddr = queue_area_vaddr + avail_offset;
        let used_paddr = queue_area_paddr + used_offset;
        let used_vaddr = queue_area_vaddr + used_offset;
        // Tell the device where to find the queues
        self.write_queue_size(queue_size);
        write_u64_volatile(
            &mut self.queue_desc as *mut u64 as *mut u32,
            queue_area_paddr,
        );
        write_u64_volatile(&mut self.queue_driver as *mut u64 as *mut u32, avail_paddr);
        write_u64_volatile(&mut self.queue_device as *mut u64 as *mut u32, used_paddr);
        // enable the queue
        self.enable_queue();

        unsafe {
            let avail = &mut (*(avail_vaddr as *mut VirtqAvail));
            avail.flags = 1;
        }

        // Tell the device that we are ready with DRIVER_OK
        self.set_status(
            Self::STATUS_ACKNOWLEDGE
                | Self::STATUS_DRIVER
                | Self::STATUS_FEATURES_OK
                | Self::STATUS_DRIVER_OK,
        );

        Virtq::new(
            queue_size,
            0, // 0 = controlq, 1 = cursorq
            queue_area_vaddr as *mut VirtqDesc,
            avail_vaddr as *mut VirtqAvail,
            used_vaddr as *mut VirtqUsed,
        )
    }
}

/// Write a 32-bit value to a 64-bit field, filling the upper 32 bits with zeroes
fn write_u64_volatile(ptr: *mut u32, value: u32) {
    unsafe {
        core::ptr::write_volatile(ptr, value);
        core::ptr::write_volatile(ptr.add(1), 0);
    }
}

pub const QSIZE: usize = 16;

#[repr(C)]
pub struct VirtqDesc {
    pub addr: u64,  // Physical address of the buffer
    pub len: u32,   // Length of the buffer
    pub flags: u16, // 1 = NEXT, 2 = WRITE, 4 = INDIRECT
    pub next: u16,  // Index of the next descriptor, if NEXT flag set
}

/// Available ring, tells device which chains are ready
#[repr(C)]
struct VirtqAvail {
    pub flags: u16,         // typically 0, 1 = NO_INTERRUPT
    pub idx: u16,           // increments each time a chain is published
    pub ring: [u16; QSIZE], // ring[idx % QSIZE] is the index of the head descriptor
}

#[repr(C)]
pub struct VirtqUsedElement {
    pub id: u32,  // Index of the head descriptor of the chain
    pub len: u32, // Byte length of the chain written to by the device
}

/// Used ring, tells driver which chains have been used
#[repr(C)]
struct VirtqUsed {
    pub flags: u16,
    pub idx: u16,
    pub ring: [VirtqUsedElement; QSIZE],
}

/// Maintains a convenient wrapper around the descriptors, including allocation
/// from the free list
pub struct Virtq {
    size: u16,
    queue_index: u16,

    desc: *mut VirtqDesc,
    avail: *mut VirtqAvail,
    used: *mut VirtqUsed,

    notify_addr: *mut u16,

    free_list_head: u16,
    free_count: u16,
    last_used_idx: u16,
}

impl Virtq {
    const MAX_CHAIN: usize = 8;

    pub fn new(
        size: u16,
        queue_index: u16,
        desc: *mut VirtqDesc,
        avail: *mut VirtqAvail,
        used: *mut VirtqUsed,
    ) -> Self {
        let mut vq = Self {
            size,
            queue_index,
            desc,
            avail,
            used,
            notify_addr: core::ptr::null_mut(),
            free_list_head: 0,
            free_count: size,
            last_used_idx: 0,
        };
        vq.init_free_list();

        vq
    }

    pub fn set_notify_addr(&mut self, notify_addr: *mut u16) {
        self.notify_addr = notify_addr;
    }

    pub fn init_free_list(&mut self) {
        unsafe {
            for i in 0..self.size {
                (*self.desc.add(i as usize)).next = (i + 1) % self.size;
            }
        }
        self.free_list_head = 0;
        self.free_count = self.size;
    }

    pub fn alloc_desc(&mut self) -> Option<u16> {
        if self.free_count == 0 {
            return None;
        }
        let index = self.free_list_head;
        unsafe {
            self.free_list_head = (*self.desc.add(index as usize)).next;
        }
        self.free_count -= 1;
        Some(index)
    }

    pub fn free_desc(&mut self, index: u16) {
        unsafe {
            (*self.desc.add(index as usize)).next = self.free_list_head;
        }
        self.free_list_head = index;
        self.free_count += 1;
    }

    /// Build and publish a descriptor chain: first a series of reads, and then
    /// a series of writes. Returns the head index of the chain, or None if it
    /// was unable to allocate enough descriptors.
    pub fn submit_chain(&mut self, reads: &[VirtqSegment], writes: &[VirtqSegment]) -> Option<u16> {
        let total = reads.len() + writes.len();
        if total == 0 || total > self.free_count as usize {
            return None;
        }

        let mut idx = [0u16; Self::MAX_CHAIN];
        for i in 0..total {
            idx[i] = self.alloc_desc()?;
        }
        let head_index = idx[0];

        for i in 0..total {
            let seg = if i < reads.len() {
                reads[i]
            } else {
                writes[i - reads.len()]
            };
            let is_write = i >= reads.len();
            let is_last = i == total - 1;

            let mut flags = 0u16;
            if is_write {
                flags |= 2;
            }
            if !is_last {
                flags |= 1;
            }

            unsafe {
                let d = self.desc.add(idx[i] as usize);
                (*d).addr = seg.paddr as u64;
                (*d).len = seg.len;
                (*d).flags = flags;
                (*d).next = if is_last { 0 } else { idx[i + 1] };
            }
        }

        /*

        let head_index = self.alloc_desc()?;
        let mut current_index = head_index;

        for (i, segment) in reads.iter().enumerate() {
            unsafe {
                (*self.desc.add(current_index as usize)).addr = segment.paddr as u64;
                (*self.desc.add(current_index as usize)).len = segment.len;
                // if this is not the last segment, set the next index / flag
                if i < reads.len() - 1 || !writes.is_empty() {
                    let next_index = self.alloc_desc()?;
                    (*self.desc.add(current_index as usize)).next = next_index;
                    (*self.desc.add(current_index as usize)).flags = 1; // NEXT
                    current_index = next_index;
                } else {
                    (*self.desc.add(current_index as usize)).flags = 0; // ensure NEXT and WRITE are cleared
                }
            }
        }

        for (i, segment) in writes.iter().enumerate() {
            unsafe {
                (*self.desc.add(current_index as usize)).addr = segment.paddr as u64;
                (*self.desc.add(current_index as usize)).len = segment.len;
                if i < writes.len() - 1 {
                    let next_index = self.alloc_desc()?;
                    (*self.desc.add(current_index as usize)).next = next_index;
                    (*self.desc.add(current_index as usize)).flags = 1 | 2; // NEXT | WRITE
                    current_index = next_index;
                } else {
                    (*self.desc.add(current_index as usize)).flags = 2; // Clear NEXT, set WRITE
                }
            }
        }
        */

        unsafe {
            let avail = &mut (*self.avail);
            let idx = avail.idx;
            avail.ring[(idx % self.size) as usize] = head_index;
            avail.idx = avail.idx.wrapping_add(1);

            //let avail_idx_ptr = &mut (*self.avail).idx as *mut u16;
            //let ring_ptr = &mut (*self.avail).ring as *mut u16;
            //let idx = core::ptr::read_volatile(avail_idx_ptr);
            //core::ptr::write_volatile(ring_ptr.add((idx % self.size) as usize), head_index);
            //core::ptr::write_volatile(avail_idx_ptr, idx.wrapping_add(1));

            mem_barrier();
            if !self.notify_addr.is_null() {
                // ring the doorbell register
                core::ptr::write_volatile(self.notify_addr, self.queue_index);
            }
        }

        Some(head_index)
    }

    /// Check for used elements in the used ring. Returns Some((id, len)) if a
    /// new used element is found, or None if there are no new used elements.
    pub fn check_for_used(&mut self) -> Option<(u16, u32)> {
        unsafe {
            let idx = core::ptr::read_volatile(&(*self.used).idx as *const u16);
            if self.last_used_idx == idx {
                return None;
            }
            mem_barrier(); // don't read ring before we've read idx
            let elem = &(*self.used).ring[(self.last_used_idx % self.size) as usize];
            let id = core::ptr::read_volatile(&elem.id as *const u32);
            let len = core::ptr::read_volatile(&elem.len as *const u32);
            self.last_used_idx = self.last_used_idx.wrapping_add(1);
            Some((id as u16, len))
        }
    }

    pub fn free_chain(&mut self, head_index: u16) {
        let mut current_index = head_index;
        loop {
            unsafe {
                let next_index = (*self.desc.add(current_index as usize)).next;
                self.free_desc(current_index);
                if (*self.desc.add(current_index as usize)).flags & 1 == 0 {
                    break; // no NEXT flag, end of chain
                }
                current_index = next_index;
            }
        }
    }
}

fn mem_barrier() {
    core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
}

#[derive(Copy, Clone)]
struct VirtqSegment {
    pub paddr: u32,
    pub len: u32,
}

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

/// Implementation of virtio_gpu_ctrl_hdr
#[repr(C)]
pub struct CtrlHdr {
    pub cmd_type: u32, // command for requests, response for replies
    pub flags: u32,    // 1 = FENCE, 2 = INFO_RING_IDX
    pub fence_id: u64, // Fence ID when FENCE flag is set. Device MUST send the
    // response only after command processing is complete
    pub ctx_id: u32,   // Rendering context, for 3d mode
    pub ring_idx: u8, // Index of the command in the command ring buffer. Only valid if INFO_RING_IDX is set
    _padding: [u8; 3], // padding to make the struct 32 bytes
}

impl CtrlHdr {
    pub fn of_type(cmd_type: u32) -> Self {
        Self {
            cmd_type,
            flags: 0,
            fence_id: 0,
            ctx_id: 0,
            ring_idx: 0,
            _padding: [0, 0, 0],
        }
    }
}

pub const CTRL_TYPE_GET_DISPLAY_INFO: u32 = 0x0100;
pub const CTRL_TYPE_RESOURCE_CREATE_2D: u32 = 0x0101;
pub const CTRL_TYPE_RESOURCE_UNREF: u32 = 0x0102;
pub const CTRL_TYPE_SET_SCANOUT: u32 = 0x0103;
pub const CTRL_TYPE_RESOURCE_FLUSH: u32 = 0x0104;
pub const CTRL_TYPE_TRANSFER_TO_HOST_2D: u32 = 0x0105;
pub const CTRL_TYPE_ATTACH_BACKING: u32 = 0x0106;

pub const RESPONSE_OK_NODATA: u32 = 0x1100;
pub const RESPONSE_OK_DISPLAY_INFO: u32 = 0x1101;

pub const FORMAT_BGRA8888: u32 = 1;

unsafe fn send_command_no_data(
    arena: &mut VirtioArena,
    virtq: &mut Virtq,
    isr_ptr: *const u8,
    req_paddr: u32,
    req_len: u32,
) -> Result<(), ()> {
    let (res_ptr, res_paddr) = unsafe { arena.alloc_type::<CtrlHdr>() };
    let reads = [VirtqSegment {
        paddr: req_paddr,
        len: req_len,
    }];
    let writes = [VirtqSegment {
        paddr: res_paddr,
        len: size_of::<CtrlHdr>() as u32,
    }];
    let head_index = virtq.submit_chain(&reads, &writes).ok_or(())?;
    loop {
        let isr = unsafe { core::ptr::read_volatile(isr_ptr) };
        if let Some((used_id, _len)) = virtq.check_for_used() {
            if used_id == head_index {
                break;
            }
        }
    }
    virtq.free_chain(head_index);
    if (*res_ptr).cmd_type != RESPONSE_OK_NODATA {
        return Err(());
    }
    Ok(())
}

#[derive(Copy, Clone)]
#[repr(C)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Copy, Clone)]
#[repr(C)]
pub struct DisplayOne {
    pub rect: Rect,
    pub enabled: u32,
    pub flags: u32,
}

#[repr(C)]
pub struct DisplayInfoResponse {
    pub hdr: CtrlHdr,
    pub pmodes: [DisplayOne; 16], // max 16 displays
}

pub unsafe fn get_display_info(
    arena: &mut VirtioArena,
    virtq: &mut Virtq,
    isr_ptr: *const u8,
) -> Result<[DisplayOne; 16], ()> {
    arena.reset();

    let (hdr_ptr, hdr_paddr) = arena.alloc_type::<CtrlHdr>();
    core::ptr::write(hdr_ptr, CtrlHdr::of_type(CTRL_TYPE_GET_DISPLAY_INFO));

    let (resp_ptr, resp_paddr) = arena.alloc_type::<DisplayInfoResponse>();

    let reads = [VirtqSegment {
        paddr: hdr_paddr,
        len: core::mem::size_of::<CtrlHdr>() as u32,
    }];
    let writes = [VirtqSegment {
        paddr: resp_paddr,
        len: core::mem::size_of::<DisplayInfoResponse>() as u32,
    }];

    let head_index = virtq.submit_chain(&reads, &writes).ok_or(())?;

    // Wait for the response
    loop {
        let isr = core::ptr::read_volatile(isr_ptr);
        if let Some((used_id, _len)) = virtq.check_for_used() {
            if used_id == head_index {
                break;
            }
        }
    }

    virtq.free_chain(head_index);

    let response = core::ptr::read(resp_ptr);
    if response.hdr.cmd_type != RESPONSE_OK_DISPLAY_INFO {
        return Err(());
    }
    Ok(response.pmodes)
}

#[repr(C)]
pub struct ResourceCreate2d {
    hdr: CtrlHdr,
    resource_id: u32,
    format: u32,
    width: u32,
    height: u32,
}

pub unsafe fn resource_create_2d(
    arena: &mut VirtioArena,
    virtq: &mut Virtq,
    isr_ptr: *const u8,
    resource_id: u32,
    width: u32,
    height: u32,
) -> Result<(), ()> {
    arena.reset();

    let (req_ptr, req_paddr) = arena.alloc_type::<ResourceCreate2d>();
    core::ptr::write(
        req_ptr,
        ResourceCreate2d {
            hdr: CtrlHdr::of_type(CTRL_TYPE_RESOURCE_CREATE_2D),
            resource_id,
            format: FORMAT_BGRA8888,
            width,
            height,
        },
    );

    send_command_no_data(
        arena,
        virtq,
        isr_ptr,
        req_paddr,
        core::mem::size_of::<ResourceCreate2d>() as u32,
    )
}

/// This header struct is followed by `num_entries` MemEntry structs
#[repr(C)]
pub struct AttachBacking {
    hdr: CtrlHdr,
    resource_id: u32,
    num_entries: u32,
}

#[repr(C)]
pub struct MemEntry {
    paddr: u64,
    length: u32,
    padding: u32,
}

pub unsafe fn attach_backing(
    arena: &mut VirtioArena,
    virtq: &mut Virtq,
    isr_ptr: *const u8,
    resource_id: u32,
    fb_paddr: u32,
    fb_len: u32,
) -> Result<(), ()> {
    arena.reset();

    // attach has a two-descriptor read chain, one-descriptor write
    let (attach_ptr, attach_paddr) = arena.alloc_type::<AttachBacking>();
    core::ptr::write(
        attach_ptr,
        AttachBacking {
            hdr: CtrlHdr::of_type(CTRL_TYPE_ATTACH_BACKING),
            resource_id,
            num_entries: 1,
        },
    );

    let (entry_ptr, entry_paddr) = arena.alloc_type::<MemEntry>();
    core::ptr::write(
        entry_ptr,
        MemEntry {
            paddr: fb_paddr as u64,
            length: fb_len,
            padding: 0,
        },
    );
    let (res_ptr, res_paddr) = arena.alloc_type::<CtrlHdr>();
    let reads = [
        VirtqSegment {
            paddr: attach_paddr,
            len: core::mem::size_of::<AttachBacking>() as u32,
        },
        VirtqSegment {
            paddr: entry_paddr,
            len: core::mem::size_of::<MemEntry>() as u32,
        },
    ];
    let writes = [VirtqSegment {
        paddr: res_paddr,
        len: core::mem::size_of::<CtrlHdr>() as u32,
    }];

    let head_index = virtq.submit_chain(&reads, &writes).ok_or(())?;
    loop {
        let isr = core::ptr::read_volatile(isr_ptr);
        if let Some((used_id, _len)) = virtq.check_for_used() {
            if used_id == head_index {
                break;
            }
        }
    }

    virtq.free_chain(head_index);
    if (*res_ptr).cmd_type != RESPONSE_OK_NODATA {
        return Err(());
    }
    Ok(())
}

#[repr(C)]
pub struct SetScanout {
    hdr: CtrlHdr,
    rect: Rect, // the region this resource covers
    scanout_id: u32,
    resource_id: u32,
}

pub unsafe fn set_scanout(
    arena: &mut VirtioArena,
    virtq: &mut Virtq,
    isr_ptr: *const u8,
    resource_id: u32,
    scanout_id: u32,
    width: u32,
    height: u32,
) -> Result<(), ()> {
    arena.reset();

    let (req_ptr, req_paddr) = arena.alloc_type::<SetScanout>();
    core::ptr::write(
        req_ptr,
        SetScanout {
            hdr: CtrlHdr::of_type(CTRL_TYPE_SET_SCANOUT),
            rect: Rect {
                x: 0,
                y: 0,
                width,
                height,
            },
            resource_id,
            scanout_id,
        },
    );

    send_command_no_data(
        arena,
        virtq,
        isr_ptr,
        req_paddr,
        core::mem::size_of::<SetScanout>() as u32,
    )
}

#[repr(C)]
pub struct TransferToHost2d {
    hdr: CtrlHdr,
    rect: Rect,  // region to push to the host
    offset: u64, // byte offset into the resource where the `rect` starts
    resource_id: u32,
    padding: u32,
}

pub unsafe fn transfer_to_host_2d(
    arena: &mut VirtioArena,
    virtq: &mut Virtq,
    isr_ptr: *const u8,
    resource_id: u32,
    width: u32,
    height: u32,
) -> Result<(), ()> {
    arena.reset();

    let (req_ptr, req_paddr) = arena.alloc_type::<TransferToHost2d>();
    core::ptr::write(
        req_ptr,
        TransferToHost2d {
            hdr: CtrlHdr::of_type(CTRL_TYPE_TRANSFER_TO_HOST_2D),
            rect: Rect {
                x: 0,
                y: 0,
                width,
                height,
            },
            offset: 0,
            resource_id,
            padding: 0,
        },
    );

    send_command_no_data(
        arena,
        virtq,
        isr_ptr,
        req_paddr,
        core::mem::size_of::<TransferToHost2d>() as u32,
    )
}

#[repr(C)]
pub struct ResourceFlush {
    hdr: CtrlHdr,
    rect: Rect, // region to display
    resource_id: u32,
    padding: u32,
}

pub unsafe fn resource_flush(
    arena: &mut VirtioArena,
    virtq: &mut Virtq,
    isr_ptr: *const u8,
    resource_id: u32,
    width: u32,
    height: u32,
) -> Result<(), ()> {
    arena.reset();

    let (req_ptr, req_paddr) = arena.alloc_type::<ResourceFlush>();
    core::ptr::write(
        req_ptr,
        ResourceFlush {
            hdr: CtrlHdr::of_type(CTRL_TYPE_RESOURCE_FLUSH),
            rect: Rect {
                x: 0,
                y: 0,
                width,
                height,
            },
            resource_id,
            padding: 0,
        },
    );

    send_command_no_data(
        arena,
        virtq,
        isr_ptr,
        req_paddr,
        core::mem::size_of::<ResourceFlush>() as u32,
    )
}
