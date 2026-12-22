use alloc::vec::Vec;
use idos_api::io::driver::DriverMappingToken;

use super::super::id::TaskID;
use super::super::map::get_task;
use super::super::memory::{MemMapError, MemoryBacking};
use super::super::switching::get_current_id;
use crate::io::async_io::AsyncOpID;
use crate::io::driver::pending::send_async_request;
use crate::io::filesystem::driver::DriverID;
use crate::io::filesystem::driver_create_mapping;
use crate::memory::address::{PhysicalAddress, VirtualAddress};
use crate::memory::physical::{maybe_add_frame_reference, release_tracked_frame};
use crate::memory::shared::share_buffer;
use crate::task::memory::{untrack_file_backed_page, UnmappedRegionKind};
use crate::task::paging::{
    current_pagedir_unmap, page_on_demand, ExternalPageDirectory, PermissionFlags,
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
        let paddr_start = page_on_demand(vaddr_start).ok_or(MemMapError::MappingFailed)?;

        Ok(Self {
            vaddr_start,
            paddr_start,
            page_count,
        })
    }
}

pub fn map_file(
    vaddr: Option<VirtualAddress>,
    size: u32,
    path: &str,
    offset_in_file: u32,
    shared: bool,
) -> Result<VirtualAddress, MemMapError> {
    map_file_for_task(get_current_id(), vaddr, size, path, offset_in_file, shared)
}

pub fn map_file_for_task(
    task_id: TaskID,
    vaddr: Option<VirtualAddress>,
    size: u32,
    path: &str,
    offset_in_file: u32,
    shared: bool,
) -> Result<VirtualAddress, MemMapError> {
    // Mapping a file requires an async IO request to initialize the mapping
    // and get back a token. This requires the syscall to suspend the current
    // task until IO is complete. We don't want to be holding any locks when
    // we do that.
    let task_lock = get_task(task_id).ok_or(MemMapError::NoTask)?;

    let (driver_id, relative_path) =
        crate::io::prepare_file_path(path).map_err(|_| MemMapError::FileUnavailable)?;

    let result = match driver_create_mapping(driver_id, relative_path) {
        Some(immediate) => immediate,
        None => {
            // no immediate result, need to suspend task and wait for async io
            task_lock.write().begin_file_mapping_request();
            crate::task::actions::yield_coop();
            // once awake, get token from task state and complete mapping
            let mut task = task_lock.write();
            let last_result = task.last_map_result.take();
            let Some(result) = last_result else {
                return Err(MemMapError::FileUnavailable);
            };
            result
        }
    };
    let mapping_token = match result {
        Ok(token) => DriverMappingToken::new(token),
        Err(_) => return Err(MemMapError::DriverError),
    };

    let backing = MemoryBacking::FileBacked {
        driver_id,
        mapping_token,
        offset_in_file,
        shared,
    };

    let result = task_lock
        .write()
        .memory_mapping
        .map_memory(vaddr, size, backing);

    result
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
