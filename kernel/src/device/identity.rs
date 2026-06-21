pub enum DeviceIdentity {
    Root,
    Platform {
        compat: &'static str,
    },
    //Acpi {},
    Pci {
        bus: u8,
        device: u8,
        function: u8,
        vendor_id: u16,
        device_id: u16,
        class_code: u8,
        subclass_code: u8,
        prog_if: u8,
    },
    // Usb {}
}

impl alloc::fmt::Debug for DeviceIdentity {
    fn fmt(&self, f: &mut alloc::fmt::Formatter<'_>) -> alloc::fmt::Result {
        match self {
            DeviceIdentity::Root => write!(f, "Root"),
            DeviceIdentity::Platform { compat } => write!(f, "Platform {{ compat: {} }}", compat),
            DeviceIdentity::Pci {
                bus,
                device,
                function,
                vendor_id,
                device_id,
                class_code,
                subclass_code,
                prog_if,
            } => write!(
                f,
                "Pci {{ bus: {}, device: {}, function: {}, vendor_id: {:04x}, device_id: {:04x}, class_code: {:02x}, subclass_code: {:02x}, prog_if: {:02x} }}",
                bus, device, function, vendor_id, device_id, class_code, subclass_code, prog_if
            ),
        }
    }
}
