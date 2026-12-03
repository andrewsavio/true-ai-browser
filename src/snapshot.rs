//! Agent-facing snapshots with a strict serialized token budget.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::classifier::{self, ConfidenceFlag, ElementState, PageSemantics, Role, SemanticNode};
use crate::dom::{Dom, NodeId};
use crate::token_counter::{count_tokens, snapshot_budget};
use crate::{BrowserError, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Handoff {
    Captcha,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanvasReading {
    pub(crate) node: NodeId,
    pub(crate) text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticSnapshot {
    pub(crate) document_id: u64,
    pub(crate) revision: u64,
    pub(crate) page: PageSemantics,
    pub(crate) nodes: Vec<SemanticNode>,
    pub(crate) ocr: Vec<CanvasReading>,
}

#[derive(Debug)]
pub struct BudgetedSnapshot {
    pub json: String,
    pub tokens: usize,
    pub budget: usize,
    pub truncated: bool,
}

impl SemanticSnapshot {
    pub fn capture(dom: &Dom) -> Self {
        let (page, nodes) = classifier::classify(dom);
        Self {
            document_id: dom.document_id(),
            revision: dom.revision(),
            page,
            nodes,
            ocr: Vec::new(),
        }
    }

    pub fn document_id(&self) -> u64 {
        self.document_id
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn page(&self) -> &PageSemantics {
        &self.page
    }
    pub fn nodes(&self) -> &[SemanticNode] {
        &self.nodes
    }

    pub(crate) fn node_window(&self, offset: usize, count: usize) -> Self {
        Self {
            document_id: self.document_id,
            revision: self.revision,
            page: self.page.clone(),
            nodes: self.nodes[offset..offset + count].to_vec(),
            ocr: Vec::new(),
        }
    }

    pub fn handoff(&self) -> Option<Handoff> {
        self.page
            .flags
            .contains(&ConfidenceFlag::Captcha)
            .then_some(Handoff::Captcha)
    }

    /// Fits the actual compact JSON. A budget too small for the safety metadata
    /// returns an error instead of silently discarding the handoff signal.
    pub fn encode(&self, remaining_context: usize) -> Result<BudgetedSnapshot> {
        let budget = snapshot_budget(remaining_context);
        let handoff = self.handoff();
        let mut title = self.page.title.as_str();
        let mut reading_count = 0;
        let mut selected = Vec::new();
        let render = |title, nodes, readings, truncated| WireSnapshot {
            untrusted_page_data: true,
            document_id: self.document_id,
            revision: self.revision,
            title,
            tree_confidence: self.page.tree_confidence,
            flags: &self.page.flags,
            handoff,
            redacted_fields: self.page.redacted_fields,
            truncated,
            nodes,
            ocr: readings,
        };
        // Budget against a truncated envelope from the start. The final count
        // below also covers the alternative boolean and cross-field merges.
        let header = |title| serde_json::to_string(&render(title, Vec::new(), &[], true));
        let mut estimated = count_tokens(&header(title)?);
        if estimated > budget {
            title = "";
            estimated = count_tokens(&header(title)?);
            if estimated > budget {
                return Err(BrowserError::invalid_input(
                    "snapshot budget cannot fit required metadata",
                ));
            }
        }

        for reading in &self.ocr {
            let cost = count_tokens(&serde_json::to_string(reading)?) + 1;
            if estimated + cost > budget {
                break;
            }
            reading_count += 1;
            estimated += cost;
        }
        'priority: for priority in 0..=4 {
            for (index, node) in self
                .nodes
                .iter()
                .enumerate()
                .filter(|(_, node)| node.role.priority() == priority)
            {
                if budget.saturating_sub(estimated) < 12 {
                    break 'priority;
                }
                let cost =
                    count_tokens(&serde_json::to_string(&WireNode::new(node, node.parent))?) + 1;
                if estimated + cost <= budget {
                    estimated += cost;
                    selected.push(index);
                }
            }
        }

        let parents: HashMap<_, _> = self
            .nodes
            .iter()
            .map(|node| (node.id, node.parent))
            .collect();
        loop {
            let truncated = selected.len() != self.nodes.len()
                || reading_count != self.ocr.len()
                || title != self.page.title;
            let included: HashSet<_> = selected.iter().map(|&index| self.nodes[index].id).collect();
            let mut ordered = selected.clone();
            ordered.sort_unstable();
            let nodes = ordered
                .into_iter()
                .map(|index| {
                    let node = &self.nodes[index];
                    let mut parent = node.parent;
                    while let Some(id) = parent.filter(|id| !included.contains(id)) {
                        parent = parents.get(&id).copied().flatten();
                    }
                    WireNode::new(node, parent)
                })
                .collect();
            let json = serde_json::to_string(&render(
                title,
                nodes,
                &self.ocr[..reading_count],
                truncated,
            ))?;
            let tokens = count_tokens(&json);
            if tokens <= budget {
                return Ok(BudgetedSnapshot {
                    json,
                    tokens,
                    budget,
                    truncated,
                });
            }
            if selected.pop().is_none() {
                if reading_count == 0 {
                    return Err(BrowserError::invalid_input(
                        "snapshot budget cannot fit required metadata",
                    ));
                }
                reading_count -= 1;
            }
        }
    }
}

#[derive(Serialize)]
struct WireSnapshot<'a> {
    untrusted_page_data: bool,
    document_id: u64,
    revision: u64,
    #[serde(skip_serializing_if = "str::is_empty")]
    title: &'a str,
    tree_confidence: u8,
    #[serde(skip_serializing_if = "slice_is_empty")]
    flags: &'a [ConfidenceFlag],
    #[serde(skip_serializing_if = "Option::is_none")]
    handoff: Option<Handoff>,
    #[serde(skip_serializing_if = "is_zero")]
    redacted_fields: usize,
    truncated: bool,
    nodes: Vec<WireNode<'a>>,
    #[serde(skip_serializing_if = "slice_is_empty")]
    ocr: &'a [CanvasReading],
}

#[derive(Serialize)]
struct WireNode<'a> {
    id: NodeId,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent: Option<NodeId>,
    role: Role,
    #[serde(skip_serializing_if = "str::is_empty")]
    name: &'a str,
    #[serde(skip_serializing_if = "ElementState::is_empty")]
    state: &'a ElementState,
}

impl<'a> WireNode<'a> {
    fn new(node: &'a SemanticNode, parent: Option<NodeId>) -> Self {
        Self {
            id: node.id,
            parent,
            role: node.role,
            name: &node.name,
            state: &node.state,
        }
    }
}

fn slice_is_empty<T>(value: &[T]) -> bool {
    value.is_empty()
}
fn is_zero(value: &usize) -> bool {
    *value == 0
}
