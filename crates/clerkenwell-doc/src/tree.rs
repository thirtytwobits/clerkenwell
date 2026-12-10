//! A tree's items, read from and written to a movable tree container.
//!
//! Each node of the container holds one item's identity. An item is the node
//! that holds its identity. Where two writers each created a node for one
//! identity, the item is the first of those nodes, an ancestor before its
//! descendants and siblings in their order, and the item's children are the
//! items whose nodes are children of that node, followed by those of each
//! other node that holds the identity, in the same order.

use std::collections::{HashMap, HashSet};

use crate::changes::kept_in_order;

use loro::{LoroTree, LoroValue, TreeID, TreeParentId, ValueOrContainer};

/// The key of a node's metadata that holds its item's identity.
const IDENTITY_KEY: &str = "id";

/// An item's identity and the identity of its parent, or none for a root item.
pub(crate) type Place = (String, Option<String>);

/// The items a tree container holds, by identity.
struct Items {
    /// The node that is each item.
    node: HashMap<String, TreeID>,
    /// Every node that holds an identity, with the identity: an ancestor
    /// before its descendants and siblings in their order.
    walk: Vec<(TreeID, String)>,
    /// Every node that holds each item's identity, the item's own first.
    nodes: HashMap<String, Vec<TreeID>>,
    /// The node each item's node is a child of, or none for a root node.
    holder: HashMap<String, Option<TreeID>>,
    /// The items whose nodes are children of each node, and of no node for
    /// the root nodes, in order.
    held: HashMap<Option<TreeID>, Vec<String>>,
}

impl Items {
    fn read(tree: &LoroTree) -> Self {
        let mut items = Items {
            node: HashMap::new(),
            walk: Vec::new(),
            nodes: HashMap::new(),
            holder: HashMap::new(),
            held: HashMap::new(),
        };
        // A node that holds no identity is no item, and neither is any node
        // beneath it.
        let mut pending: Vec<(TreeID, Option<TreeID>)> = children_of(tree, TreeParentId::Root)
            .into_iter()
            .rev()
            .map(|node| (node, None))
            .collect();
        while let Some((node, holder)) = pending.pop() {
            let Some(identity) = identity_of(tree, node) else {
                continue;
            };
            pending.extend(
                children_of(tree, TreeParentId::Node(node))
                    .into_iter()
                    .rev()
                    .map(|child| (child, Some(node))),
            );
            if !items.node.contains_key(&identity) {
                items.node.insert(identity.clone(), node);
                items.holder.insert(identity.clone(), holder);
                items.held.entry(holder).or_default().push(identity.clone());
            }
            items.nodes.entry(identity.clone()).or_default().push(node);
            items.walk.push((node, identity));
        }
        items
    }

    /// The items whose nodes are children of `holder`, in order.
    fn held(&self, holder: Option<TreeID>) -> &[String] {
        self.held.get(&holder).map_or(&[], Vec::as_slice)
    }

    /// Records that the node of `identity` is the child of `holder` that
    /// follows the node of `previous`, or its first child.
    fn place(&mut self, identity: &str, holder: Option<TreeID>, previous: Option<&str>) {
        if let Some(siblings) = self
            .holder
            .get(identity)
            .and_then(|held_by| self.held.get_mut(held_by))
        {
            siblings.retain(|sibling| sibling != identity);
        }
        let siblings = self.held.entry(holder).or_default();
        let index = previous.map_or(0, |previous| {
            1 + siblings
                .iter()
                .position(|sibling| sibling == previous)
                .expect("the previous sibling was placed under the same node")
        });
        siblings.insert(index, identity.to_owned());
        self.holder.insert(identity.to_owned(), holder);
    }
}

/// The items of `tree`: an item before the items beneath it, and the children
/// of one item in their order.
pub(crate) fn places(tree: &LoroTree) -> Vec<Place> {
    let items = Items::read(tree);
    let children = |parent: &Option<String>| -> Vec<Place> {
        let nodes: Vec<Option<TreeID>> = match parent {
            Some(parent) => items.nodes[parent].iter().copied().map(Some).collect(),
            None => vec![None],
        };
        nodes
            .into_iter()
            .flat_map(|node| items.held(node))
            .map(|child| (child.clone(), parent.clone()))
            .collect()
    };
    let mut places = Vec::new();
    let mut pending = children(&None);
    pending.reverse();
    while let Some(place) = pending.pop() {
        pending.extend(children(&Some(place.0.clone())).into_iter().rev());
        places.push(place);
    }
    places
}

/// Rewrites `tree` to hold the items of `desired`, each beneath the parent it
/// names and the children of one parent in the order `desired` lists them.
/// The caller has checked that every parent `desired` names is an item of it
/// and that no item is its own ancestor.
///
/// An item whose node is a child of its parent's node, and that keeps its
/// place among the siblings it keeps, is left alone; any other item is created
/// or moved once, with the items beneath it; and every node of an item
/// `desired` leaves out is deleted. A concurrent writer's change to an item
/// this write leaves alone survives the merge.
pub(crate) fn write(tree: &LoroTree, desired: &[Place]) -> Result<(), loro::LoroError> {
    let mut items = Items::read(tree);
    let mut wanted: HashMap<Option<&str>, Vec<&str>> = HashMap::new();
    for (identity, parent) in desired {
        wanted.entry(parent.as_deref()).or_default().push(identity);
    }

    // A parent before its children. Every item above the parent is then a
    // child of its own parent's node, so the parent's node is beneath no node
    // of an item that is still to move beneath it.
    let mut parents: Vec<Option<&str>> = vec![None];
    let mut next = 0;
    while next < parents.len() {
        let parent = parents[next];
        next += 1;
        let Some(children) = wanted.get(&parent) else {
            continue;
        };
        parents.extend(children.iter().copied().map(Some));

        let holder = parent.map(|parent| items.node[parent]);
        let held: Vec<&str> = items.held(holder).iter().map(String::as_str).collect();
        let kept = kept_in_order(&held, children);
        let mut previous: Option<&str> = None;
        for identity in children.iter().copied() {
            if !kept.contains(identity) {
                let anchor = match previous {
                    Some(previous) => Some((items.node[previous], Side::After)),
                    None => items
                        .held(holder)
                        .iter()
                        .find(|sibling| sibling.as_str() != identity)
                        .map(|first| (items.node[first], Side::Before)),
                };
                match items.node.get(identity).copied() {
                    Some(node) => move_node(tree, node, holder, anchor)?,
                    None => {
                        let node = create_node(tree, holder, anchor)?;
                        tree.get_meta(node)?.insert(IDENTITY_KEY, identity)?;
                        items.node.insert(identity.to_owned(), node);
                    }
                }
                items.place(identity, holder, previous);
            }
            previous = Some(identity);
        }
    }

    let remaining: HashSet<&str> = desired
        .iter()
        .map(|(identity, _)| identity.as_str())
        .collect();
    for (node, identity) in &items.walk {
        // A node beneath one this loop has deleted is deleted with it.
        if !remaining.contains(identity.as_str()) && !tree.is_node_deleted(node)? {
            tree.delete(*node)?;
        }
    }
    Ok(())
}

/// The side of a sibling a node takes.
#[derive(Clone, Copy)]
enum Side {
    Before,
    After,
}

/// Moves `node` beside the sibling `anchor` names, or, with no sibling, to be
/// the only item whose node is a child of `holder`.
fn move_node(
    tree: &LoroTree,
    node: TreeID,
    holder: Option<TreeID>,
    anchor: Option<(TreeID, Side)>,
) -> Result<(), loro::LoroError> {
    match anchor {
        Some((sibling, Side::After)) => tree.mov_after(node, sibling),
        Some((sibling, Side::Before)) => tree.mov_before(node, sibling),
        None => tree.mov(node, parent_id(holder)),
    }
}

/// Creates a child of `holder` beside the sibling `anchor` names, or, with no
/// sibling, as the only item whose node is a child of `holder`.
fn create_node(
    tree: &LoroTree,
    holder: Option<TreeID>,
    anchor: Option<(TreeID, Side)>,
) -> Result<TreeID, loro::LoroError> {
    let Some((sibling, side)) = anchor else {
        return tree.create(parent_id(holder));
    };
    let index = children_of(tree, parent_id(holder))
        .iter()
        .position(|child| *child == sibling)
        .expect("a sibling's node is a child of the node that holds it");
    tree.create_at(
        parent_id(holder),
        match side {
            Side::Before => index,
            Side::After => index + 1,
        },
    )
}

fn parent_id(holder: Option<TreeID>) -> TreeParentId {
    holder.map_or(TreeParentId::Root, TreeParentId::Node)
}

fn children_of(tree: &LoroTree, parent: TreeParentId) -> Vec<TreeID> {
    tree.children(parent).unwrap_or_default()
}

fn identity_of(tree: &LoroTree, node: TreeID) -> Option<String> {
    match tree.get_meta(node).ok()?.get(IDENTITY_KEY)? {
        ValueOrContainer::Value(LoroValue::String(identity)) if !identity.is_empty() => {
            Some((*identity).clone())
        }
        _ => None,
    }
}
