//! Typed semantic deltas encoded as Postcard in the core.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::{Deserialize, Serialize};

use crate::classifier::{PageSemantics, SemanticNode};
use crate::dom::NodeId;
use crate::snapshot::{CanvasReading, SemanticSnapshot};
use crate::{BrowserError, Result};

const MAX_DIFF_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BinaryDiff(Vec<u8>);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotDiff {
    Reset(SemanticSnapshot),
    Delta(Delta),
}

#[derive(Serialize)]
struct WireDiff {
    untrusted_page_data: bool,
    diff: SnapshotDiff,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Delta {
    pub document_id: u64,
    pub from_revision: u64,
    pub to_revision: u64,
    pub page: Option<PageSemantics>,
    pub changes: Vec<NodeChange>,
    pub sibling_orders: Vec<SiblingOrder>,
    pub ocr: Option<Vec<CanvasReading>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeChange {
    Added(SemanticNode),
    Removed(NodeId),
    Updated(SemanticNode),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SiblingOrder {
    pub parent: Option<NodeId>,
    pub children: Vec<NodeId>,
}

impl BinaryDiff {
    /// Compares canonical snapshots before token-budget pruning.
    pub fn between(before: &SemanticSnapshot, after: &SemanticSnapshot) -> Result<Self> {
        let diff = if before.document_id != after.document_id {
            SnapshotDiff::Reset(after.clone())
        } else {
            if before.revision > after.revision {
                return Err(BrowserError::invalid_input(
                    "snapshot revisions are out of order",
                ));
            }
            SnapshotDiff::Delta(Delta::between(before, after))
        };
        let bytes = postcard::to_allocvec(&diff).map_err(diff_error)?;
        if bytes.len() > MAX_DIFF_BYTES {
            return Err(BrowserError::invalid_input(
                "binary snapshot diff exceeds 32 MiB",
            ));
        }
        Ok(Self(bytes))
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn decode(&self) -> Result<SnapshotDiff> {
        postcard::from_bytes(&self.0).map_err(diff_error)
    }

    /// Serializes page-derived strings only inside a marked envelope.
    pub fn to_json(&self) -> Result<String> {
        Ok(serde_json::to_string(&WireDiff {
            untrusted_page_data: true,
            diff: self.decode()?,
        })?)
    }

    pub fn apply(&self, before: &SemanticSnapshot) -> Result<SemanticSnapshot> {
        match self.decode()? {
            SnapshotDiff::Reset(snapshot) => Ok(snapshot),
            SnapshotDiff::Delta(delta) => delta.apply(before),
        }
    }
}

impl Delta {
    fn between(before: &SemanticSnapshot, after: &SemanticSnapshot) -> Self {
        let old: HashMap<_, _> = before.nodes.iter().map(|node| (node.id, node)).collect();
        let new: HashMap<_, _> = after.nodes.iter().map(|node| (node.id, node)).collect();
        let mut changes: Vec<_> = before
            .nodes
            .iter()
            .filter(|node| !new.contains_key(&node.id))
            .map(|node| NodeChange::Removed(node.id))
            .collect();
        for node in &after.nodes {
            match old.get(&node.id) {
                None => changes.push(NodeChange::Added(node.clone())),
                Some(previous) if *previous != node => {
                    changes.push(NodeChange::Updated(node.clone()))
                }
                _ => {}
            }
        }
        let old_order = child_order(&before.nodes);
        let new_order = child_order(&after.nodes);
        let parents: BTreeSet<_> = old_order.keys().chain(new_order.keys()).copied().collect();
        let sibling_orders = parents
            .into_iter()
            .filter_map(|parent| {
                let old = old_order
                    .get(&parent)
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                let new = new_order
                    .get(&parent)
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                (old != new).then(|| SiblingOrder {
                    parent,
                    children: new.to_vec(),
                })
            })
            .collect();
        Self {
            document_id: before.document_id,
            from_revision: before.revision,
            to_revision: after.revision,
            page: (before.page != after.page).then(|| after.page.clone()),
            changes,
            sibling_orders,
            ocr: (before.ocr != after.ocr).then(|| after.ocr.clone()),
        }
    }

    fn apply(self, before: &SemanticSnapshot) -> Result<SemanticSnapshot> {
        if before.document_id != self.document_id || before.revision != self.from_revision {
            return Err(BrowserError::invalid_input(
                "snapshot does not match the delta base",
            ));
        }
        let mut nodes: HashMap<_, _> = before
            .nodes
            .iter()
            .cloned()
            .map(|node| (node.id, node))
            .collect();
        let mut orders = child_order(&before.nodes);
        for change in self.changes {
            match change {
                NodeChange::Removed(id) => {
                    nodes.remove(&id);
                }
                NodeChange::Added(node) | NodeChange::Updated(node) => {
                    nodes.insert(node.id, node);
                }
            }
        }
        for order in self.sibling_orders {
            orders.insert(order.parent, order.children);
        }
        let mut sorted = Vec::with_capacity(nodes.len());
        let mut pending: Vec<_> = orders
            .remove(&None)
            .unwrap_or_default()
            .into_iter()
            .rev()
            .map(|id| (id, None))
            .collect();
        while let Some((id, parent)) = pending.pop() {
            let node = nodes.remove(&id).ok_or_else(invalid_tree)?;
            if node.parent != parent {
                return Err(invalid_tree());
            }
            sorted.push(node);
            pending.extend(
                orders
                    .remove(&Some(id))
                    .unwrap_or_default()
                    .into_iter()
                    .rev()
                    .map(|child| (child, Some(id))),
            );
        }
        if !nodes.is_empty() {
            return Err(invalid_tree());
        }
        Ok(SemanticSnapshot {
            document_id: self.document_id,
            revision: self.to_revision,
            page: self.page.unwrap_or_else(|| before.page.clone()),
            nodes: sorted,
            ocr: self.ocr.unwrap_or_else(|| before.ocr.clone()),
        })
    }
}

fn child_order(nodes: &[SemanticNode]) -> BTreeMap<Option<NodeId>, Vec<NodeId>> {
    let mut orders: BTreeMap<Option<NodeId>, Vec<NodeId>> = BTreeMap::new();
    for node in nodes {
        orders.entry(node.parent).or_default().push(node.id);
    }
    orders
}

fn invalid_tree() -> BrowserError {
    BrowserError::invalid_input("binary diff produced an inconsistent semantic tree")
}

fn diff_error(error: postcard::Error) -> BrowserError {
    BrowserError::invalid_input(format!("binary snapshot diff: {error}"))
}
