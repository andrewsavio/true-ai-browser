//! Headless browser sessions with document-scoped JavaScript and explicit lifetime.

use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;
use tokio::time::{Instant, timeout_at};
use url::Url;

use crate::dom::{DocumentSummary, Dom, Mutation, Node, NodeId, NodeKind};
use crate::handoff::{self, HandoffReason};
use crate::isolate_pool::{IsolatePool, Lease};
use crate::network_bridge::{NetworkBridge, SiteRestriction};
use crate::request::Response;
use crate::snapshot::SemanticSnapshot;
use crate::{BrowserClient, BrowserError, Result};

const MAX_PAGE_SCRIPTS: usize = 64;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ScriptPolicy {
    /// Load the HTML without automatically executing page scripts.
    #[default]
    Disabled,
    /// Execute trusted classic scripts. External scripts are restricted to the page origin.
    TrustedSameOrigin,
}

#[derive(Debug, Clone)]
pub struct ScriptIssue {
    pub index: usize,
    pub message: String,
}

#[derive(Debug, Clone)]
pub struct Navigation {
    pub url: Url,
    pub document: DocumentSummary,
    pub scripts_executed: usize,
    pub script_issues: Vec<ScriptIssue>,
}

pub(crate) enum ToolNavigation {
    Loaded(Url),
    Restricted(SiteRestriction),
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(crate) enum SubmitAction {
    Get {
        action: String,
        fields: Vec<(String, String)>,
    },
    Unsupported {
        #[serde(rename = "unsupported")]
        _unsupported: bool,
    },
}

pub struct BrowserSession {
    lease: Option<Lease>,
    network: NetworkBridge,
    script_policy: ScriptPolicy,
    fetch_url: Option<Url>,
}

impl BrowserSession {
    pub async fn new(pool: &IsolatePool, client: BrowserClient) -> Result<Self> {
        Ok(Self {
            lease: Some(pool.checkout().await?),
            network: NetworkBridge::new(client),
            script_policy: ScriptPolicy::Disabled,
            fetch_url: None,
        })
    }

    pub fn with_script_policy(mut self, script_policy: ScriptPolicy) -> Self {
        self.script_policy = script_policy;
        self
    }

    #[tracing::instrument(skip_all, name = "browser.navigate")]
    pub async fn navigate(&mut self, url: &str) -> Result<Navigation> {
        self.lease()?;
        let response = self.network.document(url).await?;
        self.load_document(response, None).await
    }

    pub(crate) async fn navigate_for_tools(
        &mut self,
        url: Url,
        trusted_scripts: bool,
    ) -> Result<ToolNavigation> {
        self.lease()?;
        let response = self.network.document_on_origin(url).await?;
        if let Some(restriction) = SiteRestriction::from_response(&response) {
            return Ok(ToolNavigation::Restricted(restriction));
        }
        let navigation = self.load_document(response, Some(trusted_scripts)).await?;
        Ok(ToolNavigation::Loaded(navigation.url))
    }

    async fn load_document(
        &mut self,
        response: Response,
        tool_policy: Option<bool>,
    ) -> Result<Navigation> {
        let (url, dom) = NetworkBridge::parse(response).await?;
        let scripts_enabled = tool_policy.map_or(
            self.script_policy == ScriptPolicy::TrustedSameOrigin,
            |trusted| trusted && handoff::required(&dom).is_none(),
        );
        let scripts = if scripts_enabled {
            dom.page_scripts()
        } else {
            Vec::new()
        };
        if scripts.len() > MAX_PAGE_SCRIPTS {
            return Err(BrowserError::invalid_input(
                "document exceeds the 64 classic script limit",
            ));
        }
        let context_url = url.clone();
        let fetch_enabled = tool_policy == Some(true) && scripts_enabled;
        self.lease()?
            .call(move |runtime| runtime.load(dom, context_url, fetch_enabled))
            .await?;
        self.fetch_url = fetch_enabled.then(|| url.clone());
        let mut script_issues = Vec::new();
        let mut scripts_executed = 0;
        for (index, script) in scripts.into_iter().enumerate() {
            let outcome = match self.network.script(&url, script).await {
                Ok(source) => self
                    .lease()?
                    .call(move |runtime| runtime.evaluate(&source, false))
                    .await
                    .map(|_| ()),
                Err(error) => Err(error),
            };
            match outcome {
                Ok(()) => scripts_executed += 1,
                Err(error) => {
                    script_issues.push(ScriptIssue {
                        index,
                        message: error.to_string(),
                    });
                    if matches!(error, BrowserError::JavaScriptTimeout) {
                        break;
                    }
                }
            }
            if tool_policy.is_some() && self.handoff().await?.is_some() {
                break;
            }
            if self.fetch_url.is_some() {
                self.complete_fetches().await?;
            }
            if tool_policy.is_some() && self.handoff().await?.is_some() {
                break;
            }
        }
        Ok(Navigation {
            url,
            document: self.document().await?,
            scripts_executed,
            script_issues,
        })
    }

    /// Evaluate trusted JavaScript and return its JSON representation.
    #[tracing::instrument(skip_all, name = "browser.evaluate")]
    pub async fn evaluate(&mut self, source: &str) -> Result<Option<Value>> {
        let source = source.to_owned();
        self.lease()?
            .call(move |runtime| runtime.evaluate(&source, true))
            .await
    }

    pub async fn document(&self) -> Result<DocumentSummary> {
        self.lease()?
            .call(|runtime| Ok(runtime.dom()?.summary()))
            .await
    }

    /// Capture the current document as a sanitized semantic tree.
    pub async fn semantic_snapshot(&self) -> Result<SemanticSnapshot> {
        self.lease()?
            .call(|runtime| Ok(SemanticSnapshot::capture(runtime.dom()?)))
            .await
    }

    pub(crate) async fn handoff(&self) -> Result<Option<HandoffReason>> {
        self.lease()?
            .call(|runtime| Ok(handoff::required(runtime.dom()?)))
            .await
    }

    pub(crate) async fn target_href(&self, id: NodeId) -> Result<Option<String>> {
        self.lease()?.call(move |runtime| {
            let dom = runtime.dom()?;
            let node = dom.require(id)?;
            if matches!(&node.kind, NodeKind::Element { name, namespace, .. }
                if namespace == "http://www.w3.org/1999/xhtml" && matches!(name.as_str(), "a" | "area"))
            {
                return Ok(dom.attribute(id, "href").map(str::to_owned));
            }
            Ok(None)
        }).await
    }

    pub(crate) async fn accepts_text(&self, id: NodeId) -> Result<bool> {
        self.lease()?
            .call(move |runtime| {
                let dom = runtime.dom()?;
                let node = dom.require(id)?;
                let NodeKind::Element {
                    name, namespace, ..
                } = &node.kind
                else {
                    return Ok(false);
                };
                if namespace != "http://www.w3.org/1999/xhtml"
                    || dom.attribute(id, "readonly").is_some()
                    || dom
                        .attribute(id, "aria-readonly")
                        .is_some_and(|value| value.eq_ignore_ascii_case("true"))
                {
                    return Ok(false);
                }
                Ok(name == "textarea"
                    || name == "input"
                        && matches!(
                            dom.attribute(id, "type")
                                .unwrap_or("text")
                                .to_ascii_lowercase()
                                .as_str(),
                            "text" | "search" | "url" | "tel" | "email"
                        ))
            })
            .await
    }

    pub(crate) async fn interact(
        &mut self,
        id: NodeId,
        text: Option<&str>,
    ) -> Result<Option<SubmitAction>> {
        let text = serde_json::to_string(&text)?;
        let expression = format!("globalThis.__trueAiInput({id},{text})");
        let result = self
            .lease()?
            .call(move |runtime| runtime.evaluate(&expression, true))
            .await?;
        self.complete_fetches().await?;
        Ok(serde_json::from_value(result.unwrap_or(Value::Null))?)
    }

    async fn complete_fetches(&self) -> Result<()> {
        let Some(document) = &self.fetch_url else {
            return Ok(());
        };
        let deadline = Instant::now() + Duration::from_secs(1);
        let lease = self.lease()?;
        loop {
            let requests = lease.call(|runtime| Ok(runtime.take_fetches())).await?;
            if requests.is_empty() || self.handoff().await?.is_some() {
                return Ok(());
            }
            for (id, reference) in requests {
                let response = timeout_at(deadline, self.network.fetch_text(document, &reference))
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .unwrap_or(Value::Null);
                let expression = format!("globalThis.__trueAiSettleFetch({id},{response})");
                lease
                    .call(move |runtime| runtime.evaluate(&expression, false))
                    .await?;
                if self.handoff().await?.is_some() {
                    return Ok(());
                }
            }
        }
    }

    pub async fn node(&self, id: NodeId) -> Result<Option<Node>> {
        self.lease()?
            .call(move |runtime| Ok(runtime.dom()?.node(id).cloned()))
            .await
    }

    pub async fn query_selector_all(&self, selector: &str) -> Result<Vec<NodeId>> {
        let selector = selector.to_owned();
        self.lease()?
            .call(move |runtime| runtime.dom()?.select(Dom::ROOT, &selector))
            .await
    }

    pub async fn revision(&self) -> Result<u64> {
        self.lease()?
            .call(|runtime| Ok(runtime.dom()?.revision()))
            .await
    }

    pub async fn mutations_since(&self, revision: u64) -> Result<Vec<Mutation>> {
        self.lease()?
            .call(move |runtime| runtime.dom()?.mutations_since(revision))
            .await
    }

    pub async fn close(&mut self) {
        if let Some(lease) = self.lease.take() {
            lease.close().await;
        }
    }

    fn lease(&self) -> Result<&Lease> {
        self.lease.as_ref().ok_or(BrowserError::SessionClosed)
    }
}
