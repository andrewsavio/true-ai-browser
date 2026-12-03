//! Headless browser sessions with document-scoped JavaScript and explicit lifetime.

use serde_json::Value;
use url::Url;

use crate::dom::{DocumentSummary, Dom, Mutation, Node, NodeId};
use crate::isolate_pool::{IsolatePool, Lease};
use crate::network_bridge::NetworkBridge;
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

pub struct BrowserSession {
    lease: Option<Lease>,
    network: NetworkBridge,
    script_policy: ScriptPolicy,
}

impl BrowserSession {
    pub async fn new(pool: &IsolatePool, client: BrowserClient) -> Result<Self> {
        Ok(Self {
            lease: Some(pool.checkout().await?),
            network: NetworkBridge::new(client),
            script_policy: ScriptPolicy::Disabled,
        })
    }

    pub fn with_script_policy(mut self, script_policy: ScriptPolicy) -> Self {
        self.script_policy = script_policy;
        self
    }

    #[tracing::instrument(skip_all, name = "browser.navigate")]
    pub async fn navigate(&mut self, url: &str) -> Result<Navigation> {
        let lease = self.lease()?;
        let (url, dom) = self.network.document(url).await?;
        let scripts = match self.script_policy {
            ScriptPolicy::Disabled => Vec::new(),
            ScriptPolicy::TrustedSameOrigin => dom.page_scripts(),
        };
        if scripts.len() > MAX_PAGE_SCRIPTS {
            return Err(BrowserError::invalid_input(
                "document exceeds the 64 classic script limit",
            ));
        }
        let context_url = url.clone();
        lease
            .call(move |runtime| runtime.load(dom, context_url))
            .await?;
        let mut script_issues = Vec::new();
        let mut scripts_executed = 0;
        for (index, script) in scripts.into_iter().enumerate() {
            let outcome = match self.network.script(&url, script).await {
                Ok(source) => lease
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
