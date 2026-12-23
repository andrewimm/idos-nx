use idos_api::io::driver::DriverMappingToken;
use idos_api::io::error::IoResult;
use spin::Mutex;

use super::id::TaskID;
use super::map::get_task;
use super::memory::{get_file_backed_page, track_file_backed_page, MemMappedRegion, MemoryBacking};
use super::switching::{get_current_id, get_current_task};
use crate::io::filesystem::driver::DriverID;
use crate::io::filesystem::driver_page_in_file;
use crate::memory::address::{PhysicalAddress, VirtualAddress};
use crate::memory::physical::allocated_frame::AllocatedFrame;
use crate::memory::physical::{
    allocate_frame, allocate_frame_with_tracking, allocate_frames_with_tracking,
    maybe_add_frame_reference,
    release_tracked_frame,
};
use crate::memory::virt::invalidate_page;
use crate::memory::virt::page_entry::PageTableEntry;
use crate::memory::virt::page_table::PageTable;
use crate::memory::virt::scratch::UnmappedPage;

/// Protects kernel-space page directory entries (indices 0x300..0x3ff) which are
/// shared across all address spaces. Must be held when reading or modifying
/// kernel page table structure.
static KERNEL_PAGETABLE_LOCK: Mutex<()> = Mutex::new(());

/// PermissionFlags are used by kernel or user code to request the extra
/// permission bits applied to paged memory
#[derive(Copy, Clone)]
pub struct PermissionFlags(u8);

impl PermissionFlags {
    pub const USER_ACCESS: u8 = 1;
    pub const WRITE_ACCESS: u8 = 2;
    pub const NO_RECLAIM: u8 = 4;

    pub fn new(flags: u8) -> PermissionFlags {
        PermissionFlags(flags)
    }

    pub fn empty() -> PermissionFlags {
        PermissionFlags(0)
    }

    pub fn as_u8(&self) -> u8 {
        self.0
    }

    /// Check if the set of permission flags contains a specific flag.
    /// If more than one flag is passed, returns true if any of the flags are
    /// set.
    pub fn has_flag(&self, flag: u8) -> bool {
        self.0 & flag != 0
    }
}

/// Assuming a virtual address is not currently backed by a physical frame,
/// identify if it is part of the current task's memory map, and add an
/// appropriate frame to the current page table.
pub fn page_on_demand(address: VirtualAddress) -> Option<PhysicalAddress> {
    match resolve_page(address)? {
        Paged::Now(paddr) => Some(paddr),
        Paged::Later => {
            crate::task::actions::yield_coop();
            maybe_get_current_physical_address(address)
        }
    }
}

/// `page_on_demand` for kernel code touching the current task's memory.
/// Syscalls bring their arguments in from disk before they start (see
/// `ensure_paged`), so needing the disk here means a pointer was missed.
pub fn page_on_demand_in_kernel(address: VirtualAddress) -> Option<PhysicalAddress> {
    match resolve_page(address)? {
        Paged::Now(paddr) => Some(paddr),
        // Kernel tasks may still wait here, and only the kernel's own tests
        // have ones that map files
        #[cfg(test)]
        Paged::Later => {
            crate::task::actions::yield_coop();
            maybe_get_current_physical_address(address)
        }
        #[cfg(not(test))]
        Paged::Later => {
            crate::kprint!(
                "SEGFAULT: kernel needed {:?} from disk for {:?}\n",
                address,
                get_current_id()
            );
            crate::task::actions::lifecycle::terminate(0);
        }
    }
}

/// Make sure the kernel can use a range of the current task's memory without
/// waiting for a disk. Returns false if a page had to be requested from a
/// driver: the task is then marked as blocked, and the caller has to give up
/// and start over once it runs again. Only one page is requested at a time.
pub fn ensure_paged(start: VirtualAddress, length: u32) -> bool {
    if length == 0 {
        return true;
    }
    let last_page = start.as_u32().saturating_add(length - 1) & 0xfffff000;
    let mut page = start.as_u32() & 0xfffff000;
    loop {
        let address = VirtualAddress::new(page);
        if maybe_get_current_physical_address(address).is_none() {
            let file_backed = matches!(
                get_current_task()
                    .read()
                    .memory_mapping
                    .get_mapping_containing_address(&address)
                    .map(|region| &region.backed_by),
                Some(MemoryBacking::FileBacked { .. })
            );
            if file_backed {
                if let Some(Paged::Later) = resolve_page(address) {
                    return false;
                }
            }
        }
        if page == last_page {
            return true;
        }
        page += 0x1000;
    }
}

enum Paged {
    Now(PhysicalAddress),
    /// A driver has been asked for the page, and the current task is marked
    /// as blocked until it has been mapped
    Later,
}

fn resolve_page(address: VirtualAddress) -> Option<Paged> {
    let task_lock = get_current_task();

    let mem_mapping = task_lock
        .read()
        .memory_mapping
        .get_mapping_containing_address(&address)
        .cloned()?;

    // offset of the page within the mapping
    let page_offset = address.prev_page_barrier() - mem_mapping.address;
    // offset of the address within the page
    let local_offset = address.as_u32() & 0xfff;
    let flags = get_flags_for_region(&mem_mapping);

    let frame_start = match &mem_mapping.backed_by {
        MemoryBacking::IsaDma => {
            // DMA regions must be allocated as a contiguous block, so we
            // allocate the entire region at once
            let page_count = mem_mapping.page_count();
            let map_to = mem_mapping.address;
            let allocated_range =
                allocate_frames_with_tracking(page_count).expect("Failed to allocate DMA memory");
            let range_start = allocated_range.to_physical_address();

            for i in 0..page_count {
                let offset = i as u32 * 0x1000;
                current_pagedir_map_explicit(range_start + offset, map_to + offset, flags);
            }
            // The frame allocator hands out dirty frames, so zero the whole
            // block before the task sees it. The region is now mapped
            // contiguously and writable at map_to, so a single memset covers it.
            unsafe {
                core::ptr::write_bytes(map_to.as_u32() as *mut u8, 0, page_count * 0x1000);
            }
            range_start + page_offset
        }
        MemoryBacking::Direct(_paddr) => {
            panic!("Shoudn't need to page Direct on demand, it's paged at map time");
        }
        MemoryBacking::Reserved => return None,
        MemoryBacking::FreeMemory => {
            // Free memory regions can be allocated on demand as needed, so we
            // allocate a single page for the requested address
            let allocated_frame =
                allocate_frame_with_tracking().expect("Failed to allocate memory for page");
            // Zero the frame before mapping it. This is critical for BSS
            // sections and any anonymous memory that expects zero-initialized
            // pages.
            {
                let scratch = UnmappedPage::map(allocated_frame.peek_address());
                let page_ptr = scratch.virtual_address().as_u32() as *mut u8;
                unsafe {
                    core::ptr::write_bytes(page_ptr, 0, 0x1000);
                }
            }
            current_pagedir_map(allocated_frame, address.prev_page_barrier(), flags)
        }
        MemoryBacking::FileBacked {
            driver_id,
            mapping_token,
            offset_in_file,
            shared,
        } => {
            let total_offset = offset_in_file + page_offset;

            // Shared mappings reuse physical frames across tasks via the
            // tracker. Private mappings always get a fresh frame.
            if *shared {
                if let Some(paddr) = get_file_backed_page(*driver_id, *mapping_token, total_offset) {
                    super::LOGGER.log(format_args!("File-backed Mapping: re-use {:?}", paddr));
                    maybe_add_frame_reference(paddr);
                    current_pagedir_map(
                        AllocatedFrame::new(paddr),
                        address.prev_page_barrier(),
                        flags,
                    );
                    return Some(Paged::Now(paddr));
                }
            }

            let allocated_frame =
                allocate_frame_with_tracking().expect("Failed to allocate memory");
            let frame_paddr = allocated_frame.peek_address();
            let page = address.prev_page_barrier();
            let pending = PendingPageIn {
                task_id: get_current_id(),
                page,
                frame: frame_paddr,
                flags,
                shared_page: shared.then(|| (*driver_id, *mapping_token, total_offset)),
            };
            match driver_page_in_file(*driver_id, *mapping_token, total_offset, pending) {
                Some(Ok(_)) => {
                    if *shared {
                        track_file_backed_page(*driver_id, *mapping_token, total_offset, frame_paddr);
                    }
                    current_pagedir_map(allocated_frame, page, flags)
                }
                Some(Err(_)) => {
                    let _ = release_tracked_frame(allocated_frame);
                    return None;
                }
                None => {
                    // The frame belongs to the request now. This task stays
                    // blocked until finish_page_in has mapped the page, or
                    // has terminated the task because the page-in failed.
                    let _ = allocated_frame.to_physical_address();
                    return Some(Paged::Later);
                }
            }
        }
    };

    Some(Paged::Now(frame_start + local_offset))
}

/// Create a new page directory, copying the kernel-space entries from the
/// current one. All page directories share kernel-space mappings.
pub fn create_page_directory() -> PhysicalAddress {
    let addr = allocate_frame().unwrap().to_physical_address();
    // map the pagedir to a scratch page, and copy contents from the kernel
    // space of the current pagedir
    {
        let unmapped = UnmappedPage::map(addr);
        let current_dir = PageTable::at_address(VirtualAddress::new(0xfffff000));
        let new_dir = PageTable::at_address(unmapped.virtual_address());
        for i in 0..0x300 {
            *(new_dir.get_mut(i)) = PageTableEntry::new();
        }
        // Hold the lock while copying kernel-space entries so we get a
        // consistent snapshot
        {
            let _lock = KERNEL_PAGETABLE_LOCK.lock();
            for i in 0x300..0x400 {
                *(new_dir.get_mut(i)) = *(current_dir.get(i));
            }
        }
        // Maintain the self-mapping property of the topmost entry!
        new_dir.get_mut(0x3ff).set_address(addr);
    }
    addr
}

/// A page of a mapped file that a userspace driver has been asked to read in.
pub struct PendingPageIn {
    /// The task waiting for the page, which is blocked until it arrives
    pub task_id: TaskID,
    pub page: VirtualAddress,
    /// The frame the driver is filling
    pub frame: PhysicalAddress,
    pub flags: PermissionFlags,
    /// Identifies the page in the shared-page tracker, for a shared mapping
    pub shared_page: Option<(DriverID, DriverMappingToken, u32)>,
}

/// Deliver a driver's answer to a page-in request: map the page into the
/// waiting task and wake it. This runs in the driver's task. Writing to the
/// other task's page table is safe because a blocked task is on no CPU.
pub fn finish_page_in(pending: PendingPageIn, result: IoResult) {
    let mut unused_frame = None;
    let mut wake = false;
    let mut failed = false;
    match get_task(pending.task_id) {
        Some(task_lock) => {
            let mut task = task_lock.write();
            if task.is_terminated() {
                unused_frame = Some(pending.frame);
            } else if result.is_ok() {
                let frame = match pending.shared_page {
                    Some((driver_id, mapping_token, offset)) => {
                        match get_file_backed_page(driver_id, mapping_token, offset) {
                            // Another task read the same page in first
                            Some(tracked) => {
                                maybe_add_frame_reference(tracked);
                                unused_frame = Some(pending.frame);
                                tracked
                            }
                            None => {
                                track_file_backed_page(
                                    driver_id,
                                    mapping_token,
                                    offset,
                                    pending.frame,
                                );
                                pending.frame
                            }
                        }
                    }
                    None => pending.frame,
                };
                ExternalPageDirectory::at(task.page_directory).map(
                    pending.page,
                    frame,
                    pending.flags,
                );
                wake = task.finish_page_in();
            } else {
                unused_frame = Some(pending.frame);
                failed = true;
            }
        }
        None => unused_frame = Some(pending.frame),
    }

    // Logging and termination wait until the task's lock is released; see
    // unmap_memory_for_task.
    if let Some(frame) = unused_frame {
        let _ = release_tracked_frame(AllocatedFrame::new(frame));
    }
    if failed {
        // Waking the task would only make it fault and ask again
        crate::kprint!(
            "SEGFAULT: {:?} could not read in the page at {:?}\n",
            pending.task_id,
            pending.page
        );
        crate::task::actions::lifecycle::terminate_task(pending.task_id, 0);
    }
    if wake {
        super::scheduling::reenqueue_task(pending.task_id);
    }
}

/// Map a physical frame to the specified virtual address, in the current page
/// directory. Returns the physical address of the frame, in case that's
/// useful to the caller.
pub fn current_pagedir_map(
    frame: AllocatedFrame,
    vaddr: VirtualAddress,
    flags: PermissionFlags,
) -> PhysicalAddress {
    let paddr = frame.to_physical_address();
    current_pagedir_map_explicit(paddr, vaddr, flags);
    paddr
}

/// Actual implementation of mapping a page in virtual memory.
/// Modifies the current pagedir, adding a table frame if necessary.
pub fn current_pagedir_map_explicit(
    paddr: PhysicalAddress,
    vaddr: VirtualAddress,
    flags: PermissionFlags,
) {
    super::LOGGER.log(format_args!("Pagedir: map {:?} to {:?}", vaddr, paddr));
    let dir_index = vaddr.get_page_directory_index();

    // Kernel-space entries (>= 0x300) are shared across all address spaces,
    // so we must serialize modifications.
    let _lock = if dir_index >= 768 {
        Some(KERNEL_PAGETABLE_LOCK.lock())
    } else {
        None
    };

    let current_dir = PageTable::at_address(VirtualAddress::new(0xfffff000));
    let table_index = vaddr.get_page_table_index();

    let entry = current_dir.get_mut(dir_index);
    let table_address = VirtualAddress::new(0xffc00000 + (dir_index as u32 * 0x1000));
    let mut needs_invalidation = false;
    if !entry.is_present() {
        let frame_addr = allocate_frame().unwrap().to_physical_address();
        entry.set_address(frame_addr);
        entry.set_present();
        if dir_index < 768 {
            entry.set_user_access();
            entry.set_write_access();
        }
        let table = PageTable::at_address(table_address);
        table.zero();
    } else {
        let table = PageTable::at_address(table_address);
        needs_invalidation = table.get(table_index).is_present();
    }

    let table = PageTable::at_address(table_address);
    table.get_mut(table_index).set_address(paddr);
    table.get_mut(table_index).set_present();
    if flags.has_flag(PermissionFlags::USER_ACCESS) {
        table.get_mut(table_index).set_user_access();
    }
    if flags.has_flag(PermissionFlags::WRITE_ACCESS) {
        table.get_mut(table_index).set_write_access();
    }
    if flags.has_flag(PermissionFlags::NO_RECLAIM) {
        table.get_mut(table_index).set_no_reclaim();
    }

    if needs_invalidation {
        invalidate_page(vaddr);
    }
}

pub fn current_pagedir_unmap(vaddr: VirtualAddress) -> Option<AllocatedFrame> {
    let dir_index = vaddr.get_page_directory_index();

    let _lock = if dir_index >= 768 {
        Some(KERNEL_PAGETABLE_LOCK.lock())
    } else {
        None
    };

    let current_dir = PageTable::at_address(VirtualAddress::new(0xfffff000));
    let table_index = vaddr.get_page_table_index();

    let entry = current_dir.get(dir_index);
    if !entry.is_present() {
        return None;
    }
    let table_address = VirtualAddress::new(0xffc00000 + (dir_index as u32 * 0x1000));
    let table = PageTable::at_address(table_address);
    if !table.get(table_index).is_present() {
        return None;
    }
    table.get_mut(table_index).clear_present();
    // Without this, the TLB keeps translating to the old frame. If another
    // task then maps a new frame at the same address through
    // ExternalPageDirectory, this task would keep writing to the old one.
    invalidate_page(vaddr);
    let paddr = table.get(table_index).get_address();
    Some(AllocatedFrame::new(paddr))
}

/// Get the physical address backing a virtual address in the current page
/// directory. If there is a valid mapping but the page has not been assigned
/// yet, it will be allocated and placed in the page table.
/// If there is no valid mapping for the given virtual address, returns None.
pub fn get_current_physical_address(vaddr: VirtualAddress) -> Option<PhysicalAddress> {
    if let Some(paddr) = maybe_get_current_physical_address(vaddr) {
        return Some(paddr);
    }
    page_on_demand_in_kernel(vaddr)
}

/// Similar to `get_current_physical_address(vaddr)`, but does not allocate
/// memory if the page table does not have an entry yet.
pub fn maybe_get_current_physical_address(vaddr: VirtualAddress) -> Option<PhysicalAddress> {
    let dir_index = vaddr.get_page_directory_index();
    let current_dir = PageTable::current_directory();
    let dir_entry = current_dir.get(dir_index);
    if !dir_entry.is_present() {
        return None;
    }
    let table_address = VirtualAddress::new(0xffc00000 + (dir_index as u32 * 0x1000));
    let table = PageTable::at_address(table_address);
    let table_index = vaddr.get_page_table_index();
    let table_entry = table.get(table_index);
    if !table_entry.is_present() {
        return None;
    }

    let offset = vaddr.as_u32() & 0xfff;
    Some(table_entry.get_address() + offset)
}

pub fn get_flags_for_region(region: &MemMappedRegion) -> PermissionFlags {
    let mut flags = PermissionFlags::USER_ACCESS | PermissionFlags::WRITE_ACCESS;

    // Physical memory explicitly backing a region should not be freed when a
    // page is cleaned up
    if let MemoryBacking::Direct(_) = region.backed_by {
        flags |= PermissionFlags::NO_RECLAIM;
    }

    // Shared file-backed mappings are read-only since multiple tasks share
    // the same physical frame.
    // This only stops writes from the task's own code. The kernel can write
    // to these pages, and can be told to write to an otherwise read-only
    // buffer. UserBuffer, message delivery, and op completion would need to
    // be updated to fix this.
    if let MemoryBacking::FileBacked { shared: true, .. } = region.backed_by {
        flags &= !PermissionFlags::WRITE_ACCESS;
    }

    PermissionFlags::new(flags)
}

/// Represents the page directory of a separate task
pub struct ExternalPageDirectory {
    page_directory_location: PhysicalAddress,
}

impl ExternalPageDirectory {
    pub fn for_task(id: TaskID) -> Self {
        let task_lock = get_task(id).unwrap();
        let page_directory_location = task_lock.read().page_directory;

        Self {
            page_directory_location,
        }
    }

    /// For callers that already hold the task's lock, where `for_task` would
    /// deadlock.
    pub fn at(page_directory_location: PhysicalAddress) -> Self {
        Self {
            page_directory_location,
        }
    }

    pub fn map(&self, vaddr: VirtualAddress, paddr: PhysicalAddress, flags: PermissionFlags) {
        let dir_index = vaddr.get_page_directory_index();
        let table_index = vaddr.get_page_table_index();

        let (zero_frame, table_location) = {
            let unmapped_page_dir = UnmappedPage::map(self.page_directory_location);
            let page_dir = PageTable::at_address(unmapped_page_dir.virtual_address());
            let dir_entry = page_dir.get_mut(dir_index);
            let zero_frame = if !dir_entry.is_present() {
                let frame_addr = allocate_frame().unwrap().to_physical_address();
                dir_entry.set_address(frame_addr);
                dir_entry.set_present();
                if dir_index < 768 {
                    dir_entry.set_user_access();
                    dir_entry.set_write_access();
                }
                true
            } else {
                false
            };
            (zero_frame, dir_entry.get_address())
        };

        {
            let unmapped_page_table = UnmappedPage::map(table_location);
            let page_table = PageTable::at_address(unmapped_page_table.virtual_address());
            if zero_frame {
                // new page table should be zeroed out for safety
                page_table.zero();
            }
            let table_entry = page_table.get_mut(table_index);
            table_entry.set_address(paddr);
            table_entry.set_present();
            if flags.has_flag(PermissionFlags::USER_ACCESS) {
                table_entry.set_user_access();
            }
            if flags.has_flag(PermissionFlags::WRITE_ACCESS) {
                table_entry.set_write_access();
            }
            if flags.has_flag(PermissionFlags::NO_RECLAIM) {
                table_entry.set_no_reclaim();
            }
        }
    }

    pub fn unmap(&self, address: VirtualAddress) -> Option<AllocatedFrame> {
        let dir_index = address.get_page_directory_index();
        let table_index = address.get_page_table_index();

        let unmapped_for_dir = UnmappedPage::map(self.page_directory_location);
        let page_dir = PageTable::at_address(unmapped_for_dir.virtual_address());
        if !page_dir.get(dir_index).is_present() {
            return None;
        }
        let table_location = page_dir.get(dir_index).get_address();

        let unmapped_for_table = UnmappedPage::map(table_location);
        let page_table = PageTable::at_address(unmapped_for_table.virtual_address());
        if !page_table.get(table_index).is_present() {
            return None;
        }
        let backing = page_table.get(table_index).get_address();
        let backing_frame = AllocatedFrame::new(backing);
        page_table.get_mut(table_index).clear_present();
        Some(backing_frame)
    }
}
