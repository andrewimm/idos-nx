use alloc::vec::Vec;

use super::identity::DeviceIdentity;
use super::resource::DeviceResource;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct NodeId(u32);

impl NodeId {
    pub const fn new(id: u32) -> Self {
        Self(id)
    }

    pub fn next(&self) -> Self {
        Self(self.0 + 1)
    }
}

impl Default for NodeId {
    fn default() -> Self {
        Self(0)
    }
}

impl alloc::fmt::Display for NodeId {
    fn fmt(&self, f: &mut alloc::fmt::Formatter<'_>) -> alloc::fmt::Result {
        write!(f, "Node#{}", self.0)
    }
}

impl core::ops::Add<u32> for NodeId {
    type Output = Self;

    fn add(self, rhs: u32) -> Self::Output {
        Self(self.0 + rhs)
    }
}

impl core::ops::Deref for NodeId {
    type Target = u32;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

#[derive(Debug)]
pub enum BusKind {
    Root,
    Platform,
    Pci,
}

#[derive(Debug)]
pub enum NodeKind {
    Bus,
    Device,
    Bridge,
}

#[derive(Debug)]
pub enum DeviceClass {
    Unknown,
}

pub struct DeviceNodeSpec {
    pub bus_kind: BusKind,
    pub node_kind: NodeKind,
    pub class: DeviceClass,
    pub identity: DeviceIdentity,
    pub resources: Vec<DeviceResource>,
}

pub struct DeviceNode {
    pub id: NodeId,
    pub parent: Option<NodeId>,
    pub children: Vec<NodeId>,

    pub bus_kind: BusKind,
    pub node_kind: NodeKind,
    pub class: DeviceClass,
    pub identity: DeviceIdentity,
    pub resources: Vec<DeviceResource>,

    pub bound_driver: Option<u32>,
    pub started: bool,
    pub present: bool,
}
