use alloc::format;
use alloc::string::String;

use super::node::{DeviceNode, NodeId};
use super::registry::DeviceRegistry;

#[derive(Debug)]
pub enum TreeError {
    CircularReference,
    NodeNotFound,
    NodeAlreadyInserted,
}

pub fn attach_child(
    registry: &mut DeviceRegistry,
    parent_id: NodeId,
    child_id: NodeId,
) -> Result<(), TreeError> {
    if parent_id == child_id {
        return Err(TreeError::CircularReference);
    }

    if !registry.contains(parent_id) || !registry.contains(child_id) {
        return Err(TreeError::NodeNotFound);
    }

    if would_create_cycle(registry, parent_id, child_id) {
        return Err(TreeError::CircularReference);
    }

    {
        let child_node = registry.get_mut(child_id).unwrap();
        if child_node.parent.is_some() {
            return Err(TreeError::NodeAlreadyInserted);
        }
        child_node.parent = Some(parent_id);
    }
    {
        let parent_node = registry.get_mut(parent_id).unwrap();
        if parent_node.children.contains(&child_id) {
            // silently succeed, we get the same end state. This isn't an error
            return Ok(());
        }
        parent_node.children.push(child_id);
    }

    Ok(())
}

/// Helper function to detect potential cycles. We build the tree top-down, so
/// we only need to check if a potential child is an ancestor of the parent.
fn would_create_cycle(registry: &DeviceRegistry, parent_id: NodeId, child_id: NodeId) -> bool {
    let mut current_id = Some(parent_id);

    while let Some(id) = current_id {
        if id == child_id {
            return true;
        }
        current_id = registry.get(id).and_then(|node| node.parent);
    }

    false
}

pub fn dump_subtree(registry: &DeviceRegistry, root_id: NodeId) -> Result<String, TreeError> {
    if !registry.contains(root_id) {
        return Err(TreeError::NodeNotFound);
    }

    let mut out = String::new();
    render_subtree(registry, root_id, "", true, &mut out)?;
    Ok(out)
}

fn render_subtree(
    registry: &DeviceRegistry,
    node_id: NodeId,
    prefix: &str,
    is_last: bool,
    out: &mut String,
) -> Result<(), TreeError> {
    let node = registry.get(node_id).ok_or(TreeError::NodeNotFound)?;
    if prefix.is_empty() {
        out.push_str(&format!(
            "{}: {:?} {:?}\n",
            node.id, node.node_kind, node.identity
        ));
    } else {
        let connector = if is_last { "'-- " } else { "|-- " };
        out.push_str(&format!(
            "{}{}{}: {:?} {:?}\n",
            prefix, connector, node.id, node.node_kind, node.identity
        ));
    }

    let next_prefix = if is_last {
        format!("{}    ", prefix)
    } else {
        format!("{}│   ", prefix)
    };

    let children = node.children.clone();
    let last_index = children.len().saturating_sub(1);
    for (i, child_id) in children.into_iter().enumerate() {
        let is_last_child = i == last_index;
        render_subtree(registry, child_id, &next_prefix, is_last_child, out)?;
    }

    Ok(())
}
