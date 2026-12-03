//! HTML5 tree construction and a small, mutation-tracked DOM for headless sessions.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};

use html5ever::tendril::TendrilSink;
use markup5ever_rcdom::{Handle, NodeData, RcDom};
use serde::Serialize;

use crate::{BrowserError, Result};

const MAX_NODES: usize = 200_000;
const MAX_MUTATIONS: usize = 2_048;
const HTML_NS: &str = "http://www.w3.org/1999/xhtml";
static NEXT_DOCUMENT_ID: AtomicU64 = AtomicU64::new(1);

pub type NodeId = usize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Attribute {
    pub name: String,
    pub namespace: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum NodeKind {
    Document,
    Fragment,
    Doctype {
        name: String,
        public_id: String,
        system_id: String,
    },
    Element {
        name: String,
        namespace: String,
        attributes: Vec<Attribute>,
    },
    Text(String),
    Comment(String),
    ProcessingInstruction {
        target: String,
        content: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Node {
    pub kind: NodeKind,
    pub parent: Option<NodeId>,
    pub children: Vec<NodeId>,
    pub template_content: Option<NodeId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shadow_root: Option<ShadowRoot>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ShadowRoot {
    pub id: NodeId,
    pub open: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum Change {
    Inserted {
        parent: NodeId,
        node: NodeId,
    },
    Removed {
        parent: NodeId,
        node: NodeId,
    },
    Attribute {
        node: NodeId,
        name: String,
        old: Option<String>,
        new: Option<String>,
    },
    Text {
        node: NodeId,
    },
    ShadowAttached {
        host: NodeId,
        root: NodeId,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Mutation {
    pub sequence: u64,
    pub change: Change,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DocumentSummary {
    pub nodes: usize,
    pub elements: usize,
    pub title: String,
}

pub struct Dom {
    document_id: u64,
    nodes: Vec<Node>,
    shadow_hosts: HashMap<NodeId, NodeId>,
    mutations: VecDeque<Mutation>,
    sequence: u64,
}

pub(crate) enum PageScript {
    Inline(String),
    External(String),
}

impl Dom {
    pub const ROOT: NodeId = 0;

    #[tracing::instrument(skip_all, name = "browser.parse_html")]
    pub fn parse(html: &str) -> Result<Self> {
        let parsed = html5ever::parse_document(RcDom::default(), Default::default()).one(html);
        let mut dom = Self {
            document_id: NEXT_DOCUMENT_ID.fetch_add(1, Ordering::Relaxed),
            nodes: Vec::new(),
            shadow_hosts: HashMap::new(),
            mutations: VecDeque::new(),
            sequence: 0,
        };
        let mut stack: Vec<(Handle, Option<NodeId>, Option<NodeId>)> =
            vec![(parsed.document.clone(), None, None)];
        while let Some((handle, parent, template_owner)) = stack.pop() {
            let kind = match &handle.data {
                NodeData::Document if template_owner.is_some() => NodeKind::Fragment,
                NodeData::Document => NodeKind::Document,
                NodeData::Doctype {
                    name,
                    public_id,
                    system_id,
                } => NodeKind::Doctype {
                    name: name.to_string(),
                    public_id: public_id.to_string(),
                    system_id: system_id.to_string(),
                },
                NodeData::Element { name, attrs, .. } => NodeKind::Element {
                    name: name.local.to_string(),
                    namespace: name.ns.to_string(),
                    attributes: attrs
                        .borrow()
                        .iter()
                        .map(|attr| {
                            let name = match &attr.name.prefix {
                                Some(prefix) => format!("{prefix}:{}", attr.name.local),
                                None => attr.name.local.to_string(),
                            };
                            Attribute {
                                name,
                                namespace: attr.name.ns.to_string(),
                                value: attr.value.to_string(),
                            }
                        })
                        .collect(),
                },
                NodeData::Text { contents } => NodeKind::Text(contents.borrow().to_string()),
                NodeData::Comment { contents } => NodeKind::Comment(contents.to_string()),
                NodeData::ProcessingInstruction { target, contents } => {
                    NodeKind::ProcessingInstruction {
                        target: target.to_string(),
                        content: contents.to_string(),
                    }
                }
            };
            let id = dom.push(kind, parent)?;
            if let Some(parent) = parent {
                dom.nodes[parent].children.push(id);
            }
            if let Some(owner) = template_owner {
                dom.nodes[owner].template_content = Some(id);
            }
            if let NodeData::Element {
                template_contents, ..
            } = &handle.data
                && let Some(fragment) = template_contents.borrow().as_ref()
            {
                stack.push((fragment.clone(), None, Some(id)));
            }
            stack.extend(
                handle
                    .children
                    .borrow()
                    .iter()
                    .rev()
                    .map(|child| (child.clone(), Some(id), None)),
            );
        }
        Ok(dom)
    }

    pub fn node(&self, id: NodeId) -> Option<&Node> {
        self.nodes.get(id)
    }

    pub fn document_id(&self) -> u64 {
        self.document_id
    }

    pub fn attach_shadow(&mut self, host: NodeId, open: bool) -> Result<NodeId> {
        let node = self.require(host)?;
        if !matches!(&node.kind, NodeKind::Element { namespace, .. } if namespace == HTML_NS)
            || node.shadow_root.is_some()
        {
            return Err(BrowserError::invalid_input(
                "shadow root requires an HTML element without a root",
            ));
        }
        let root = self.push(NodeKind::Fragment, None)?;
        self.shadow_hosts.insert(root, host);
        self.nodes[host].shadow_root = Some(ShadowRoot { id: root, open });
        self.record(Change::ShadowAttached { host, root });
        Ok(root)
    }

    pub fn summary(&self) -> DocumentSummary {
        let mut nodes = 1;
        let mut elements = 0;
        for id in self.descendants(Self::ROOT) {
            nodes += 1;
            if matches!(self.nodes[id].kind, NodeKind::Element { .. }) {
                elements += 1;
            }
        }
        DocumentSummary {
            nodes,
            elements,
            title: self.title(),
        }
    }

    pub fn revision(&self) -> u64 {
        self.sequence
    }

    pub fn mutations_since(&self, revision: u64) -> Result<Vec<Mutation>> {
        if revision > self.sequence
            || self
                .mutations
                .front()
                .is_some_and(|first| revision < first.sequence - 1)
        {
            return Err(BrowserError::invalid_input(
                "mutation revision is outside the retained history",
            ));
        }
        Ok(self
            .mutations
            .iter()
            .filter(|record| record.sequence > revision)
            .cloned()
            .collect())
    }

    pub fn element_by_id(&self, value: &str) -> Option<NodeId> {
        if value.is_empty() {
            return None;
        }
        self.descendants(Self::ROOT)
            .find(|&id| self.attribute(id, "id") == Some(value))
    }

    pub fn select(&self, root: NodeId, selector: &str) -> Result<Vec<NodeId>> {
        let selector = Selector::parse(selector)?;
        self.require(root)?;
        Ok(self
            .descendants(root)
            .filter(|&id| selector.matches(self, id))
            .collect())
    }

    pub fn attribute(&self, id: NodeId, name: &str) -> Option<&str> {
        let NodeKind::Element {
            namespace,
            attributes,
            ..
        } = &self.nodes.get(id)?.kind
        else {
            return None;
        };
        attributes
            .iter()
            .find(|attr| {
                attr.namespace.is_empty()
                    && if namespace == HTML_NS {
                        attr.name.eq_ignore_ascii_case(name)
                    } else {
                        attr.name == name
                    }
            })
            .map(|attr| attr.value.as_str())
    }

    pub fn text_content(&self, id: NodeId) -> Result<Option<String>> {
        let text = match &self.require(id)?.kind {
            NodeKind::Document | NodeKind::Doctype { .. } => return Ok(None),
            NodeKind::Text(text) | NodeKind::Comment(text) => text.clone(),
            NodeKind::ProcessingInstruction { content, .. } => content.clone(),
            _ => {
                let mut text = String::new();
                for child in self.descendants(id) {
                    if let NodeKind::Text(contents) = &self.nodes[child].kind {
                        text.push_str(contents);
                    }
                }
                text
            }
        };
        Ok(Some(text))
    }

    pub fn title(&self) -> String {
        self.html_element("title")
            .and_then(|id| self.text_content(id).ok().flatten())
            .map(|title| title.split_ascii_whitespace().collect::<Vec<_>>().join(" "))
            .unwrap_or_default()
    }

    pub fn set_title(&mut self, title: String) -> Result<()> {
        let id = match self.html_element("title") {
            Some(id) => id,
            None => {
                let head = self
                    .html_element("head")
                    .ok_or_else(|| BrowserError::invalid_input("document head is missing"))?;
                let id = self.create_element("title")?;
                self.append(head, id)?;
                id
            }
        };
        self.set_text(id, title)
    }

    pub fn html_element(&self, tag: &str) -> Option<NodeId> {
        self.descendants(Self::ROOT).find(|&id| matches!(
            &self.nodes[id].kind, NodeKind::Element { name, namespace, .. } if name == tag && namespace == HTML_NS
        ))
    }

    pub fn create_element(&mut self, name: &str) -> Result<NodeId> {
        validate_name(name)?;
        self.push(
            NodeKind::Element {
                name: name.to_ascii_lowercase(),
                namespace: HTML_NS.into(),
                attributes: Vec::new(),
            },
            None,
        )
    }

    pub fn create_text(&mut self, text: String) -> Result<NodeId> {
        self.push(NodeKind::Text(text), None)
    }

    pub fn set_attribute(&mut self, id: NodeId, name: &str, value: Option<String>) -> Result<()> {
        validate_name(name)?;
        let node = self.nodes.get_mut(id).ok_or_else(bad_node)?;
        let NodeKind::Element {
            namespace,
            attributes,
            ..
        } = &mut node.kind
        else {
            return Err(BrowserError::invalid_input("attributes belong to elements"));
        };
        let name = if namespace == HTML_NS {
            name.to_ascii_lowercase()
        } else {
            name.to_owned()
        };
        let position = attributes
            .iter()
            .position(|a| a.name == name && a.namespace.is_empty());
        let old = position.map(|index| attributes[index].value.clone());
        if old == value {
            return Ok(());
        }
        match (position, &value) {
            (Some(index), Some(value)) => attributes[index].value.clone_from(value),
            (Some(index), None) => {
                attributes.remove(index);
            }
            (None, Some(value)) => attributes.push(Attribute {
                name: name.clone(),
                namespace: String::new(),
                value: value.clone(),
            }),
            (None, None) => return Ok(()),
        }
        self.record(Change::Attribute {
            node: id,
            name,
            old,
            new: value,
        });
        Ok(())
    }

    pub fn set_text(&mut self, id: NodeId, text: String) -> Result<()> {
        let kind = &mut self.nodes.get_mut(id).ok_or_else(bad_node)?.kind;
        match kind {
            NodeKind::Text(value)
            | NodeKind::Comment(value)
            | NodeKind::ProcessingInstruction { content: value, .. } => {
                if *value != text {
                    *value = text;
                    self.record(Change::Text { node: id });
                }
            }
            NodeKind::Document | NodeKind::Doctype { .. } => return Ok(()),
            _ => {
                let child = if text.is_empty() {
                    None
                } else {
                    Some(self.create_text(text)?)
                };
                for old in std::mem::take(&mut self.nodes[id].children) {
                    self.nodes[old].parent = None;
                    self.record(Change::Removed {
                        parent: id,
                        node: old,
                    });
                }
                if let Some(child) = child {
                    self.append(id, child)?;
                }
            }
        }
        Ok(())
    }

    pub fn append(&mut self, parent: NodeId, child: NodeId) -> Result<()> {
        let kind = &self.require(parent)?.kind;
        if !matches!(kind, NodeKind::Element { .. } | NodeKind::Fragment)
            || matches!(
                &self.require(child)?.kind,
                NodeKind::Document | NodeKind::Fragment | NodeKind::Doctype { .. }
            )
        {
            return Err(BrowserError::invalid_input(
                "unsupported parent or child node type",
            ));
        }
        let mut ancestor = Some(parent);
        while let Some(id) = ancestor {
            if child == id {
                return Err(BrowserError::invalid_input(
                    "cannot append an ancestor to its descendant",
                ));
            }
            ancestor = self.nodes[id]
                .parent
                .or_else(|| self.shadow_hosts.get(&id).copied());
        }
        self.remove(child)?;
        self.nodes[child].parent = Some(parent);
        self.nodes[parent].children.push(child);
        self.record(Change::Inserted {
            parent,
            node: child,
        });
        Ok(())
    }

    pub fn remove(&mut self, id: NodeId) -> Result<()> {
        let node = self.nodes.get_mut(id).ok_or_else(bad_node)?;
        if let Some(parent) = node.parent.take() {
            self.nodes[parent].children.retain(|&child| child != id);
            self.record(Change::Removed { parent, node: id });
        }
        Ok(())
    }

    pub(crate) fn page_scripts(&self) -> Vec<PageScript> {
        self.descendants(Self::ROOT)
            .filter_map(|id| {
                if !matches!(&self.nodes[id].kind, NodeKind::Element { name, namespace, .. }
                if name == "script" && namespace == HTML_NS)
                {
                    return None;
                }
                let mime = self
                    .attribute(id, "type")
                    .unwrap_or_default()
                    .trim()
                    .to_ascii_lowercase();
                if !matches!(
                    mime.as_str(),
                    "" | "text/javascript"
                        | "application/javascript"
                        | "application/ecmascript"
                        | "text/ecmascript"
                ) {
                    return None;
                }
                if let Some(src) = self.attribute(id, "src") {
                    return Some(PageScript::External(src.to_owned()));
                }
                self.text_content(id).ok().flatten().map(PageScript::Inline)
            })
            .collect()
    }

    pub(crate) fn require(&self, id: NodeId) -> Result<&Node> {
        self.node(id).ok_or_else(bad_node)
    }

    fn descendants(&self, root: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        let mut stack: Vec<_> = self.nodes[root].children.iter().copied().rev().collect();
        std::iter::from_fn(move || {
            let next = stack.pop()?;
            stack.extend(self.nodes[next].children.iter().copied().rev());
            Some(next)
        })
    }

    fn push(&mut self, kind: NodeKind, parent: Option<NodeId>) -> Result<NodeId> {
        if self.nodes.len() >= MAX_NODES {
            return Err(BrowserError::invalid_input("DOM node limit exceeded"));
        }
        let id = self.nodes.len();
        self.nodes.push(Node {
            kind,
            parent,
            children: Vec::new(),
            template_content: None,
            shadow_root: None,
        });
        Ok(id)
    }

    fn record(&mut self, change: Change) {
        if self.mutations.len() >= MAX_MUTATIONS {
            self.mutations.pop_front();
        }
        self.sequence += 1;
        self.mutations.push_back(Mutation {
            sequence: self.sequence,
            change,
        });
    }
}

fn bad_node() -> BrowserError {
    BrowserError::invalid_input("unknown DOM node")
}

fn validate_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name.chars().any(|c| {
            c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | '/' | '=' | '"' | '\'')
        })
    {
        return Err(BrowserError::invalid_input("invalid DOM name"));
    }
    Ok(())
}

struct Selector<'a> {
    tag: Option<&'a str>,
    id: Option<&'a str>,
    classes: Vec<&'a str>,
}

impl<'a> Selector<'a> {
    fn parse(raw: &'a str) -> Result<Self> {
        let raw = raw.trim();
        let mut selector = Self {
            tag: None,
            id: None,
            classes: Vec::new(),
        };
        let invalid = || {
            BrowserError::invalid_input("expected a single tag, #id, .class, or compound selector")
        };
        if raw.is_empty()
            || !raw.chars().all(|c| {
                c.is_alphanumeric()
                    || matches!(c, '#' | '.' | '_' | '-' | '*')
                    || !c.is_ascii() && !c.is_whitespace()
            })
        {
            return Err(invalid());
        }
        let first_end = raw.find(['#', '.']).unwrap_or(raw.len());
        let tag = &raw[..first_end];
        if !tag.is_empty() && tag != "*" {
            if tag.contains('*') {
                return Err(invalid());
            }
            selector.tag = Some(tag);
        }
        let mut suffix = &raw[first_end..];
        while !suffix.is_empty() {
            let prefix = suffix.as_bytes()[0];
            let rest = &suffix[1..];
            let end = rest.find(['#', '.']).unwrap_or(rest.len());
            let value = &rest[..end];
            if value.is_empty() || value.contains('*') {
                return Err(invalid());
            }
            if prefix == b'#' {
                if selector.id.replace(value).is_some() {
                    return Err(invalid());
                }
            } else {
                selector.classes.push(value);
            }
            suffix = &rest[end..];
        }
        Ok(selector)
    }

    fn matches(&self, dom: &Dom, id: NodeId) -> bool {
        let NodeKind::Element {
            name, namespace, ..
        } = &dom.nodes[id].kind
        else {
            return false;
        };
        self.tag.is_none_or(|tag| {
            if namespace == HTML_NS {
                name.eq_ignore_ascii_case(tag)
            } else {
                name == tag
            }
        }) && self
            .id
            .is_none_or(|value| dom.attribute(id, "id") == Some(value))
            && self.classes.iter().all(|class| {
                dom.attribute(id, "class")
                    .is_some_and(|value| value.split_ascii_whitespace().any(|part| part == *class))
            })
    }
}
