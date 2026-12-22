use idos_api::syscall::memory::{map_memory, unmap_memory};

use super::transport::VirtioConfigType;

pub struct VirtioConfigRegion {
    pub base_address: u32,
    pub offset: u32,
    pub length: u32,
}

impl VirtioConfigRegion {
    pub fn map_region(&self) -> Option<MmioRegion> {
        let region = MmioRegion::new(self.base_address + self.offset, self.length);
        Some(region)
    }
}

/// A MmioRegion is mapped into virtual memory as long as it remains alive.
pub struct MmioRegion {
    /// The base virtual address of the mapped MMIO region.
    /// This is not guaranteed to be page aligned. We must map enough physical
    /// memory to cover from the initial physical address to addres + length
    pub base_vaddr: u32,
    pub length: u32,
}

impl MmioRegion {
    pub fn new(paddr: u32, length: u32) -> Self {
        let page_start = paddr & 0xffff_f000;
        let mapping_length = ((paddr + length + 0xfff) & 0xffff_f000) - page_start;

        let mapping = map_memory(None, mapping_length, Some(page_start)).unwrap();
        let base_vaddr = mapping + (paddr - page_start);
        Self { base_vaddr, length }
    }

    pub fn get_pointer(&self) -> *mut u8 {
        self.base_vaddr as *mut u8
    }

    pub fn as_slice(&self) -> &[u8] {
        unsafe { core::slice::from_raw_parts(self.base_vaddr as *const u8, self.length as usize) }
    }

    pub fn as_ref<T>(&self) -> &T {
        assert!(core::mem::size_of::<T>() <= self.length as usize);
        unsafe { &*(self.base_vaddr as *const T) }
    }

    pub fn as_mut_ref<T>(&mut self) -> &mut T {
        assert!(core::mem::size_of::<T>() <= self.length as usize);
        unsafe { &mut *(self.base_vaddr as *mut T) }
    }
}

impl Drop for MmioRegion {
    fn drop(&mut self) {
        // find the start of the page, and the total mapping length
        let page_start = self.base_vaddr & 0xffff_f000;
        let mapping_length = ((self.base_vaddr + self.length + 0xfff) & 0xffff_f000) - page_start;
        unmap_memory(page_start, mapping_length).unwrap();
    }
}

struct VirtioConfigBuilder {
    pub common_config: Option<VirtioConfigRegion>,
    pub notify_config: Option<VirtioConfigRegion>,
    pub notify_off_multiplier: u32,
    pub isr_config: Option<VirtioConfigRegion>,
    pub device_config: Option<VirtioConfigRegion>,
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
    pub fn from_config_iterator(iter: &mut dyn Iterator<Item = VirtioConfigType>) -> Option<Self> {
        let mut builder = VirtioConfigBuilder::new();
        for config in iter {
            match config {
                VirtioConfigType::Common {
                    base_address,
                    offset,
                    length,
                } => {
                    builder.common_config = Some(VirtioConfigRegion {
                        base_address,
                        offset,
                        length,
                    });
                }
                VirtioConfigType::Notify {
                    base_address,
                    offset,
                    length,
                    off_multiplier,
                } => {
                    builder.notify_config = Some(VirtioConfigRegion {
                        base_address,
                        offset,
                        length,
                    });
                    builder.notify_off_multiplier = off_multiplier;
                }
                VirtioConfigType::Isr {
                    base_address,
                    offset,
                    length,
                } => {
                    builder.isr_config = Some(VirtioConfigRegion {
                        base_address,
                        offset,
                        length,
                    });
                }
                VirtioConfigType::Device {
                    base_address,
                    offset,
                    length,
                } => {
                    builder.device_config = Some(VirtioConfigRegion {
                        base_address,
                        offset,
                        length,
                    });
                }
                _ => {}
            }
        }
        Self::from_builder(builder)
    }

    pub fn from_builder(builder: VirtioConfigBuilder) -> Option<Self> {
        Some(Self {
            common_config: builder.common_config.and_then(|c| c.map_region())?,
            notify_config: builder.notify_config.and_then(|c| c.map_region())?,
            notify_off_multiplier: builder.notify_off_multiplier,
            isr_config: builder.isr_config.and_then(|c| c.map_region())?,
            device_config: builder.device_config.and_then(|c| c.map_region())?,
        })
    }
}
