use alloc::vec::Vec;

use crate::device::{
    core::{CreateNodeError, DeviceCore},
    identity::DeviceIdentity,
    node::{BusKind, DeviceClass, DeviceNodeSpec, NodeId, NodeKind},
    resource::DeviceResource,
};

pub enum PciBarType {
    Io,
    Mmio,
}

pub struct PciBar {
    pub bar_type: PciBarType,
    pub base: u32,
    pub len: u32,
    pub prefetchable: bool,
}

pub struct PciFunction {
    pub bus: u8,
    pub device: u8,
    pub function: u8,

    pub vendor_id: u16,
    pub device_id: u16,

    pub class_code: u8,
    pub subclass_code: u8,
    pub prog_if: u8,

    pub irq: Option<u32>,
    pub bars: Vec<PciBar>,
}

impl PciFunction {
    pub fn get_device_class(&self) -> DeviceClass {
        DeviceClass::Unknown
    }

    pub fn get_node_kind(&self) -> NodeKind {
        match (self.class_code, self.subclass_code) {
            (0x06, 0x04) => NodeKind::Bridge,
            _ => NodeKind::Device,
        }
    }

    pub fn get_device_resources(&self) -> Vec<DeviceResource> {
        let mut resources = Vec::new();

        for bar in &self.bars {
            match bar.bar_type {
                PciBarType::Io => resources.push(DeviceResource::IoPort {
                    base: bar.base as u16,
                    len: bar.len as u16,
                }),
                PciBarType::Mmio => resources.push(DeviceResource::Mmio {
                    base: bar.base,
                    len: bar.len,
                    prefetchable: bar.prefetchable,
                }),
            }
        }

        if let Some(irq) = self.irq {
            resources.push(crate::device::resource::DeviceResource::Irq { vector: irq });
        }

        resources
    }
}

pub fn make_pci_function_spec(func: &PciFunction) -> DeviceNodeSpec {
    DeviceNodeSpec {
        bus_kind: BusKind::Pci,
        node_kind: func.get_node_kind(),
        class: func.get_device_class(),
        identity: DeviceIdentity::Pci {
            bus: func.bus,
            device: func.device,
            function: func.function,
            vendor_id: func.vendor_id,
            device_id: func.device_id,
            class_code: func.class_code,
            subclass_code: func.subclass_code,
            prog_if: func.prog_if,
        },
        resources: func.get_device_resources(),
    }
}

pub fn publish_pci_function(
    core: &mut DeviceCore,
    parent_bus: NodeId,
    info: &PciFunction,
) -> Result<NodeId, CreateNodeError> {
    let spec = make_pci_function_spec(info);
    core.create_child_node(parent_bus, spec)
}

pub fn enumerate_pci_host<F>(
    core: &mut DeviceCore,
    pci_bus: NodeId,
    probe_functions: F,
) -> Result<Vec<NodeId>, CreateNodeError>
where
    F: FnOnce() -> Vec<PciFunction>,
{
    let mut nodes = Vec::new();

    for func in probe_functions() {
        let node_id = publish_pci_function(core, pci_bus, &func)?;
        nodes.push(node_id);
    }

    Ok(nodes)
}
