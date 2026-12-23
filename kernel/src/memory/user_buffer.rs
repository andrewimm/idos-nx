use alloc::vec::Vec;

use super::address::{PhysicalAddress, VirtualAddress};
use super::physical::allocated_frame::AllocatedFrame;
use super::physical::{maybe_add_frame_reference, release_tracked_frame};
use super::virt::scratch::UnmappedPage;
use crate::task::memory::untrack_file_backed_frame;
use crate::task::paging::get_current_physical_address;

/// A range of a task's memory that the kernel will fill in later, when that
/// task may not be the one running. It records the frames behind the range,
/// which need not be next to each other, and holds a reference on each so
/// that a frame the task has since unmapped is not handed to anyone else.
///
/// Frames that aren't reference counted (direct mappings of device memory)
/// are used without one: they are never returned to the allocator.
pub struct UserBuffer {
    frames: Vec<PhysicalAddress>,
    /// Where the range starts within the first frame
    first_offset: usize,
    length: usize,
}

impl UserBuffer {
    /// Record a range of the current task's memory. Returns None if any part
    /// of it is not mapped.
    pub fn capture(address: VirtualAddress, length: usize) -> Option<Self> {
        let end = address.as_u32().checked_add(length as u32)?;
        let first_page = address.prev_page_barrier();
        let mut buffer = Self {
            frames: Vec::new(),
            first_offset: (address.as_u32() & 0xfff) as usize,
            length,
        };
        let mut page = first_page;
        while page.as_u32() < end {
            let frame = get_current_physical_address(page)?;
            maybe_add_frame_reference(frame);
            buffer.frames.push(frame);
            if page.as_u32() == 0xfffff000 {
                break;
            }
            page = page + 0x1000;
        }
        Some(buffer)
    }

    pub fn len(&self) -> usize {
        self.length
    }

    /// Copy bytes into the range starting `offset` bytes in. Returns how many
    /// were copied, which is fewer than given if they did not all fit.
    pub fn write_at(&self, offset: usize, data: &[u8]) -> usize {
        let count = data.len().min(self.length.saturating_sub(offset));
        let mut copied = 0;
        while copied < count {
            let position = self.first_offset + offset + copied;
            let offset_in_frame = position & 0xfff;
            let chunk = (count - copied).min(0x1000 - offset_in_frame);
            let page = UnmappedPage::map(self.frames[position / 0x1000]);
            unsafe {
                core::ptr::copy_nonoverlapping(
                    data[copied..].as_ptr(),
                    page.virtual_address().as_ptr_mut::<u8>().add(offset_in_frame),
                    chunk,
                );
            }
            copied += chunk;
        }
        count
    }
}

impl Drop for UserBuffer {
    fn drop(&mut self) {
        for frame in self.frames.drain(..) {
            if let Ok(true) = release_tracked_frame(AllocatedFrame::new(frame)) {
                // The task unmapped it while the buffer was held, and left
                // any shared-page record in place because the frame was
                // still in use
                untrack_file_backed_frame(frame);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::UserBuffer;
    use crate::memory::address::VirtualAddress;
    use crate::memory::physical::tracked_frame_reference_count;
    use crate::task::actions::memory::{map_memory, unmap_memory};
    use crate::task::memory::MemoryBacking;
    use crate::task::paging::maybe_get_current_physical_address;

    fn pattern(length: usize) -> alloc::vec::Vec<u8> {
        (0..length).map(|i| (i % 251) as u8).collect()
    }

    #[test_case]
    fn write_across_three_pages() {
        let region = map_memory(None, 0x3000, MemoryBacking::FreeMemory).unwrap();
        let start = region + 0xff0;
        let length = 0x1020;
        let buffer = UserBuffer::capture(start, length).unwrap();
        let data = pattern(length);
        // In two parts, the second starting partway through the middle page
        assert_eq!(buffer.write_at(0, &data[..0x800]), 0x800);
        assert_eq!(buffer.write_at(0x800, &data[0x800..]), length - 0x800);
        let written = unsafe { core::slice::from_raw_parts(start.as_ptr::<u8>(), length) };
        assert_eq!(written, &data[..]);
        // The bytes on either side are untouched
        assert_eq!(unsafe { *(region + 0xfef).as_ptr::<u8>() }, 0);
        assert_eq!(unsafe { *(region + 0x2010).as_ptr::<u8>() }, 0);
        drop(buffer);
        unmap_memory(region, 0x3000).unwrap();
    }

    #[test_case]
    fn write_stops_at_the_end() {
        let region = map_memory(None, 0x1000, MemoryBacking::FreeMemory).unwrap();
        let buffer = UserBuffer::capture(region + 8, 4).unwrap();
        assert_eq!(buffer.write_at(2, &[1, 2, 3, 4]), 2);
        assert_eq!(buffer.write_at(4, &[9]), 0);
        let bytes = unsafe { core::slice::from_raw_parts((region + 8).as_ptr::<u8>(), 6) };
        assert_eq!(bytes, &[0, 0, 1, 2, 0, 0]);
        drop(buffer);
        unmap_memory(region, 0x1000).unwrap();
    }

    #[test_case]
    fn capture_of_unmapped_memory_fails() {
        assert!(UserBuffer::capture(VirtualAddress::new(0x7000_0000), 16).is_none());
        // The second page is not mapped
        let region = map_memory(None, 0x1000, MemoryBacking::FreeMemory).unwrap();
        let _ = unmap_memory(region + 0x1000, 0x1000);
        assert!(UserBuffer::capture(region + 0xff8, 16).is_none());
        unmap_memory(region, 0x1000).unwrap();
    }

    #[test_case]
    fn shared_file_page_is_forgotten_when_freed() {
        use crate::task::actions::memory::map_file;

        let touch = |address: VirtualAddress| unsafe {
            core::ptr::read_volatile(address.as_ptr::<u8>())
        };
        let first = map_file(None, 0x1000, "ATEST:\\BUFFER_TEST", 0, true).unwrap();
        touch(first);
        let buffer = UserBuffer::capture(first, 16).unwrap();
        // The buffer now holds the last reference to the shared frame
        unmap_memory(first, 0x1000).unwrap();
        drop(buffer);

        // A stale record would map the freed frame here with no reference
        let second = map_file(None, 0x1000, "ATEST:\\BUFFER_TEST", 0, true).unwrap();
        touch(second);
        let frame = maybe_get_current_physical_address(second).unwrap();
        assert_eq!(tracked_frame_reference_count(frame), Some(1));
        unmap_memory(second, 0x1000).unwrap();
    }

    #[test_case]
    fn frame_outlives_an_unmap() {
        let region = map_memory(None, 0x1000, MemoryBacking::FreeMemory).unwrap();
        let buffer = UserBuffer::capture(region, 16).unwrap();
        let frame = maybe_get_current_physical_address(region).unwrap();
        assert_eq!(tracked_frame_reference_count(frame), Some(2));
        unmap_memory(region, 0x1000).unwrap();
        assert_eq!(tracked_frame_reference_count(frame), Some(1));
        assert_eq!(buffer.write_at(0, &[1, 2, 3]), 3);
        drop(buffer);
        assert_eq!(tracked_frame_reference_count(frame).unwrap_or(0), 0);
    }
}
