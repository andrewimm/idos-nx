//! This could be made more abstract, but I'm pretty sure we'll only ever
//! support PCI

pub mod pci;

pub fn config_iterator(
    bus: u8,
    device: u8,
    function: u8,
    bars: [u32; 6],
) -> pci::VirtioConfigTypeIterator {
    pci::VirtioConfigTypeIterator::new(bus, device, function, bars)
}

pub enum VirtioConfigType {
    Unsupported,
    Common {
        base_address: u32,
        offset: u32,
        length: u32,
    },
    Notify {
        base_address: u32,
        offset: u32,
        length: u32,
        off_multiplier: u32,
    },
    Isr {
        base_address: u32,
        offset: u32,
        length: u32,
    },
    Device {
        base_address: u32,
        offset: u32,
        length: u32,
    },
}
