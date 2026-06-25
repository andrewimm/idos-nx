use alloc::vec::Vec;

use crate::bus::{
    pci::{PciBar, PciBarType, PciFunction},
    root::BusTopology,
};

use self::{core::DeviceCore, node::NodeId};

pub mod core;
pub mod identity;
pub mod node;
pub mod registry;
pub mod resource;
pub mod tree;

pub fn init_device_topology() -> Result<(), &'static str> {
    let mut core = DeviceCore::new();
    let topology = crate::bus::root::seed_initial_topology(&mut core)
        .map_err(|_| "Failed to seed initial bus topology")?;

    crate::bus::platform::enumerate_platform_devices(&mut core, topology.platform0)
        .map_err(|_| "Failed to enumerate platform devices")?;

    crate::bus::pci::enumerate_pci_host(&mut core, topology.pci0, probe_all_pci_functions)
        .map_err(|_| "Failed to enumerate PCI devices")?;

    let mut device_topology = DEVICE_TOPOLOGY.write();
    *device_topology = (core, topology);

    Ok(())
}

fn probe_all_pci_functions() -> Vec<PciFunction> {
    let mut pci_functions = Vec::new();

    for dev in crate::hardware::pci::get_bus_devices() {
        let mut bars = Vec::new();
        for bar in dev.bar.iter().flatten() {
            let bar_type = if bar.is_io() {
                PciBarType::Io
            } else {
                PciBarType::Mmio
            };

            bars.push(PciBar {
                bar_type,
                base: bar.get_address(),
                len: 0,              // TODO: actually probe the size of the BAR
                prefetchable: false, // TODO: determine if the BAR is prefetchable
            });
        }

        pci_functions.push(PciFunction {
            bus: dev.bus,
            device: dev.device,
            function: dev.function,
            vendor_id: dev.vendor_id,
            device_id: dev.device_id,
            class_code: dev.class_code,
            subclass_code: dev.subclass,
            prog_if: dev.programming_interface,
            irq: dev.irq.map(|x| x as u32),
            bars,
        })
    }

    pci_functions
}

static DEVICE_TOPOLOGY: spin::RwLock<(DeviceCore, BusTopology)> = spin::RwLock::new((
    DeviceCore::new(),
    BusTopology {
        root: NodeId::new(0),
        platform0: NodeId::new(0),
        pci0: NodeId::new(0),
    },
));
