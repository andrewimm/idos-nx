use core::arch::asm;

use idos_api::syscall::memory::{map_memory, unmap_memory};

pub fn port_io_read_u32(port: u16) -> u32 {
    let value: u32;
    unsafe {
        asm!(
            "in eax, dx",
            out("eax") value,
            in("dx") port,
        );
    }
    value
}

pub fn port_io_write_u32(port: u16, value: u32) {
    unsafe {
        asm!(
            "out dx, eax",
            in("eax") value,
            in("dx") port,
        );
    }
}

pub fn read_config_u32(bus: u8, device: u8, function: u8, offset: u8) -> u32 {
    let config_address = 0x80000000 | // enable
        ((bus as u32) << 16) |
        ((device as u32) << 11) |
        ((function as u32) << 8) |
        ((offset as u32) & 0xfc);

    port_io_write_u32(0xcf8, config_address);
    port_io_read_u32(0xcfc)
}

pub fn read_capability(bus: u8, device: u8, function: u8, pointer: u8) -> (VirtioConfig, u8) {
    let mut config_value = read_config_u32(bus, device, function, pointer);
    let cap_id = config_value as u8;
    let next_ptr = (config_value >> 8) as u8;
    if cap_id != 9 {
        return (VirtioConfig::None, next_ptr);
    }
    let cap_len = (config_value >> 16) as u8;
    let cap_type = (config_value >> 24) as u8;

    config_value = read_config_u32(bus, device, function, pointer + 4);
    let bar = config_value as u8;

    let offset = read_config_u32(bus, device, function, pointer + 8);
    let length = read_config_u32(bus, device, function, pointer + 12);

    match cap_type {
        1 => (
            VirtioConfig::Common {
                bar,
                offset,
                length,
            },
            next_ptr,
        ),
        2 => {
            let off_multiplier = if cap_len > 16 {
                read_config_u32(bus, device, function, pointer + 16)
            } else {
                0
            };
            (
                VirtioConfig::Notify {
                    bar,
                    offset,
                    length,
                    off_multiplier,
                },
                next_ptr,
            )
        }
        3 => (
            VirtioConfig::Isr {
                bar,
                offset,
                length,
            },
            next_ptr,
        ),
        4 => (
            VirtioConfig::Device {
                bar,
                offset,
                length,
            },
            next_ptr,
        ),
        5 => (
            VirtioConfig::Pci {
                bar,
                offset,
                length,
            },
            next_ptr,
        ),
        _ => (VirtioConfig::None, next_ptr),
    }
}

pub enum VirtioConfig {
    None,
    Common {
        bar: u8,
        offset: u32,
        length: u32,
    },
    Notify {
        bar: u8,
        offset: u32,
        length: u32,
        off_multiplier: u32,
    },
    Isr {
        bar: u8,
        offset: u32,
        length: u32,
    },
    Device {
        bar: u8,
        offset: u32,
        length: u32,
    },
    Pci {
        bar: u8,
        offset: u32,
        length: u32,
    },
}

pub struct VirtioConfigIterator {
    bus: u8,
    device: u8,
    function: u8,
    next_ptr: u8,
}

impl VirtioConfigIterator {
    pub fn new(bus: u8, device: u8, function: u8) -> Self {
        let first_ptr = read_config_u32(bus, device, function, 0x34) as u8;
        VirtioConfigIterator {
            bus,
            device,
            function,
            next_ptr: first_ptr,
        }
    }
}

impl Iterator for VirtioConfigIterator {
    type Item = VirtioConfig;

    fn next(&mut self) -> Option<Self::Item> {
        if self.next_ptr == 0 {
            return None;
        }
        let (config, next_ptr) =
            read_capability(self.bus, self.device, self.function, self.next_ptr);
        self.next_ptr = next_ptr;
        Some(config)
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
        let mapping_length = (self.base_vaddr + self.length + 0xfff) & 0xffff_f000 - page_start;
        unmap_memory(page_start, mapping_length).unwrap();
    }
}
