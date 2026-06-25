use alloc::{collections::BTreeMap, vec::Vec};

use super::node::{DeviceNode, DeviceNodeSpec, NodeId};

#[derive(Debug)]
pub enum RegistryError {
    NodeAlreadyExists,
    NodeNotFound,
}

/// The `DeviceRegistry` is a central store for all device nodes. It handles
/// Id allocation and stores nodes for lookup by Id.
pub struct DeviceRegistry {
    next_id: NodeId,
    nodes: BTreeMap<NodeId, DeviceNode>,
}

impl DeviceRegistry {
    pub const fn new() -> Self {
        Self {
            next_id: NodeId::new(1),
            nodes: BTreeMap::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn contains(&self, id: NodeId) -> bool {
        self.nodes.contains_key(&id)
    }

    fn allocate_id(&mut self) -> NodeId {
        let id = self.next_id;
        self.next_id = self.next_id.next();
        id
    }

    pub fn create_node(&mut self, spec: DeviceNodeSpec) -> Result<NodeId, RegistryError> {
        let id = self.allocate_id();
        let node = DeviceNode {
            id,
            parent: None,
            children: Vec::new(),
            bus_kind: spec.bus_kind,
            node_kind: spec.node_kind,
            class: spec.class,
            identity: spec.identity,
            resources: spec.resources,
            bound_driver: None,
            started: false,
            present: true,
        };

        self.insert(node)?;
        Ok(id)
    }

    /// Manually insert a node
    pub fn insert(&mut self, node: DeviceNode) -> Result<(), RegistryError> {
        self.nodes
            .try_insert(node.id, node)
            .map(|_| ())
            .map_err(|_| RegistryError::NodeAlreadyExists)
    }

    pub fn get(&self, id: NodeId) -> Option<&DeviceNode> {
        self.nodes.get(&id)
    }

    pub fn get_mut(&mut self, id: NodeId) -> Option<&mut DeviceNode> {
        self.nodes.get_mut(&id)
    }

    pub fn remove(&mut self, id: NodeId) -> Result<DeviceNode, RegistryError> {
        self.nodes.remove(&id).ok_or(RegistryError::NodeNotFound)
    }

    pub fn node_ids(&self) -> Vec<NodeId> {
        self.nodes.keys().copied().collect()
    }
}
