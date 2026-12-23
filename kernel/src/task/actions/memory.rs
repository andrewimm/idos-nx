use alloc::vec::Vec;
use idos_api::io::driver::DriverMappingToken;
use idos_api::io::error::{IoError, IoResult};
use idos_api::io::AsyncOp;

use super::io::wait_for_op;
use crate::files::path::Path;
use crate::io::handle::Handle;
use crate::io::provider::UnmappedAsyncOp;

use super::super::id::TaskID;
use super::super::map::get_task;
use super::super::memory::{MemMapError, MemoryBacking};
use super::super::switching::get_current_id;
use crate::io::filesystem::driver::DriverID;
use crate::io::filesystem::driver_create_mapping;
use crate::memory::address::{PhysicalAddress, VirtualAddress};
use crate::memory::physical::{maybe_add_frame_reference, release_tracked_frame};
use crate::task::memory::{untrack_file_backed_page, UnmappedRegionKind};
use crate::task::paging::{
    current_pagedir_unmap, page_on_demand_in_kernel, ExternalPageDirectory, PermissionFlags,
};

pub fn map_memory(
    addr: Option<VirtualAddress>,
    size: u32,
    backing: MemoryBacking,
) -> Result<VirtualAddress, MemMapError> {
    map_memory_for_task(get_current_id(), addr, size, backing)
}

pub fn map_memory_for_task(
    task_id: TaskID,
    addr: Option<VirtualAddress>,
    size: u32,
    backing: MemoryBacking,
) -> Result<VirtualAddress, MemMapError> {
    let direct_mapping = match backing {
        MemoryBacking::Direct(paddr) => Some(paddr),
        _ => None,
    };
    // The lock is held until the page table is written, so that a region and
    // its page table entries change together. Otherwise an unmap running on
    // another CPU can interleave with this and clear the new entry.
    let task_lock = get_task(task_id).ok_or(MemMapError::NoTask)?;
    let mut task = task_lock.write();
    let mapped_to = task.memory_mapping.map_memory(addr, size, backing)?;

    if let Some(paddr) = direct_mapping {
        // Make sure the page reference is tracked. We can't rely on page
        // faults to do this.
        let pagedir = ExternalPageDirectory::at(task.page_directory);
        // We haven't implemented flags for the userspace api yet, so just
        // give it all the permissions
        let flags =
            PermissionFlags::new(PermissionFlags::USER_ACCESS | PermissionFlags::WRITE_ACCESS);

        let mut offset = 0;
        while offset < size {
            let mapped_addr = mapped_to + offset;
            pagedir.map(mapped_addr, paddr + offset, flags);
            maybe_add_frame_reference(paddr + offset);
            offset += 0x1000;
        }
    }

    Ok(mapped_to)
}

/// Map a set of physical frames into one contiguous range of a task's address
/// space. Finding the range and claiming it happen under a single lock, so
/// concurrent callers can't be handed the same addresses.
pub fn map_frames_for_task(
    task_id: TaskID,
    frames: &[PhysicalAddress],
) -> Result<VirtualAddress, MemMapError> {
    let task_lock = get_task(task_id).ok_or(MemMapError::NoTask)?;
    let mut task = task_lock.write();
    let start = task
        .memory_mapping
        .find_free_mapping_space(frames.len() as u32 * 0x1000)
        .ok_or(MemMapError::NotEnoughMemory)?;
    let pagedir = ExternalPageDirectory::at(task.page_directory);
    let flags = PermissionFlags::new(PermissionFlags::USER_ACCESS | PermissionFlags::WRITE_ACCESS);
    for (index, frame) in frames.iter().enumerate() {
        let vaddr = start + index as u32 * 0x1000;
        task.memory_mapping
            .map_memory(Some(vaddr), 0x1000, MemoryBacking::Direct(*frame))?;
        pagedir.map(vaddr, *frame, flags);
        maybe_add_frame_reference(*frame);
    }
    Ok(start)
}

pub fn remap_memory_for_task(
    task_id: TaskID,
    addr: VirtualAddress,
    backing: MemoryBacking,
) -> Result<MemoryBacking, MemMapError> {
    let task_lock = get_task(task_id).ok_or(MemMapError::NoTask)?;
    let mut task = task_lock.write();
    let mapping = task
        .memory_mapping
        .get_mut_mapping_containing_address(&addr)
        .ok_or(MemMapError::NotMapped)?;
    Ok(core::mem::replace(&mut mapping.backed_by, backing))
}

pub fn unmap_memory(addr: VirtualAddress, size: u32) -> Result<(), MemMapError> {
    unmap_memory_for_task(get_current_id(), addr, size)
}

pub fn unmap_memory_for_task(
    task_id: TaskID,
    addr: VirtualAddress,
    size: u32,
) -> Result<(), MemMapError> {
    // Regions and their page table entries are removed under one lock; see
    // map_memory_for_task. Nothing is logged while it is held: an interrupt
    // handler waiting on this task's lock would deadlock against a CPU
    // holding it while waiting on the serial port.
    let (unmapped_regions, frames) = {
        let task_lock = get_task(task_id).ok_or(MemMapError::NoTask)?;
        let mut task = task_lock.write();
        let regions = task.memory_mapping.unmap_memory(addr, size)?;
        let external_pagedir = (task_id != get_current_id())
            .then(|| ExternalPageDirectory::at(task.page_directory));
        let mut frames = Vec::new();
        for (index, region) in regions.iter().enumerate() {
            let mut offset = 0;
            while offset < region.size {
                let mapping = region.address + offset;
                let frame = match &external_pagedir {
                    Some(pagedir) => pagedir.unmap(mapping),
                    None => current_pagedir_unmap(mapping),
                };
                if let Some(frame) = frame {
                    frames.push((index, mapping, frame));
                }
                offset += 0x1000;
            }
        }
        (regions, frames)
    };

    for (index, mapping, frame) in frames {
        crate::task::LOGGER.log(format_args!("Unmapping {:?} for {:?}", mapping, task_id));
        let released = release_tracked_frame(frame).map_err(|_| MemMapError::KernelError)?;
        if !released {
            continue;
        }
        if let UnmappedRegionKind::FileBacked {
            driver_id,
            mapping_token,
            offset_in_file,
            shared: true,
        } = unmapped_regions[index].kind
        {
            // TODO: tell the driver that the shared frame is no longer mapped
            untrack_file_backed_page(driver_id, mapping_token, offset_in_file);
        }
    }

    Ok(())
}

/// Convenience struct for allocating a DMA range
pub struct DmaRange {
    pub vaddr_start: VirtualAddress,
    pub paddr_start: PhysicalAddress,
    pub page_count: usize,
}

impl DmaRange {
    /// Construct a DMA range containing at least this many bytes. DMA ranges
    /// are rounded up to the nearest page size
    pub fn for_byte_length(bytes: usize) -> Result<Self, MemMapError> {
        let mut length = bytes;
        if length & 0xfff != 0 {
            length &= 0xfffff000;
            length += 0x1000;
        }
        let page_count = length / 0x1000;
        Self::with_page_count(page_count)
    }

    pub fn with_page_count(page_count: usize) -> Result<Self, MemMapError> {
        let size = page_count as u32 * 0x1000;
        let vaddr_start = map_memory(None, size, MemoryBacking::IsaDma)?;
        // Paging a DMA-backed region ensures that the backing frames are
        // physically contiguous
        let paddr_start = page_on_demand_in_kernel(vaddr_start).ok_or(MemMapError::MappingFailed)?;

        Ok(Self {
            vaddr_start,
            paddr_start,
            page_count,
        })
    }
}

/// What to do when a driver answers a request for a mapping token.
pub struct PendingMapping {
    /// Completed with success or failure once the request is settled
    pub op: UnmappedAsyncOp,
    /// The address range waiting on the token. Without one, the op's result
    /// is the token itself.
    pub region: Option<ReservedRegion>,
}

pub struct ReservedRegion {
    pub task_id: TaskID,
    pub address: VirtualAddress,
    pub size: u32,
    pub driver_id: DriverID,
    pub offset_in_file: u32,
    pub shared: bool,
}

/// Start mapping a file into the current task. The address is claimed and
/// returned right away, but it is only usable once `op` completes
/// successfully. If the op fails, the address is released again.
pub fn submit_file_mapping(
    vaddr: Option<VirtualAddress>,
    size: u32,
    path: &str,
    offset_in_file: u32,
    shared: bool,
    op: &AsyncOp,
    wake_set: Option<Handle>,
) -> Result<VirtualAddress, MemMapError> {
    let task_id = get_current_id();
    let (driver_id, relative_path) =
        crate::io::prepare_file_path(path).map_err(|_| MemMapError::FileUnavailable)?;
    let address = map_memory(vaddr, size, MemoryBacking::Reserved)?;
    let pending = PendingMapping {
        op: UnmappedAsyncOp::from_op(op, [0; 3], wake_set.map(|handle| (task_id, handle))),
        region: Some(ReservedRegion {
            task_id,
            address,
            size,
            driver_id,
            offset_in_file,
            shared,
        }),
    };
    driver_create_mapping(driver_id, relative_path, pending);
    Ok(address)
}

/// Map a file into the current task, blocking until the driver has answered.
/// Only kernel tasks may wait like this.
pub fn map_file(
    vaddr: Option<VirtualAddress>,
    size: u32,
    path: &str,
    offset_in_file: u32,
    shared: bool,
) -> Result<VirtualAddress, MemMapError> {
    let op = AsyncOp::new(0, 0, 0, 0);
    let address = submit_file_mapping(vaddr, size, path, offset_in_file, shared, &op, None)?;
    wait_for_op(&op).map_err(|_| MemMapError::DriverError)?;
    Ok(address)
}

/// Ask a driver for a mapping token without mapping anything, blocking until
/// it answers. Only kernel tasks may wait like this.
pub fn request_mapping_token(driver_id: DriverID, path: Path) -> IoResult {
    let op = AsyncOp::new(0, 0, 0, 0);
    let pending = PendingMapping {
        op: UnmappedAsyncOp::from_op(&op, [0; 3], None),
        region: None,
    };
    driver_create_mapping(driver_id, path, pending);
    wait_for_op(&op)
}

/// Settle a mapping request with the driver's answer. This runs in whichever
/// task delivers the answer, which for a userspace driver is the driver.
pub fn finish_file_mapping(pending: PendingMapping, result: IoResult) {
    let outcome = match pending.region {
        Some(region) => match settle_reservation(region, result) {
            Some(outcome) => outcome,
            // The op lives in the memory of a task that no longer exists
            None => return,
        },
        None => result,
    };
    pending.op.complete(match outcome {
        Ok(value) => value,
        Err(error) => Into::<u32>::into(error) | 0x8000_0000,
    });
}

fn settle_reservation(reserved: ReservedRegion, result: IoResult) -> Option<IoResult> {
    let task_lock = get_task(reserved.task_id)?;
    let mut task = task_lock.write();
    let still_reserved = matches!(
        task.memory_mapping.get_mapping_containing_address(&reserved.address),
        Some(region)
            if region.address == reserved.address
                && matches!(region.backed_by, MemoryBacking::Reserved)
    );
    if !still_reserved {
        // The task unmapped the range before the driver answered
        return Some(Err(IoError::OperationFailed));
    }
    match result {
        Ok(token) => {
            let region = task
                .memory_mapping
                .get_mut_mapping_containing_address(&reserved.address)?;
            region.backed_by = MemoryBacking::FileBacked {
                driver_id: reserved.driver_id,
                mapping_token: DriverMappingToken::new(token),
                offset_in_file: reserved.offset_in_file,
                shared: reserved.shared,
            };
            Some(Ok(1))
        }
        Err(error) => {
            let rounded_size = (reserved.size + 0xfff) & 0xffff_f000;
            let _ = task
                .memory_mapping
                .unmap_memory(reserved.address, rounded_size);
            Some(Err(error))
        }
    }
}

#[cfg(test)]
mod tests {
    #[test_case]
    fn test_mmap_file_async_driver() {
        // map a frame of memory to a file on the ATEST: drive
        let vaddr = super::map_file(None, 0x1000, "ATEST:\\MYFILE", 0, true).unwrap();
        let buffer = unsafe { core::slice::from_raw_parts(vaddr.as_ptr::<u8>(), 0x1000) };
        let start_slice = &buffer[0..9];
        assert_eq!(start_slice, b"PAGE DATA");
    }

    #[test_case]
    fn test_mmap_file_claims_address_at_submit() {
        use crate::task::switching::get_current_task;
        use idos_api::io::AsyncOp;

        let op = AsyncOp::new(0, 0, 0, 0);
        let vaddr =
            super::submit_file_mapping(None, 0x1000, "ATEST:\\CLAIMED", 0, true, &op, None)
                .unwrap();
        // Whether or not the driver has answered yet, the range is taken
        let other = super::map_memory(Some(vaddr), 0x1000, super::MemoryBacking::FreeMemory)
            .unwrap();
        assert_ne!(other, vaddr);
        super::unmap_memory(other, 0x1000).unwrap();

        assert_eq!(super::wait_for_op(&op), Ok(1));
        let task_lock = get_current_task();
        let task = task_lock.read();
        let region = task
            .memory_mapping
            .get_mapping_containing_address(&vaddr)
            .unwrap();
        assert!(matches!(
            region.backed_by,
            super::MemoryBacking::FileBacked { .. }
        ));
    }

    #[test_case]
    fn test_mmap_file_failure_releases_address() {
        use crate::memory::address::VirtualAddress;
        use crate::task::switching::get_current_task;

        // The sync test filesystem doesn't support mappings
        let vaddr = VirtualAddress::new(0x5000_0000);
        let result = super::map_file(Some(vaddr), 0x1000, "TEST:\\MYFILE.TXT", 0, true);
        assert!(result.is_err());
        let task_lock = get_current_task();
        assert!(task_lock
            .read()
            .memory_mapping
            .get_mapping_containing_address(&vaddr)
            .is_none());
    }

    #[test_case]
    fn test_mmap_file_failed_page_in_terminates_task() {
        use crate::task::actions::io::read_sync;

        fn child_body() -> ! {
            let vaddr = crate::task::actions::memory::map_file(
                None, 0x1000, "ATEST:\\BADPAGE", 0, true,
            ).unwrap();
            let _ = unsafe { core::ptr::read_volatile(vaddr.as_ptr::<u8>()) };
            panic!("Read a page that the driver failed to provide");
        }

        let (handle, _) = crate::task::actions::handle::create_kernel_task(
            child_body,
            Some("CHILD"),
        );
        // Completes when the child exits
        read_sync(handle, &mut [], 0).unwrap();
    }

    #[test_case]
    fn dma_frames_are_freed_on_unmap() {
        use crate::memory::physical::{tracked_frame_reference_count, with_allocator};

        let free_frames = || with_allocator(|allocator| allocator.get_free_frame_count());
        let range = super::DmaRange::with_page_count(4).unwrap();
        for page in 0..4 {
            let frame = range.paddr_start + page * 0x1000;
            assert_eq!(tracked_frame_reference_count(frame), Some(1));
        }
        let free_while_mapped = free_frames();
        super::unmap_memory(range.vaddr_start, 0x4000).unwrap();
        assert_eq!(free_frames(), free_while_mapped + 4);
    }

    #[test_case]
    fn test_mmap_file_invalid_path() {
        let result = super::map_file(None, 0x1000, "NONEXISTENT:\\FILE", 0, true);
        assert!(result.is_err());
    }

    #[test_case]
    fn test_mmap_file_offset_in_file() {
        // DEV:\\ASYNCDEV is a driver that, when mapped, returns the letters
        // A-Z in sequence, one letter per page

        let vaddr = super::map_file(None, 0x1000, "DEV:\\ASYNCDEV", 0xf00, true).unwrap();
        let buffer = unsafe { core::slice::from_raw_parts(vaddr.as_ptr::<u8>(), 0x1000) };
        assert_eq!(buffer[0], b'A');
        assert_eq!(buffer[0xff], b'A');
        assert_eq!(buffer[0x100], b'B');
    }

    #[test_case]
    fn test_mmap_file_same_file_shares_frame() {
        // Two mappings of the same file at the same offset should share the
        // same physical frame, rather than allocating two separate frames.
        // ATEST: returns the same mapping token for identical paths,
        // so both mappings reference the same backing file data.
        let vaddr1 = super::map_file(None, 0x1000, "ATEST:\\SHARE_TEST", 0, true).unwrap();
        let buffer1 = unsafe { core::slice::from_raw_parts(vaddr1.as_ptr::<u8>(), 0x1000) };
        assert_eq!(&buffer1[0..9], b"PAGE DATA");

        let vaddr2 = super::map_file(None, 0x1000, "ATEST:\\SHARE_TEST", 0, true).unwrap();
        let buffer2 = unsafe { core::slice::from_raw_parts(vaddr2.as_ptr::<u8>(), 0x1000) };
        assert_eq!(&buffer2[0..9], b"PAGE DATA");

        // Both virtual addresses should be backed by the same physical frame
        let paddr1 =
            crate::task::paging::maybe_get_current_physical_address(vaddr1).unwrap();
        let paddr2 =
            crate::task::paging::maybe_get_current_physical_address(vaddr2).unwrap();
        assert_eq!(paddr1, paddr2);
    }

    #[test_case]
    fn test_mmap_file_different_offsets_different_frames() {
        // Two mappings of the same file at different page-aligned offsets
        // should get different physical frames, because they contain
        // different data.
        let vaddr1 = super::map_file(None, 0x1000, "DEV:\\ASYNCDEV", 0, true).unwrap();
        let buffer1 = unsafe { core::slice::from_raw_parts(vaddr1.as_ptr::<u8>(), 0x1000) };
        assert_eq!(buffer1[0], b'A');

        let vaddr2 = super::map_file(None, 0x1000, "DEV:\\ASYNCDEV", 0x1000, true).unwrap();
        let buffer2 = unsafe { core::slice::from_raw_parts(vaddr2.as_ptr::<u8>(), 0x1000) };
        assert_eq!(buffer2[0], b'B');

        let paddr1 =
            crate::task::paging::maybe_get_current_physical_address(vaddr1).unwrap();
        let paddr2 =
            crate::task::paging::maybe_get_current_physical_address(vaddr2).unwrap();
        assert_ne!(paddr1, paddr2);
    }

    #[test_case]
    fn test_mmap_file_cross_task_shares_frame() {
        use core::sync::atomic::{AtomicU32, Ordering};
        use crate::task::actions::io::read_sync;

        static CHILD_PADDR: AtomicU32 = AtomicU32::new(0);

        // Parent maps a file and triggers paging
        let vaddr = super::map_file(None, 0x1000, "ATEST:\\CROSS_TASK", 0, true).unwrap();
        let buffer = unsafe { core::slice::from_raw_parts(vaddr.as_ptr::<u8>(), 0x1000) };
        assert_eq!(&buffer[0..9], b"PAGE DATA");
        let parent_paddr =
            crate::task::paging::maybe_get_current_physical_address(vaddr).unwrap();

        fn child_body() -> ! {
            // Child maps the same file. Because the parent already paged it,
            // the tracker should return the same physical frame.
            let vaddr = crate::task::actions::memory::map_file(
                None, 0x1000, "ATEST:\\CROSS_TASK", 0, true,
            ).unwrap();
            let buffer = unsafe { core::slice::from_raw_parts(vaddr.as_ptr::<u8>(), 0x1000) };
            assert_eq!(&buffer[0..9], b"PAGE DATA");

            let paddr =
                crate::task::paging::maybe_get_current_physical_address(vaddr).unwrap();
            CHILD_PADDR.store(paddr.as_u32(), Ordering::SeqCst);
            crate::task::actions::lifecycle::terminate(0);
        }

        let (handle, _) = crate::task::actions::handle::create_kernel_task(
            child_body,
            Some("CHILD"),
        );
        read_sync(handle, &mut [], 0).unwrap();

        let child_paddr = crate::memory::address::PhysicalAddress::new(
            CHILD_PADDR.load(Ordering::SeqCst),
        );
        assert_eq!(parent_paddr, child_paddr);
    }

    #[test_case]
    fn test_mmap_file_unmap_untracks_frame() {
        // After unmapping a file-backed region, the tracked frame should be
        // cleared (assuming ref count drops to zero), and re-mapping the same
        // file should page it in again.
        // Uses a unique path so this test gets its own mapping token,
        // avoiding interference from other tests that map "MYFILE".
        use crate::task::memory::get_file_backed_page;

        let vaddr1 = super::map_file(None, 0x1000, "ATEST:\\UNMAP_TEST", 0, true).unwrap();
        let buffer1 = unsafe { core::slice::from_raw_parts(vaddr1.as_ptr::<u8>(), 0x1000) };
        assert_eq!(&buffer1[0..9], b"PAGE DATA");
        let paddr1 =
            crate::task::paging::maybe_get_current_physical_address(vaddr1).unwrap();

        let (driver_id, mapping_token) = {
            let task_lock = crate::task::switching::get_current_task();
            let task = task_lock.read();
            let region = task
                .memory_mapping
                .get_mapping_containing_address(&vaddr1)
                .unwrap();
            match &region.backed_by {
                super::MemoryBacking::FileBacked {
                    driver_id,
                    mapping_token,
                    ..
                } => (*driver_id, *mapping_token),
                _ => panic!("expected a file-backed mapping"),
            }
        };
        assert_eq!(
            get_file_backed_page(driver_id, mapping_token, 0),
            Some(paddr1)
        );

        // Unmap the region — this should release the frame and untrack it
        super::unmap_memory(vaddr1, 0x1000).unwrap();
        assert_eq!(get_file_backed_page(driver_id, mapping_token, 0), None);

        // Re-map the same file
        let vaddr2 = super::map_file(None, 0x1000, "ATEST:\\UNMAP_TEST", 0, true).unwrap();
        let buffer2 = unsafe { core::slice::from_raw_parts(vaddr2.as_ptr::<u8>(), 0x1000) };
        assert_eq!(&buffer2[0..9], b"PAGE DATA");
    }

    #[test_case]
    fn test_mmap_file_private_gets_separate_frames() {
        // Two private mappings of the same file at the same offset should
        // get different physical frames, since private mappings skip the
        // shared page tracker entirely.
        let vaddr1 = super::map_file(None, 0x1000, "ATEST:\\PRIV_TEST", 0, false).unwrap();
        let buffer1 = unsafe { core::slice::from_raw_parts(vaddr1.as_ptr::<u8>(), 0x1000) };
        assert_eq!(&buffer1[0..9], b"PAGE DATA");

        let vaddr2 = super::map_file(None, 0x1000, "ATEST:\\PRIV_TEST", 0, false).unwrap();
        let buffer2 = unsafe { core::slice::from_raw_parts(vaddr2.as_ptr::<u8>(), 0x1000) };
        assert_eq!(&buffer2[0..9], b"PAGE DATA");

        let paddr1 =
            crate::task::paging::maybe_get_current_physical_address(vaddr1).unwrap();
        let paddr2 =
            crate::task::paging::maybe_get_current_physical_address(vaddr2).unwrap();
        assert_ne!(paddr1, paddr2);
    }

    #[test_case]
    fn test_mmap_file_private_is_writable() {
        // Private file-backed mappings should be writable. Writing to the
        // mapping should not panic or fault.
        let vaddr = super::map_file(None, 0x1000, "ATEST:\\PRIV_WRITE", 0, false).unwrap();
        let buffer = unsafe { core::slice::from_raw_parts_mut(vaddr.as_ptr_mut::<u8>(), 0x1000) };
        assert_eq!(&buffer[0..9], b"PAGE DATA");

        // Overwrite the start of the private mapping
        buffer[0] = b'X';
        buffer[1] = b'Y';
        assert_eq!(buffer[0], b'X');
        assert_eq!(buffer[1], b'Y');
        // The rest of the original data is still intact
        assert_eq!(&buffer[2..9], b"GE DATA");
    }
}
