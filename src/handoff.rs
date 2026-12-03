//! Browser-side detection of pages that need a person before any tool action.

use serde::Serialize;

use crate::classifier::is_captcha_marker;
use crate::dom::{Dom, NodeKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HandoffReason {
    Captcha,
    Password,
}

pub(crate) fn required(dom: &Dom) -> Option<HandoffReason> {
    let mut password = false;
    let mut pending = vec![Dom::ROOT];
    while let Some(id) = pending.pop() {
        let Some(node) = dom.node(id) else { continue };
        if is_captcha_marker(dom, id) {
            return Some(HandoffReason::Captcha);
        }
        if let NodeKind::Element {
            name, namespace, ..
        } = &node.kind
            && namespace == "http://www.w3.org/1999/xhtml"
        {
            if name == "input"
                && (dom
                    .attribute(id, "type")
                    .is_some_and(|kind| kind.eq_ignore_ascii_case("password"))
                    || dom.attribute(id, "autocomplete").is_some_and(|value| {
                        value.split_ascii_whitespace().any(|field| {
                            field.eq_ignore_ascii_case("current-password")
                                || field.eq_ignore_ascii_case("new-password")
                        })
                    }))
            {
                password = true;
            }
            if name == "template"
                && dom.attribute(id, "shadowrootmode").is_some_and(|mode| {
                    mode.eq_ignore_ascii_case("open") || mode.eq_ignore_ascii_case("closed")
                })
                && let Some(fragment) = node.template_content
            {
                pending.push(fragment);
            }
        }
        if let Some(shadow) = node.shadow_root {
            pending.push(shadow.id);
        }
        pending.extend(node.children.iter().copied());
    }
    password.then_some(HandoffReason::Password)
}
