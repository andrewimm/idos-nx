pub enum DeviceResource {
    IoPort {
        base: u16,
        len: u16,
    },
    Mmio {
        base: u32,
        len: u32,
        prefetchable: bool,
    },
    Irq {
        vector: u32,
    },
}
