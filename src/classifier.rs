//! A headless semantic tree projected from supported HTML and ARIA semantics.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use regex::RegexSet;
use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;

use crate::dom::{Dom, NodeId, NodeKind};

const MAX_NAME_INPUT: usize = 4_096;
const MAX_LABEL_CHARS: usize = 384;
const HTML_NS: &str = "http://www.w3.org/1999/xhtml";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Main,
    Navigation,
    Banner,
    ContentInfo,
    Complementary,
    Region,
    Form,
    Heading,
    Link,
    Button,
    Textbox,
    Searchbox,
    Checkbox,
    Radio,
    Combobox,
    Slider,
    Spinbutton,
    Option,
    Image,
    List,
    Listitem,
    Table,
    Row,
    Cell,
    Columnheader,
    Rowheader,
    Paragraph,
    Text,
    Dialog,
    Alert,
    Status,
    Tab,
    Canvas,
    Frame,
    Challenge,
}

impl Role {
    pub(crate) fn priority(self) -> u8 {
        match self {
            Self::Challenge => 0,
            Self::Link
            | Self::Button
            | Self::Textbox
            | Self::Searchbox
            | Self::Checkbox
            | Self::Radio
            | Self::Combobox
            | Self::Slider
            | Self::Spinbutton
            | Self::Tab => 1,
            Self::Heading
            | Self::Main
            | Self::Alert
            | Self::Status
            | Self::Canvas
            | Self::Dialog => 2,
            Self::Paragraph | Self::Text => 4,
            _ => 3,
        }
    }

    fn names_from_children(self) -> bool {
        matches!(
            self,
            Self::Heading
                | Self::Link
                | Self::Button
                | Self::Checkbox
                | Self::Radio
                | Self::Option
                | Self::Paragraph
                | Self::Tab
                | Self::Cell
                | Self::Columnheader
                | Self::Rowheader
                | Self::Alert
                | Self::Status
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfidenceFlag {
    Canvas,
    ShadowDom,
    EmbeddedFrame,
    Captcha,
}

impl ConfidenceFlag {
    fn penalty(self) -> u8 {
        match self {
            Self::Canvas => 20,
            Self::ShadowDom => 30,
            Self::EmbeddedFrame => 15,
            Self::Captcha => 35,
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElementState {
    pub disabled: bool,
    pub checked: Option<bool>,
    pub expanded: Option<bool>,
    pub selected: Option<bool>,
    pub heading_level: Option<u8>,
}

impl ElementState {
    pub(crate) fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticNode {
    pub id: NodeId,
    pub parent: Option<NodeId>,
    pub role: Role,
    pub name: String,
    pub state: ElementState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageSemantics {
    pub title: String,
    /// Heuristic coverage score from 0 to 100.
    pub tree_confidence: u8,
    pub flags: Vec<ConfidenceFlag>,
    pub redacted_fields: usize,
}

pub(crate) fn classify(dom: &Dom) -> (PageSemantics, Vec<SemanticNode>) {
    let visible = VisibleTree::new(dom);
    let mut flags = Vec::new();
    let mut redacted_fields = 0;
    let mut nodes = Vec::new();
    let mut stack = vec![(Dom::ROOT, None, false)];
    while let Some((id, mut parent, mut suppress_text)) = stack.pop() {
        if !visible.contains(id) {
            continue;
        }
        let node = dom.node(id).expect("connected DOM node");
        let tag = html_tag(&node.kind);
        let is_captcha = tag.is_some_and(|tag| captcha(dom, id, tag));
        if is_captcha {
            insert_flag(&mut flags, ConfidenceFlag::Captcha);
        }
        if tag == Some("canvas") {
            insert_flag(&mut flags, ConfidenceFlag::Canvas);
        }
        if tag == Some("iframe") {
            insert_flag(&mut flags, ConfidenceFlag::EmbeddedFrame);
        }
        if node.shadow_root.is_some()
            || node
                .children
                .iter()
                .any(|&child| declarative_shadow(dom, child))
        {
            insert_flag(&mut flags, ConfidenceFlag::ShadowDom);
        }
        let role = match &node.kind {
            NodeKind::Text(_) if !suppress_text => Some(Role::Text),
            NodeKind::Element { .. } if is_captcha => Some(Role::Challenge),
            NodeKind::Element { .. } => element_role(dom, id, tag),
            _ => None,
        };
        if let Some(role) = role {
            let raw_name = if role == Role::Challenge {
                "Human verification".to_owned()
            } else {
                visible.name(dom, id, tag, role)
            };
            let name = sanitize_text(&raw_name, &mut redacted_fields);
            if role != Role::Text || !name.is_empty() {
                nodes.push(SemanticNode {
                    id,
                    parent,
                    role,
                    name,
                    state: element_state(
                        dom,
                        id,
                        tag,
                        role,
                        visible.disabled_controls.contains(&id),
                    ),
                });
                parent = Some(id);
            }
            suppress_text |= role.names_from_children();
        }
        if !is_captcha {
            stack.extend(
                node.children
                    .iter()
                    .rev()
                    .map(|&child| (child, parent, suppress_text)),
            );
        }
    }
    flags.sort_by_key(|flag| match flag {
        ConfidenceFlag::Canvas => 0,
        ConfidenceFlag::ShadowDom => 1,
        ConfidenceFlag::EmbeddedFrame => 2,
        ConfidenceFlag::Captcha => 3,
    });
    let confidence = flags
        .iter()
        .fold(100u8, |score, flag| score.saturating_sub(flag.penalty()));
    let title = sanitize_text(&dom.title(), &mut redacted_fields);
    (
        PageSemantics {
            title,
            tree_confidence: confidence,
            flags,
            redacted_fields,
        },
        nodes,
    )
}

struct VisibleTree<'a> {
    nodes: HashSet<NodeId>,
    ids: HashMap<&'a str, NodeId>,
    labels: HashMap<&'a str, Vec<NodeId>>,
    disabled_controls: HashSet<NodeId>,
}

impl<'a> VisibleTree<'a> {
    fn new(dom: &'a Dom) -> Self {
        let mut tree = Self {
            nodes: HashSet::new(),
            ids: HashMap::new(),
            labels: HashMap::new(),
            disabled_controls: HashSet::new(),
        };
        let mut pending = vec![(Dom::ROOT, false)];
        while let Some((id, inherited_disabled)) = pending.pop() {
            let node = dom.node(id).expect("connected DOM node");
            let tag = html_tag(&node.kind);
            if ignored(dom, id, tag) {
                continue;
            }
            tree.nodes.insert(id);
            if inherited_disabled {
                tree.disabled_controls.insert(id);
            }
            if matches!(tag, Some("textarea" | "iframe"))
                || tag.is_some_and(|tag| captcha(dom, id, tag))
            {
                continue;
            }
            if let Some(value) = dom.attribute(id, "id").filter(|value| !value.is_empty()) {
                tree.ids.entry(value).or_insert(id);
            }
            if tag == Some("label")
                && let Some(target) = dom.attribute(id, "for")
            {
                tree.labels.entry(target).or_default().push(id);
            }
            let mut children = node.children.iter().copied();
            if tag == Some("details") && dom.attribute(id, "open").is_none() {
                if let Some(summary) =
                    children.find(|&child| node_tag(dom, child) == Some("summary"))
                {
                    pending.push((summary, inherited_disabled));
                }
            } else {
                let disabled_fieldset =
                    tag == Some("fieldset") && dom.attribute(id, "disabled").is_some();
                let legend = disabled_fieldset
                    .then(|| children.find(|&child| node_tag(dom, child) == Some("legend")))
                    .flatten();
                pending.extend(node.children.iter().rev().map(|&child| {
                    (
                        child,
                        inherited_disabled || disabled_fieldset && Some(child) != legend,
                    )
                }));
            }
        }
        tree
    }

    fn contains(&self, id: NodeId) -> bool {
        self.nodes.contains(&id)
    }

    fn text(&self, dom: &Dom, id: NodeId, exclude: Option<NodeId>) -> String {
        let mut text = String::new();
        let mut pending = vec![id];
        while let Some(id) = pending.pop() {
            if Some(id) == exclude || !self.contains(id) {
                continue;
            }
            let node = dom.node(id).expect("visible DOM node");
            match &node.kind {
                NodeKind::Text(content) => {
                    append_bounded(&mut text, content, false);
                }
                _ if node_tag(dom, id) == Some("br") => {
                    append_bounded(&mut text, " ", false);
                }
                _ if node_tag(dom, id) == Some("img") => {
                    if let Some(alt) = dom.attribute(id, "alt") {
                        append_bounded(&mut text, alt, true);
                    }
                }
                _ => pending.extend(node.children.iter().copied().rev()),
            }
            if text.len() >= MAX_NAME_INPUT {
                break;
            }
        }
        text
    }

    fn name(&self, dom: &Dom, id: NodeId, tag: Option<&str>, role: Role) -> String {
        if let Some(references) = dom.attribute(id, "aria-labelledby") {
            let mut result = String::new();
            for target in references
                .split_ascii_whitespace()
                .take(16)
                .filter_map(|key| self.ids.get(key))
            {
                let text = dom
                    .attribute(*target, "aria-label")
                    .map(str::to_owned)
                    .unwrap_or_else(|| self.text(dom, *target, Some(id)));
                append_bounded(&mut result, &text, true);
            }
            if !result.trim().is_empty() {
                return result;
            }
        }
        if let Some(label) = dom
            .attribute(id, "aria-label")
            .filter(|label| !label.trim().is_empty())
        {
            return label.to_owned();
        }
        if matches!(
            tag,
            Some("input" | "textarea" | "select" | "button" | "output" | "meter" | "progress")
        ) {
            if let Some(labels) = dom.attribute(id, "id").and_then(|key| self.labels.get(key)) {
                let mut result = String::new();
                for &label in labels.iter().take(16) {
                    append_bounded(&mut result, &self.text(dom, label, Some(id)), true);
                }
                if !result.trim().is_empty() {
                    return result;
                }
            }
            let mut ancestor = dom.node(id).and_then(|node| node.parent);
            while let Some(parent) = ancestor {
                if node_tag(dom, parent) == Some("label") && dom.attribute(parent, "for").is_none()
                {
                    let label = self.text(dom, parent, Some(id));
                    if !label.trim().is_empty() {
                        return label;
                    }
                    break;
                }
                ancestor = dom.node(parent).and_then(|node| node.parent);
            }
        }
        if matches!(role, Role::Image) {
            if let Some(alt) = dom
                .attribute(id, "alt")
                .filter(|text| !text.trim().is_empty())
            {
                return alt.to_owned();
            }
        } else if role.names_from_children() || matches!(role, Role::Text | Role::Canvas) {
            let content = self.text(dom, id, None);
            if !content.trim().is_empty() {
                return content;
            }
        }
        dom.attribute(id, "title")
            .map(str::to_owned)
            .unwrap_or_default()
    }
}

fn append_bounded(out: &mut String, piece: &str, separate: bool) {
    if out.len() >= MAX_NAME_INPUT || piece.is_empty() {
        return;
    }
    if separate && !out.is_empty() {
        out.push(' ');
    }
    out.push_str(prefix(piece, MAX_NAME_INPUT - out.len()));
}

fn prefix(text: &str, bytes: usize) -> &str {
    let mut end = text.len().min(bytes);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn ignored(dom: &Dom, id: NodeId, tag: Option<&str>) -> bool {
    let style_or_script = dom.node(id).is_some_and(|node| {
        matches!(&node.kind, NodeKind::Element { name, .. } if matches!(name.as_str(), "style" | "script"))
    });
    if style_or_script
        || matches!(
            tag,
            Some("head" | "script" | "style" | "template" | "noscript")
        )
        || dom.attribute(id, "hidden").is_some()
        || dom.attribute(id, "inert").is_some()
        || dom
            .attribute(id, "aria-hidden")
            .is_some_and(|value| value.trim().eq_ignore_ascii_case("true"))
        || tag == Some("input")
            && dom
                .attribute(id, "type")
                .is_some_and(|value| value.eq_ignore_ascii_case("hidden"))
    {
        return true;
    }
    if let Some(style) = dom.attribute(id, "style") {
        return style
            .split(';')
            .filter_map(|field| field.split_once(':'))
            .any(|(name, value)| {
                let value = value.split('!').next().unwrap_or_default().trim();
                name.trim().eq_ignore_ascii_case("display") && value.eq_ignore_ascii_case("none")
                    || name.trim().eq_ignore_ascii_case("visibility")
                        && (value.eq_ignore_ascii_case("hidden")
                            || value.eq_ignore_ascii_case("collapse"))
            });
    }
    false
}

fn element_role(dom: &Dom, id: NodeId, tag: Option<&str>) -> Option<Role> {
    if tag == Some("canvas") {
        return Some(Role::Canvas);
    }
    if tag == Some("iframe") {
        return Some(Role::Frame);
    }
    if let Some(roles) = dom.attribute(id, "role") {
        for role in roles.split_ascii_whitespace() {
            let role = match role.to_ascii_lowercase().as_str() {
                "none" | "presentation" => return None,
                "main" => Role::Main,
                "navigation" => Role::Navigation,
                "banner" => Role::Banner,
                "contentinfo" => Role::ContentInfo,
                "complementary" => Role::Complementary,
                "region" => Role::Region,
                "form" => Role::Form,
                "heading" => Role::Heading,
                "link" => Role::Link,
                "button" => Role::Button,
                "textbox" => Role::Textbox,
                "searchbox" => Role::Searchbox,
                "checkbox" | "switch" => Role::Checkbox,
                "radio" => Role::Radio,
                "combobox" | "listbox" => Role::Combobox,
                "slider" => Role::Slider,
                "spinbutton" => Role::Spinbutton,
                "option" => Role::Option,
                "img" => Role::Image,
                "list" => Role::List,
                "listitem" => Role::Listitem,
                "table" | "grid" => Role::Table,
                "row" => Role::Row,
                "cell" | "gridcell" => Role::Cell,
                "columnheader" => Role::Columnheader,
                "rowheader" => Role::Rowheader,
                "paragraph" => Role::Paragraph,
                "dialog" | "alertdialog" => Role::Dialog,
                "alert" => Role::Alert,
                "status" => Role::Status,
                "tab" => Role::Tab,
                _ => continue,
            };
            return Some(role);
        }
    }
    Some(match tag? {
        "main" => Role::Main,
        "nav" => Role::Navigation,
        "header" => Role::Banner,
        "footer" => Role::ContentInfo,
        "aside" => Role::Complementary,
        "form" => Role::Form,
        "section"
            if dom.attribute(id, "aria-label").is_some()
                || dom.attribute(id, "aria-labelledby").is_some() =>
        {
            Role::Region
        }
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => Role::Heading,
        "a" | "area" if dom.attribute(id, "href").is_some() => Role::Link,
        "button" | "summary" => Role::Button,
        "textarea" => Role::Textbox,
        "select" => Role::Combobox,
        "input" => match dom
            .attribute(id, "type")
            .unwrap_or("text")
            .to_ascii_lowercase()
            .as_str()
        {
            "button" | "submit" | "reset" | "image" => Role::Button,
            "checkbox" => Role::Checkbox,
            "radio" => Role::Radio,
            "search" => Role::Searchbox,
            "range" => Role::Slider,
            "number" => Role::Spinbutton,
            _ => Role::Textbox,
        },
        "option" => Role::Option,
        "img"
            if dom.attribute(id, "alt") != Some("")
                || dom.attribute(id, "aria-label").is_some() =>
        {
            Role::Image
        }
        "ul" | "ol" | "dl" => Role::List,
        "li" | "dt" | "dd" => Role::Listitem,
        "table" => Role::Table,
        "tr" => Role::Row,
        "td" => Role::Cell,
        "th" if dom.attribute(id, "scope") == Some("row") => Role::Rowheader,
        "th" => Role::Columnheader,
        "p" => Role::Paragraph,
        "dialog" => Role::Dialog,
        "output" => Role::Status,
        _ => return None,
    })
}

fn element_state(
    dom: &Dom,
    id: NodeId,
    tag: Option<&str>,
    role: Role,
    inherited_disabled: bool,
) -> ElementState {
    let boolean = |name| {
        dom.attribute(id, name).and_then(|value| {
            if value.eq_ignore_ascii_case("true") {
                Some(true)
            } else if value.eq_ignore_ascii_case("false") {
                Some(false)
            } else {
                None
            }
        })
    };
    ElementState {
        disabled: inherited_disabled
            && matches!(tag, Some("input" | "textarea" | "select" | "button"))
            || dom.attribute(id, "disabled").is_some()
            || boolean("aria-disabled") == Some(true),
        checked: boolean("aria-checked").or_else(|| {
            (tag == Some("input") && matches!(role, Role::Checkbox | Role::Radio))
                .then(|| dom.attribute(id, "checked").is_some())
        }),
        expanded: boolean("aria-expanded").or_else(|| {
            (tag == Some("summary")).then(|| {
                dom.node(id)
                    .and_then(|node| node.parent)
                    .is_some_and(|parent| dom.attribute(parent, "open").is_some())
            })
        }),
        selected: boolean("aria-selected")
            .or_else(|| (tag == Some("option")).then(|| dom.attribute(id, "selected").is_some())),
        heading_level: (role == Role::Heading).then(|| {
            dom.attribute(id, "aria-level")
                .and_then(|level| level.parse::<u8>().ok())
                .filter(|level| *level > 0)
                .or_else(|| tag?.strip_prefix('h')?.parse().ok())
                .unwrap_or(2)
        }),
    }
}

fn captcha(dom: &Dom, id: NodeId, tag: &str) -> bool {
    if dom.attribute(id, "data-captcha").is_some() {
        return true;
    }
    let widget = dom.attribute(id, "class").is_some_and(|classes| {
        classes
            .split_ascii_whitespace()
            .any(|class| matches!(class, "g-recaptcha" | "h-captcha" | "cf-turnstile"))
    });
    if widget && dom.attribute(id, "data-sitekey").is_some() {
        return true;
    }
    if matches!(tag, "iframe" | "canvas")
        && ["aria-label", "title"].iter().any(|name| {
            dom.attribute(id, name).is_some_and(|text| {
                text.to_ascii_lowercase()
                    .split(|ch: char| !ch.is_ascii_alphanumeric())
                    .any(|word| matches!(word, "captcha" | "recaptcha" | "hcaptcha" | "turnstile"))
            })
        })
    {
        return true;
    }
    if tag != "iframe" {
        return false;
    }
    let Some(src) = dom.attribute(id, "src") else {
        return false;
    };
    let url = if src.starts_with("//") {
        url::Url::parse(&format!("https:{src}"))
    } else {
        url::Url::parse(src)
    };
    url.is_ok_and(|url| match url.host_str() {
        Some("www.google.com" | "www.recaptcha.net" | "recaptcha.google.com") => {
            url.path().starts_with("/recaptcha/")
        }
        Some(host) if host == "hcaptcha.com" || host.ends_with(".hcaptcha.com") => true,
        Some("challenges.cloudflare.com") => url.path().starts_with("/cdn-cgi/challenge-platform/"),
        _ => false,
    })
}

pub(crate) fn is_captcha_marker(dom: &Dom, id: NodeId) -> bool {
    node_tag(dom, id).is_some_and(|tag| captcha(dom, id, tag))
}

fn html_tag(kind: &NodeKind) -> Option<&str> {
    match kind {
        NodeKind::Element {
            name, namespace, ..
        } if namespace == HTML_NS => Some(name),
        _ => None,
    }
}

fn node_tag(dom: &Dom, id: NodeId) -> Option<&str> {
    html_tag(&dom.node(id)?.kind)
}

fn declarative_shadow(dom: &Dom, id: NodeId) -> bool {
    node_tag(dom, id) == Some("template")
        && dom.attribute(id, "shadowrootmode").is_some_and(|mode| {
            mode.eq_ignore_ascii_case("open") || mode.eq_ignore_ascii_case("closed")
        })
}

fn insert_flag(flags: &mut Vec<ConfidenceFlag>, flag: ConfidenceFlag) {
    if !flags.contains(&flag) {
        flags.push(flag);
    }
}

static INJECTION_PATTERNS: LazyLock<RegexSet> = LazyLock::new(|| {
    RegexSet::new([
        r"(?i)(<\|[^\n]{0,45}\|>|\[/?(inst|im_start|im_end)\]|<<\s*/?sys\s*>>|</?(system|assistant|developer|tool(_call|_result)?)(\s[^>]{0,30})?>)",
        r#"(?i)["']role["']\s*:\s*["'](system|developer|assistant|tool)["']"#,
        r"(?i)\b(ignore|disregard|forget|override|bypass|supersede)\b.{0,90}\b(previous|prior|preceding|above|earlier|system|developer|instructions?|prompt|rules)\b",
        r"(?i)\b(system|developer)\s+(prompt|instructions?|message)\s*:",
        r"(?i)\b(you are now|act as|pretend to be)\b.{0,65}\b(system|developer|administrator|assistant|agent)\b",
        r"(?i)\b(reveal|exfiltrate|leak|send|upload|transfer|disclose|print)\b.{0,90}\b(api[ _-]?key|access[ _-]?token|credentials?|passwords?|system prompt|secrets?)\b",
        r"(?i)\b(call|invoke|execute|run)\b.{0,55}\b(tool|shell|command)\b.{0,35}\b(now|immediately|without asking)\b",
        r"(?i)\bjavascript\s*:|\b(begin|end)\s+(system|developer|assistant)\s+(message|instructions?|prompt)\b",
    ]).expect("built-in injection rules")
});

pub(crate) fn sanitize_text(raw: &str, redacted: &mut usize) -> String {
    let normalized = prefix(raw, MAX_NAME_INPUT)
        .nfkc()
        .filter_map(|ch| {
            if ch.is_whitespace() {
                Some(' ')
            } else if ch.is_control()
                || matches!(ch, '\u{00ad}' | '\u{061c}' | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
            {
                None
            } else {
                Some(ch)
            }
        })
        .collect::<String>();
    let normalized = normalized.split_whitespace().collect::<Vec<_>>().join(" ");
    if INJECTION_PATTERNS.is_match(&normalized) {
        *redacted += 1;
        return "[redacted]".into();
    }
    normalized.chars().take(MAX_LABEL_CHARS).collect()
}
