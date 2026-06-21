//! The "platform" bus contains hardwired and firmware-described devices.
//! In the case of PCs, these are the chips wired directly into the CPU:
//! UART, RTC, etc.

use alloc::vec;
use alloc::vec::Vec;

use crate::device::identity::DeviceIdentity;
use crate::device::node::{BusKind, DeviceClass, NodeKind};
use crate::device::resource::DeviceResource;
use crate::device::{
    core::{CreateNodeError, DeviceCore},
    node::{DeviceNodeSpec, NodeId},
};

/// Publish all available devices, returning a list of their node IDs
pub fn enumerate_platform_devices(
    core: &mut DeviceCore,
    platform_bus: NodeId,
) -> Result<Vec<NodeId>, CreateNodeError> {
    let mut nodes = Vec::new();

    nodes.push(publish_uart(core, platform_bus, 0x3f8, 4)?);
    nodes.push(publish_uart(core, platform_bus, 0x2f8, 3)?);

    Ok(nodes)
}

fn make_uart_spec(io_base: u16, irq: u32) -> DeviceNodeSpec {
    DeviceNodeSpec {
        bus_kind: BusKind::Platform,
        node_kind: NodeKind::Device,
        class: DeviceClass::Unknown,
        identity: DeviceIdentity::Platform { compat: "16550a" },
        resources: vec![
            DeviceResource::IoPort {
                base: io_base,
                len: 8,
            },
            DeviceResource::Irq { vector: irq },
        ],
    }
}

fn publish_uart(
    core: &mut DeviceCore,
    platform_bus: NodeId,
    io_base: u16,
    irq: u32,
) -> Result<NodeId, CreateNodeError> {
    let spec = make_uart_spec(io_base, irq);
    core.create_child_node(platform_bus, spec)
}
