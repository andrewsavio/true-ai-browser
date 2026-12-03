//! Snapshot-scoped action references.

use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

use crate::classifier::{Role, SemanticNode};
use crate::dom::NodeId;
use crate::snapshot::SemanticSnapshot;
use crate::token_counter::count_tokens;
use crate::{BrowserError, Result};

#[derive(Default)]
pub(crate) struct RefManager {
    generation: u64,
    stamp: Option<(u64, u64)>,
    targets: HashMap<String, NodeId>,
}

impl RefManager {
    pub(crate) fn clear(&mut self) {
        self.stamp = None;
        self.targets.clear();
    }

    pub(crate) fn resolve(&self, reference: &str, snapshot: &SemanticSnapshot) -> Option<NodeId> {
        if self.stamp != Some((snapshot.document_id(), snapshot.revision())) {
            return None;
        }
        self.targets.get(reference).copied()
    }

    pub(crate) fn issue(&mut self, snapshot: &SemanticSnapshot, context: usize) -> Result<Value> {
        self.clear();
        self.generation = self
            .generation
            .checked_add(1)
            .ok_or_else(|| BrowserError::invalid_input("reference generations exhausted"))?;
        let encoded = snapshot.encode(context)?;
        let mut payload: Value = serde_json::from_str(&encoded.json)?;
        let mut candidates = HashMap::new();
        let available: HashSet<_> = snapshot
            .nodes()
            .iter()
            .filter(|node| can_click(node) || can_type(node))
            .map(|node| node.id)
            .collect();
        for (index, row) in rows(&mut payload)?.iter_mut().enumerate() {
            let Some(id) = node_id(row).filter(|id| available.contains(id)) else {
                continue;
            };
            let reference = format!("r{}_{}", self.generation, index);
            row["ref"] = json!(reference);
            candidates.insert(reference, id);
        }
        while count_tokens(&serde_json::to_string(&payload)?) > encoded.budget {
            let entries = rows(&mut payload)?;
            let index = entries
                .iter()
                .rposition(|row| row.get("ref").is_none())
                .or_else(|| entries.len().checked_sub(1))
                .ok_or_else(|| {
                    BrowserError::invalid_input("snapshot budget cannot fit reference metadata")
                })?;
            let removed = entries.remove(index);
            let removed_id = node_id(&removed);
            if let Some(reference) = removed.get("ref").and_then(Value::as_str) {
                candidates.remove(reference);
            }
            for child in entries {
                if removed_id.is_some_and(|id| child["parent"].as_u64() == Some(id as u64)) {
                    if let Some(parent) = removed.get("parent") {
                        child["parent"] = parent.clone();
                    } else if let Some(object) = child.as_object_mut() {
                        object.remove("parent");
                    }
                }
            }
            payload["truncated"] = json!(true);
        }
        self.stamp = Some((snapshot.document_id(), snapshot.revision()));
        self.targets = candidates;
        Ok(payload)
    }
}

fn rows(payload: &mut Value) -> Result<&mut Vec<Value>> {
    payload["nodes"]
        .as_array_mut()
        .ok_or_else(|| BrowserError::invalid_input("snapshot nodes are missing"))
}

fn node_id(row: &Value) -> Option<NodeId> {
    row["id"].as_u64().and_then(|id| usize::try_from(id).ok())
}

pub(crate) fn can_click(node: &SemanticNode) -> bool {
    !node.state.disabled
        && matches!(
            node.role,
            Role::Link | Role::Button | Role::Checkbox | Role::Radio | Role::Tab
        )
}

pub(crate) fn can_type(node: &SemanticNode) -> bool {
    !node.state.disabled && matches!(node.role, Role::Textbox | Role::Searchbox)
}
