use super::VirtioConfigType;
use core::arch::asm;

fn port_io_read_u32(port: u16) -> u32 {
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

fn port_io_write_u32(port: u16, value: u32) {
    unsafe {
        asm!(
            "out dx, eax",
            in("eax") value,
            in("dx") port,
        );
    }
}

fn read_config_u32(bus: u8, device: u8, function: u8, offset: u8) -> u32 {
    let config_address = 0x80000000 | // enable
        ((bus as u32) << 16) |
        ((device as u32) << 11) |
        ((function as u32) << 8) |
        ((offset as u32) & 0xfc);

    port_io_write_u32(0xcf8, config_address);
    port_io_read_u32(0xcfc)
}

fn read_capability(
    bus: u8,
    device: u8,
    function: u8,
    pointer: u8,
    bars: &[u32; 6],
) -> (VirtioConfigType, u8) {
    let mut config_value = read_config_u32(bus, device, function, pointer);
    let cap_id = config_value as u8;
    let next_ptr = (config_value >> 8) as u8;
    if cap_id != 9 {
        return (VirtioConfigType::Unsupported, next_ptr);
    }
    let cap_len = (config_value >> 16) as u8;
    let cap_type = (config_value >> 24) as u8;

    config_value = read_config_u32(bus, device, function, pointer + 4);
    let base_address = {
        let bar_value = bars.get(config_value as usize).copied().unwrap_or(0);
        if (bar_value & 0x1) == 0 {
            bar_value & 0xffff_fff0
        } else {
            panic!("IO space BARs are not supported");
        }
    };
    let offset = read_config_u32(bus, device, function, pointer + 8);
    let length = read_config_u32(bus, device, function, pointer + 12);

    match cap_type {
        1 => (
            VirtioConfigType::Common {
                base_address,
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
                VirtioConfigType::Notify {
                    base_address,
                    offset,
                    length,
                    off_multiplier,
                },
                next_ptr,
            )
        }
        3 => (
            VirtioConfigType::Isr {
                base_address,
                offset,
                length,
            },
            next_ptr,
        ),
        4 => (
            VirtioConfigType::Device {
                base_address,
                offset,
                length,
            },
            next_ptr,
        ),
        _ => (VirtioConfigType::Unsupported, next_ptr),
    }
}

pub struct VirtioConfigTypeIterator {
    bus: u8,
    device: u8,
    function: u8,
    bars: [u32; 6],
    next_ptr: u8,
}

impl VirtioConfigTypeIterator {
    pub fn new(bus: u8, device: u8, function: u8, bars: [u32; 6]) -> Self {
        let first_ptr = read_config_u32(bus, device, function, 0x34) as u8;
        VirtioConfigTypeIterator {
            bus,
            device,
            function,
            bars,
            next_ptr: first_ptr,
        }
    }
}

impl Iterator for VirtioConfigTypeIterator {
    type Item = VirtioConfigType;

    fn next(&mut self) -> Option<Self::Item> {
        if self.next_ptr == 0 {
            return None;
        }
        let (config, next_ptr) = read_capability(
            self.bus,
            self.device,
            self.function,
            self.next_ptr,
            &self.bars,
        );
        self.next_ptr = next_ptr;
        Some(config)
    }
}
