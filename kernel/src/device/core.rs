use alloc::string::String;

use super::{
    node::{DeviceNode, DeviceNodeSpec, NodeId},
    registry::{DeviceRegistry, RegistryError},
    tree::{self, TreeError},
};

#[derive(Debug)]
pub enum CreateNodeError {
    Registry(RegistryError),
    Tree(TreeError),
}

/// Public interface for the device tree
pub struct DeviceCore {
    registry: DeviceRegistry,
    root_id: Option<NodeId>,
}

impl DeviceCore {
    pub const fn new() -> Self {
        Self {
            registry: DeviceRegistry::new(),
            root_id: None,
        }
    }

    pub fn root_id(&self) -> Option<NodeId> {
        self.root_id
    }

    pub fn create_root_from_spec(
        &mut self,
        spec: DeviceNodeSpec,
    ) -> Result<NodeId, CreateNodeError> {
        if self.root_id.is_some() {
            return Err(CreateNodeError::Tree(TreeError::NodeAlreadyInserted));
        }

        let root_id = self
            .registry
            .create_node(spec)
            .map_err(CreateNodeError::Registry)?;

        self.root_id = Some(root_id);
        Ok(root_id)
    }

    pub fn create_child_node(
        &mut self,
        parent: NodeId,
        spec: DeviceNodeSpec,
    ) -> Result<NodeId, CreateNodeError> {
        let child_id = self
            .registry
            .create_node(spec)
            .map_err(CreateNodeError::Registry)?;

        tree::attach_child(&mut self.registry, parent, child_id).map_err(CreateNodeError::Tree)?;

        Ok(child_id)
    }

    pub fn get_node(&self, id: NodeId) -> Option<&DeviceNode> {
        self.registry.get(id)
    }

    pub fn get_node_mut(&mut self, id: NodeId) -> Option<&mut DeviceNode> {
        self.registry.get_mut(id)
    }

    // logging methods

    pub fn dump_full_tree(&self) -> Result<String, TreeError> {
        if let Some(root_id) = self.root_id {
            super::tree::dump_subtree(&self.registry, root_id)
        } else {
            Ok(String::from("<empty tree>"))
        }
    }
}
