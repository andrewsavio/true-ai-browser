//! Document-local action plans. Every target resolves before the first action.

use serde::Deserialize;

use crate::dom::NodeId;
use crate::ref_manager::RefManager;
use crate::snapshot::SemanticSnapshot;

pub(crate) const MAX_ACTIONS: usize = 5;
pub(crate) const MAX_TEXT_BYTES: usize = 4_096;

#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    Click {
        #[serde(rename = "ref")]
        reference: String,
    },
    Type {
        #[serde(rename = "ref")]
        reference: String,
        text: String,
    },
}

pub(crate) struct BoundAction {
    pub(crate) node: NodeId,
    pub(crate) text: Option<String>,
}

pub(crate) fn bind(
    actions: Vec<Action>,
    refs: &RefManager,
    snapshot: &SemanticSnapshot,
) -> Result<Vec<BoundAction>, &'static str> {
    if actions.is_empty() || actions.len() > MAX_ACTIONS {
        return Err("invalid_arguments");
    }
    actions
        .into_iter()
        .map(|action| {
            let (reference, text) = match action {
                Action::Click { reference } => (reference, None),
                Action::Type { reference, text } => {
                    if text.len() > MAX_TEXT_BYTES
                        || text
                            .chars()
                            .any(|ch| ch.is_control() && !matches!(ch, '\t' | '\r' | '\n'))
                    {
                        return Err("invalid_arguments");
                    }
                    (reference, Some(text))
                }
            };
            let node = refs
                .resolve(&reference, snapshot)
                .ok_or("stale_reference")?;
            Ok(BoundAction { node, text })
        })
        .collect()
}
