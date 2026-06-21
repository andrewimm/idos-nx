use alloc::vec::Vec;

use crate::device::{
    core::{CreateNodeError, DeviceCore},
    identity::DeviceIdentity,
    node::{BusKind, DeviceClass, DeviceNodeSpec, NodeId, NodeKind},
};

/// BusTopology is used for exploring and constructing the initial bus tree.
/// It does not store references to any devices -- only the buses that provide
/// access to those devices.
pub struct BusTopology {
    pub root: NodeId,
    pub platform0: NodeId,
    pub pci0: NodeId,
}

fn make_root_spec() -> DeviceNodeSpec {
    DeviceNodeSpec {
        bus_kind: BusKind::Root,
        node_kind: NodeKind::Bus,
        class: DeviceClass::Unknown,
        identity: DeviceIdentity::Root,
        resources: Vec::new(),
    }
}

fn make_platform_bus_spec() -> DeviceNodeSpec {
    DeviceNodeSpec {
        bus_kind: BusKind::Platform,
        node_kind: NodeKind::Bus,
        class: DeviceClass::Unknown,
        identity: DeviceIdentity::Platform {
            compat: "platform-bus",
        },
        resources: Vec::new(),
    }
}

fn make_pci_bus_spec() -> DeviceNodeSpec {
    DeviceNodeSpec {
        bus_kind: BusKind::Pci,
        node_kind: NodeKind::Bus,
        class: DeviceClass::Unknown,
        identity: DeviceIdentity::Platform { compat: "pci-bus" },
        resources: Vec::new(),
    }
}

pub fn seed_initial_topology(core: &mut DeviceCore) -> Result<BusTopology, CreateNodeError> {
    let root = core.create_root_from_spec(make_root_spec())?;
    let platform0 = core.create_child_node(root, make_platform_bus_spec())?;
    let pci0 = core.create_child_node(root, make_pci_bus_spec())?;

    Ok(BusTopology {
        root,
        platform0,
        pci0,
    })
}
