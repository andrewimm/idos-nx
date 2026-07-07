//! Feature negotiation and device initialization.
//! In order to use a virtio device, the driver must call the following methods:
//! - request_features() to negotiate features with the device
//! - create_queue() to create one or more virtio queues for sending commands
//! - [optional] set any flags
//! - send_driver_ok() to indicate that the driver is ready to use the device

use idos_api::syscall::memory::map_dma_memory;

use super::queue::{
    desc::{VirtqAvail, VirtqDesc, VirtqUsed, VirtqUsedElement},
    Virtq,
};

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

    /// Request features from the device and negotiate them. Returns true if the
    /// device accepted the features, false if it rejected them.
    pub fn request_features(&mut self, requested_features: &[u32]) -> bool {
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
        status & Self::STATUS_FEATURES_OK != 0
    }

    pub fn create_queue<const N: usize>(&mut self, queue_index: u16) -> Virtq<N> {
        self.set_queue(queue_index);
        let max_size = self.read_queue_size();
        let effective_size = max_size.min(N as u16);
        self.write_queue_size(effective_size);

        // Allocate physical memory for the queues.
        // Requirements:
        //  - The virtq itself is page aligned
        //  - Avail queue is 16-bit aligned
        //  - Used queue is 32-bit aligned
        // We always allocate N descriptors, even if the effective size is
        // smaller. This makes memory easier to reason about at compile time.
        let min_alloc_size = (N * core::mem::size_of::<VirtqDesc>())
            + (4 + N * core::mem::size_of::<u16>())
            + (4 + N * core::mem::size_of::<VirtqUsedElement>());
        let alloc_size = (min_alloc_size + 0xfff) & !0xfff; // round up to page size
        let (queue_area_vaddr, queue_area_paddr) = map_dma_memory(alloc_size as u32).unwrap();
        let avail_offset = (N * core::mem::size_of::<VirtqDesc>()) as u32;
        let used_offset = avail_offset + 4 + (N * core::mem::size_of::<u16>()) as u32;
        let avail_paddr = queue_area_paddr + avail_offset;
        let avail_vaddr = queue_area_vaddr + avail_offset;
        let used_paddr = queue_area_paddr + used_offset;
        let used_vaddr = queue_area_vaddr + used_offset;

        write_u64_volatile(
            &mut self.queue_desc as *mut u64 as *mut u32,
            queue_area_paddr,
        );
        write_u64_volatile(&mut self.queue_driver as *mut u64 as *mut u32, avail_paddr);
        write_u64_volatile(&mut self.queue_device as *mut u64 as *mut u32, used_paddr);
        self.enable_queue();

        Virtq::new(
            effective_size,
            queue_index,
            queue_area_vaddr as *mut VirtqDesc,
            avail_vaddr as *mut VirtqAvail<N>,
            used_vaddr as *mut VirtqUsed<N>,
        )
    }

    pub fn send_driver_ok(&mut self) {
        self.set_status(
            Self::STATUS_ACKNOWLEDGE
                | Self::STATUS_DRIVER
                | Self::STATUS_FEATURES_OK
                | Self::STATUS_DRIVER_OK,
        );
    }
}

/// Write a 32-bit value to a 64-bit field, filling the upper 32 bits with zeroes
fn write_u64_volatile(ptr: *mut u32, value: u32) {
    unsafe {
        core::ptr::write_volatile(ptr, value);
        core::ptr::write_volatile(ptr.add(1), 0);
    }
}
